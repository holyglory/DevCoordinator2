use super::*;
use serde_json::Value;

fn loopback_mapping(bindings: &Value, port: u16) -> bool {
    bindings.as_array().is_some_and(|rows| rows.len() == 1)
        && bindings[0]["HostIp"] == "127.0.0.1"
        && bindings[0]["HostPort"].as_str() == Some(port.to_string().as_str())
}

impl SavedSite<'_> {
    fn owns_container(&self, spec: &ComponentSpec, id: &str, info: &Value) -> bool {
        let labels = &info["Config"]["Labels"];
        info["Id"] == id
            && labels["devcoordinator2.instance"] == self.service.config.unit_prefix
            && labels["devcoordinator2.repository"] == self.target.repository_id
            && labels["devcoordinator2.worktree"] == self.target.worktree_id
            && labels["devcoordinator2.deployment"] == self.target.deployment_id
            && labels["devcoordinator2.component"] == spec.name
            && (!DeploymentStore::is_generation_scoped(spec)
                || labels["devcoordinator2.generation"].as_str()
                    == Some(self.generation.number.to_string().as_str()))
    }

    fn postgres_lease(
        &self,
        name: &str,
        port: u16,
        id: &str,
    ) -> Result<Option<String>, ProtocolError> {
        let deployment = &self.target.deployment_id;
        self.service
            .database
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT p.lease_id FROM port_assignments p
                 JOIN components c ON c.deployment_id=p.deployment_id AND c.name=p.component
                 WHERE p.deployment_id=$1 AND p.component=$2 AND p.port=$3 AND p.generation=0
                   AND c.desired_state='running' AND c.binding_kind='container'
                   AND c.binding_identity=$4 AND c.generation=0 AND c.type='postgres'",
                        crate::database::params![deployment, name, port, id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .map_err(database_error)
    }

    pub(super) fn container(
        &self,
        spec: &ComponentSpec,
        saved: &ComponentRow,
        port: Option<u16>,
    ) -> Result<bool, ProtocolError> {
        let docker = &self.service.docker;
        let Some(id) = saved.binding_identity.as_deref() else {
            return Ok(false);
        };
        let exact = ExactContainerId::parse(id.to_owned()).map_err(runtime_error)?;
        let mut info = docker.inspect(&exact).map_err(runtime_error)?;
        if saved.binding_kind.as_deref() != Some("container")
            || !self.owns_container(spec, id, &info)
        {
            return Ok(false);
        }
        let postgres = spec.kind == ComponentKind::Postgres;
        let credentials = if postgres {
            let Some(credentials) = self
                .service
                .files
                .read_postgres_credentials(&self.target.deployment_id, &spec.name)
                .map_err(file_apply_error)?
            else {
                return Ok(false);
            };
            Some(credentials)
        } else {
            None
        };
        let inner = if postgres {
            Some(5432)
        } else {
            spec.container_port
        };
        if let Some(inner) = inner {
            let Some(port) = port else { return Ok(false) };
            let bindings = &info["HostConfig"]["PortBindings"][format!("{inner}/tcp")];
            if !loopback_mapping(bindings, port) {
                return Ok(false);
            }
        }
        let restarted = match info["State"]["Status"].as_str() {
            Some("running") => false,
            Some("exited") => {
                if self
                    .service
                    .docker_preflight_blocker(std::slice::from_ref(spec))
                    .is_some()
                    || port.is_some_and(|p| !self.service.port_availability.bindable(p))
                {
                    return Ok(false);
                }
                if postgres && saved.health != "unknown" {
                    self.service.store.set_component_runtime(
                        &self.target.deployment_id,
                        &spec.name,
                        ComponentRuntimePatch {
                            health: Some("unknown".into()),
                            ..Default::default()
                        },
                    )?;
                }
                docker.start_container(&exact).map_err(runtime_error)?;
                info = docker.inspect(&exact).map_err(runtime_error)?;
                true
            }
            _ => return Ok(false),
        };
        if !self.owns_container(spec, id, &info)
            || crate::docker::container_state_from_inspect(&info).state != RuntimeState::Running
        {
            return Ok(false);
        }
        if let Some(credentials) = credentials {
            let Some(port) = port else { return Ok(false) };
            let lease = || self.postgres_lease(&spec.name, port, id);
            let Some(original_lease) = lease()? else {
                return Ok(false);
            };
            let mapped = |record: &Value| {
                loopback_mapping(&record["HostConfig"]["PortBindings"]["5432/tcp"], port)
                    && loopback_mapping(&record["NetworkSettings"]["Ports"]["5432/tcp"], port)
            };
            let Some(started) = info["State"]["StartedAt"]
                .as_str()
                .filter(|s| !s.is_empty())
            else {
                return Ok(false);
            };
            if !mapped(&info)
                || !self.service.postgres_accepting(
                    &exact,
                    &credentials,
                    Some(port),
                    self.deadline.min(Instant::now() + DATABASE_ATTEMPT),
                )
                || !self
                    .service
                    .health
                    .tcp_ready("127.0.0.1", port, Duration::from_millis(300), &|| None)
                    .ready
            {
                return Ok(false);
            }
            // A restart, replacement or port reassignment invalidates both
            // successes. Never use a previous pass's evidence for this site.
            let live = docker.inspect(&exact).map_err(runtime_error)?;
            let ready = self.owns_container(spec, id, &live)
                && crate::docker::container_state_from_inspect(&live).state
                    == RuntimeState::Running
                && live["State"]["StartedAt"] == started
                && live["RestartCount"] == info["RestartCount"]
                && mapped(&live)
                && lease()? == Some(original_lease);
            if ready && (restarted || saved.health == "unknown") {
                self.service.store.set_component_runtime(
                    &self.target.deployment_id,
                    &spec.name,
                    ComponentRuntimePatch {
                        health: Some("healthy".into()),
                        state: Some("running".into()),
                        ..Default::default()
                    },
                )?;
            }
            return Ok(ready);
        }
        Ok(self.endpoint_ready(spec, &("container".to_owned(), id.to_owned()), port))
    }

    /// The borrower has neither a PostgreSQL lease nor permission to create
    /// credentials. Use the actual owner under its own mutation guard.
    pub(super) fn shared_postgres(&self, spec: &ComponentSpec) -> Result<bool, ProtocolError> {
        let Some((id, name)) = spec.shared_from.as_deref().and_then(|s| s.split_once('/')) else {
            return Ok(false);
        };
        let service = self.service;
        let Ok(_guard) = service.acquire_mutation(id, MutationOwner::Maintenance) else {
            return Ok(false);
        };
        let Some(row) = service.store.get(id)? else {
            return Ok(false);
        };
        let Some(generation) = service.recoverable_generation(&row)? else {
            return Ok(false);
        };
        let declaration = stored_deployment_specification(&row)?;
        let target = service.saved_site_target(row, declaration, &generation)?;
        let Some(spec) = target.specification.component(name) else {
            return Ok(false);
        };
        let Some(saved) = service
            .store
            .components(id)?
            .into_iter()
            .find(|saved| saved.name == name)
        else {
            return Ok(false);
        };
        if spec.kind != ComponentKind::Postgres
            || spec.shared_from.is_some()
            || !spec.depends_on.is_empty()
            || saved.desired_state != "running"
            || saved.generation != Some(0)
            || saved.kind != "postgres"
            || saved.last_error.is_some()
            || saved.spec_fingerprint != DeploymentStore::component_fingerprint(spec)
        {
            return Ok(false);
        }
        let ports = crate::ports::assigned(&service.database, id, 0).map_err(runtime_error)?;
        SavedSite {
            service,
            target: &target,
            generation: &generation,
            ports: &ports,
            deadline: self.deadline,
        }
        .resume(spec, &saved)
    }

    pub(super) fn compose(
        &self,
        spec: &ComponentSpec,
        saved: &ComponentRow,
        port: Option<u16>,
    ) -> Result<bool, ProtocolError> {
        let id = &self.target.deployment_id;
        let number = self.generation.number;
        let service = self.service;
        let Some(project) = saved.binding_identity.as_deref() else {
            return Ok(false);
        };
        if saved.binding_kind.as_deref() != Some("compose")
            || !service.managed_compose_binding(id, &spec.name, project)?
        {
            return Ok(false);
        }
        let receipts = service.store.compose_completions(id, &spec.name, number)?;
        if spec.finite_services.iter().any(|name| {
            !receipts
                .get(name)
                .is_some_and(|receipt| receipt.generation == number && receipt.exit_code == 0)
        }) {
            return Ok(false);
        }
        if spec.is_finite_workload() {
            return Ok(saved.state == "completed");
        }
        let context = service.compose_context(self.target, spec, &self.generation.path, number)?;
        if context.project != project {
            return Ok(false);
        }
        let Some(start) = service.compose_recovery_starts(self.target, spec, number, &context)?
        else {
            return Ok(false);
        };
        if !start.is_empty() {
            for container in start {
                service
                    .docker
                    .start_container(&container)
                    .map_err(runtime_error)?;
            }
            // Reinspect the project on the next pass. Neither "start" nor an
            // old completion receipt proves the new listeners are healthy.
            return Ok(false);
        }
        Ok(self.endpoint_ready(spec, &("compose".to_owned(), project.to_owned()), port))
    }
}

impl Deployments {
    /// Read-only proof shared by startup and the explicit route recovery
    /// recommendation. Only an empty, verified start list means ready.
    pub(in super::super) fn compose_recovery_starts(
        &self,
        target: &DeploymentTarget,
        spec: &ComponentSpec,
        number: u32,
        context: &ComposeContext,
    ) -> Result<Option<Vec<ExactContainerId>>, ProtocolError> {
        use crate::repository::relocation::compose_rebind::{owned_compose, verify_compose_owner};
        let id = &target.deployment_id;
        let project = &context.project;
        let desires = self.store.compose_service_desires(id, &spec.name)?;
        let files = context
            .files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let mut start = Vec::new();
        let mut seen = BTreeSet::new();
        let mut ready = true;
        for container in self
            .docker
            .compose_container_ids(project)
            .map_err(runtime_error)?
        {
            let info = self.docker.inspect(&container).map_err(runtime_error)?;
            let labels = &info["Config"]["Labels"];
            let Some(name) = labels["com.docker.compose.service"].as_str() else {
                return Ok(None);
            };
            if info["Id"] != container.as_str()
                || labels["com.docker.compose.project"] != project.as_str()
                || labels
                    .get("devcoordinator2.instance")
                    .is_some_and(|instance| {
                        instance.as_str() != Some(self.config.unit_prefix.as_str())
                    })
                || (!spec.services.is_empty() && !spec.services.iter().any(|s| s == name))
                || labels["com.docker.compose.oneoff"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("true"))
            {
                return Ok(None);
            }
            let status = info["State"]["Status"].as_str();
            if spec.finite_services.iter().any(|s| s == name)
                || desires.get(name).is_some_and(|d| d == "stopped")
            {
                // Neither a stopped service nor a completed setup job can
                // supply a live listener for the saved route.
                if status == Some("running") {
                    return Ok(None);
                }
                continue;
            }
            let verify = if status == Some("exited") {
                owned_compose
            } else {
                verify_compose_owner
            };
            verify(
                &info,
                container.as_str(),
                id,
                &target.repository_id,
                &target.worktree_id,
                &spec.name,
                number,
                project,
                &context.cwd,
                &files,
            )?;
            seen.insert(name.to_owned());
            match status {
                Some("running") => {
                    ready &= info
                        .pointer("/State/Health/Status")
                        .is_none_or(|state| state == "healthy");
                }
                Some("exited") => start.push(container),
                _ => ready = false,
            }
        }
        if (!ready && start.is_empty())
            || seen.is_empty()
            || spec.services.iter().any(|name| {
                !spec.finite_services.contains(name)
                    && desires.get(name).is_none_or(|s| s != "stopped")
                    && !seen.contains(name)
            })
        {
            return Ok(None);
        }
        Ok(Some(start))
    }
}
