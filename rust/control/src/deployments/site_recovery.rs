//! Resume an existing assignment. Never apply, allocate, regenerate saved
//! inputs, create a container, or change an operator's stopped intent.
use super::*;
use crate::deployment_state::GenerationRow;
use crate::docker::DockerDeadlineScope;

mod containers;

// Match the route maintenance step. Leave room for other dependencies
// and the final route checks even when one database is unavailable.
const SITE_ATTEMPT: Duration = Duration::from_secs(10);
const DATABASE_ATTEMPT: Duration = Duration::from_secs(5);

/// Only sites that existed at startup receive automatic container recovery.
/// Ordinary Compose outages retain the guarded, explicit recovery action.
/// A maintenance pass consumes one site per step, including across a fence.
#[derive(Default)]
pub(super) struct StartupRoutes {
    pending: Option<BTreeMap<String, (String, String, u32)>>,
    attempts: u32,
}

impl StartupRoutes {
    pub(super) fn new(database: &Database) -> Self {
        Self {
            pending: Self::capture(database).ok(),
            attempts: 0,
        }
    }

    fn capture(
        database: &Database,
    ) -> Result<BTreeMap<String, (String, String, u32)>, ProtocolError> {
        database
            .read(|db| {
                let mut query = db.prepare(
                    "SELECT r.deployment_id,r.domain,r.component,r.generation
                 FROM domain_routes r JOIN deployments d ON d.deployment_id=r.deployment_id
                 WHERE d.current_generation=r.generation AND d.state IN ('running','degraded')",
                )?;
                Ok(query
                    .query_map([], |row| {
                        Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
                    })?
                    .collect::<Result<_, _>>()?)
            })
            .map_err(database_error)
    }
}

impl Deployments {
    pub(crate) fn next_route_interval(&self, interval: Duration) -> Duration {
        let mut sites = self
            .startup_routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sites.pending.as_ref().is_some_and(BTreeMap::is_empty) {
            return interval;
        }
        let delay = Duration::from_secs(1 << sites.attempts.min(6));
        sites.attempts = sites.attempts.saturating_add(1);
        interval.min(delay)
    }

    pub(super) fn finish_site_recovery(&self, id: &str) {
        let mut sites = self
            .startup_routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pending) = &mut sites.pending {
            pending.remove(id);
        }
    }

    fn startup_site(&self, id: &str, route: &ManagedRoute) -> Result<bool, ProtocolError> {
        let mut sites = self
            .startup_routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sites.pending.is_none() {
            sites.pending = Some(StartupRoutes::capture(&self.database)?);
        }
        Ok(sites
            .pending
            .as_ref()
            .and_then(|pending| pending.get(id))
            .is_some_and(|(domain, component, generation)| {
                *domain == route.domain
                    && *component == route.component
                    && Some(*generation) == route.generation
            }))
    }

    /// The caller holds the deployment mutation guard. Return false to keep
    /// the startup assignment pending for the next bounded maintenance pass.
    pub(super) fn reconcile_site(&self, id: &str) -> Result<bool, ProtocolError> {
        let deadline = Instant::now() + SITE_ATTEMPT;
        let _deadline = DockerDeadlineScope::enter(deadline);
        let Some(row) = self.store.get(id)? else {
            return Ok(true);
        };
        if matches!(row.state.as_str(), "applying" | "starting" | "stopping") {
            return Ok(false);
        }

        // Save the rejected lease before any attempted start. The private
        // withdrawal receipt stays intact over failed probes and restarts.
        let mut withdrawn = None;
        let serving = self.check_route(&row, |event| withdrawn = Some(event))?;
        let databases = if let Some((route, runtime)) = &serving
            && !self.startup_site(id, route)?
        {
            let exited = self.databases_needing_recovery(runtime)?;
            if exited.is_empty() {
                return Ok(true);
            }
            Some(exited)
        } else {
            None
        };
        let result = self.resume_site(id, serving.is_some(), databases.as_ref(), deadline);
        // The edge must stop routing immediately, but waiters need only the
        // final outcome of this guarded attempt. Avoid notifying a transient
        // withdrawal followed by recovery in the same step.
        if let Some(event) = withdrawn
            && self
                .database
                .read(
                    |db| Ok(ManagedRoute::read(db, id)?.is_some_and(|route| route.port.is_none())),
                )
                .map_err(database_error)?
        {
            self.publish_route_event(id, Some(event));
        }
        result
    }

    /// A working listener can hide an exited database. Inspect just the
    /// saved, exact container on routine passes. Retry an incomplete start
    /// even if Docker now reports that the container is running.
    fn databases_needing_recovery(
        &self,
        runtime: &ServingRuntime,
    ) -> Result<BTreeSet<String>, ProtocolError> {
        let mut exited = BTreeSet::new();
        for component in &runtime.specification.components {
            if component.kind != ComponentKind::Postgres || !component.depends_on.is_empty() {
                continue;
            }
            let Some(saved) = runtime.bindings.iter().find(|binding| {
                binding.name == component.name && binding.desired_state == "running"
            }) else {
                continue;
            };
            let binding = if let Some(shared) = &component.shared_from {
                let Some((owner, name)) = shared.split_once('/') else {
                    continue;
                };
                self.database
                    .read(|db| {
                        Ok(db
                            .query_row(
                                "SELECT binding_identity,health='unknown' FROM components
                             WHERE deployment_id=$1 AND name=$2 AND type='postgres'
                               AND desired_state='running' AND binding_kind='container'
                               AND binding_identity IS NOT NULL",
                                [owner, name],
                                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                            )
                            .optional()?)
                    })
                    .map_err(database_error)?
            } else if saved.binding_kind.as_deref() == Some("container") {
                saved
                    .binding_identity
                    .clone()
                    .map(|id| (id, saved.health == "unknown"))
            } else {
                None
            };
            if let Some((id, unproven)) = binding
                && let Ok(id) = ExactContainerId::parse(id)
                && (unproven
                    || self.docker.container_state(&id).status.as_deref() == Some("exited"))
            {
                exited.insert(component.name.clone());
            }
        }
        Ok(exited)
    }

    fn resume_site(
        &self,
        id: &str,
        published: bool,
        databases: Option<&BTreeSet<String>>,
        deadline: Instant,
    ) -> Result<bool, ProtocolError> {
        let (route, withdrawal) = self
            .database
            .read_transaction(|db| {
                let route = ManagedRoute::read(db, id)?;
                let receipt = route
                    .as_ref()
                    .map(|route| route.withdrawal(db, id))
                    .transpose()?
                    .flatten();
                Ok((route, receipt))
            })
            .map_err(database_error)?;
        let Some(route) = route else { return Ok(true) };
        let startup = self.startup_site(id, &route)?;
        let original = match withdrawal.as_ref() {
            Some(receipt)
                if matches!(
                    receipt.reason,
                    RouteWithdrawalReason::PortOwnershipUnverified
                        | RouteWithdrawalReason::ListenerUnreachable
                        | RouteWithdrawalReason::ComponentUnhealthy
                        | RouteWithdrawalReason::RuntimeUnverified
                ) =>
            {
                &receipt.route
            }
            None if published => &route,
            _ => return Ok(true),
        };
        let (Some(port), Some(lease), Some(number)) = (
            original.port,
            original.lease_id.as_deref(),
            original.generation,
        ) else {
            return Ok(true);
        };
        let Some(row) = self.store.get(id)? else {
            return Ok(true);
        };
        let Some(generation) = self.recoverable_generation(&row)? else {
            return Ok(true);
        };
        if generation.number != number {
            return Ok(true);
        }
        let spec = stored_deployment_specification(&row)?;
        let Some(endpoint) = spec.route_component() else {
            return Ok(true);
        };
        if endpoint.name != route.component
            || !matches!(
                endpoint.kind,
                ComponentKind::Process | ComponentKind::Docker | ComponentKind::Compose
            )
            || (!startup && !published && endpoint.kind != ComponentKind::Process)
            || DeploymentStore::effective_domain(Some(&row), &spec, &row.source).as_deref()
                != Some(&route.domain)
            || row.domain.as_deref() != Some(&route.domain)
        {
            return Ok(true);
        }
        let valid_lease = self
            .database
            .read(|db| {
                let proof = crate::ports::check_route_lease(
                    db,
                    id,
                    &route.component,
                    port,
                    Some(number),
                    Some(lease),
                )?;
                Ok(matches!(
                    proof,
                    Ok(_) | Err(RouteWithdrawalReason::ComponentUnhealthy)
                ) && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM observed_routes WHERE domain=$1)",
                    [&route.domain],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .map_err(database_error)?;
        if !valid_lease {
            return Ok(true);
        }

        let components = self
            .store
            .components(id)?
            .into_iter()
            .map(|c| (c.name.clone(), c))
            .collect::<BTreeMap<_, _>>();
        // The saved specification reader validates historical process
        // records and fills neutral defaults. Their fingerprints still
        // cover the original fields, without those later defaults.
        let Ok(recorded) = serde_json::from_str::<serde_json::Value>(&row.spec_json) else {
            return Ok(true);
        };
        if components
            .get(&route.component)
            .is_none_or(|c| c.desired_state != "running")
            || components.len() != spec.components.len()
            || spec
                .components
                .iter()
                .enumerate()
                .any(|(index, component)| {
                    components.get(&component.name).is_none_or(|saved| {
                        let expected = if DeploymentStore::is_generation_scoped(component) {
                            number
                        } else {
                            0
                        };
                        let original = &recorded["components"][index];
                        let fingerprint = if original.get("compose_file").is_some() {
                            DeploymentStore::fingerprint(original)
                        } else {
                            DeploymentStore::component_fingerprint(component)
                        };
                        saved.kind != component.kind.as_str()
                            || saved.order_index as usize != index
                            || component.order != index
                            || saved.generation != Some(expected)
                            || saved.spec_fingerprint != fingerprint
                            || saved.last_error.is_some()
                            || !matches!(saved.state.as_str(), "running" | "completed" | "stopped")
                    })
                })
        {
            return Ok(true);
        }
        let mut ports = crate::ports::assigned(&self.database, id, 0).map_err(runtime_error)?;
        ports.extend(crate::ports::assigned(&self.database, id, number).map_err(runtime_error)?);
        if ports.get(&route.component) != Some(&port) {
            return Ok(true);
        }
        let target = self.saved_site_target(row, spec, &generation)?;
        let site = SavedSite {
            service: self,
            target: &target,
            generation: &generation,
            ports: &ports,
            deadline,
        };
        if let Some(databases) = databases {
            // A live listener can mask an exited database. Inspect only
            // managed PostgreSQL here. Never turn this periodic check into
            // an implicit restart of ordinary Docker or Compose services.
            for component in &target.specification.components {
                let saved = &components[&component.name];
                if databases.contains(&component.name)
                    && component.kind == ComponentKind::Postgres
                    && component.depends_on.is_empty()
                    && saved.desired_state == "running"
                    && let Err(error) = site.resume(component, saved)
                {
                    tracing::warn!(code=%error.code, deployment_id=%id, component=%component.name,
                        "saved database could not resume");
                }
            }
            return Ok(true);
        }
        let mut ready = BTreeSet::new();
        let mut retry = false;
        // The configuration compiler requires depends_on to reference an
        // earlier component. Keep unrelated branches moving if one is late.
        for component in &target.specification.components {
            let saved = &components[&component.name];
            if saved.desired_state != "running"
                || component
                    .depends_on
                    .iter()
                    .any(|name| !ready.contains(name))
            {
                continue;
            }
            match site.resume(component, saved) {
                Ok(true) => {
                    ready.insert(component.name.clone());
                }
                Ok(false) => retry = true,
                Err(error) => {
                    tracing::warn!(code=%error.code, deployment_id=%id, component=%component.name,
                        "saved component could not resume");
                    retry = true;
                }
            }
        }
        if !ready.contains(&route.component) {
            let reason = RouteWithdrawalReason::ComponentUnhealthy;
            if published && self.withdraw_route(id, &route, reason)? {
                self.publish_route_event(id, Some((route.component, reason)));
            }
            return Ok(!retry);
        }
        if !published {
            // The component, real listener, lease and generation must still
            // match after the probes. Never adopt another lease on this port.
            if self
                .route_runtime_failure(id, &route.component, port, Some(&route.domain))?
                .is_some()
            {
                return Ok(false);
            }
            self.store.restore_withdrawn_route(id, original)?;
            // Only reverse a state transition made by the route guard.
            // An independently stopped Compose worker must stay degraded.
            if withdrawal.is_some_and(|receipt| receipt.was_running) {
                self.recompute_state(&target)?;
            }
            self.routes.publish_current()?;
            self.publish_route_event(id, None);
        }
        Ok(!retry)
    }

    fn recoverable_generation(
        &self,
        row: &DeploymentRow,
    ) -> Result<Option<GenerationRow>, ProtocolError> {
        let Some(number) = row.current_generation else {
            return Ok(None);
        };
        let now = self.store.current_timestamp()?;
        if !matches!(row.state.as_str(), "running" | "degraded")
            || row
                .ttl_expires_at
                .as_ref()
                .is_some_and(|expiry| expiry <= &now)
        {
            return Ok(None);
        }
        let generations = self.store.generations(&row.deployment_id)?;
        if generations
            .iter()
            .any(|g| g.number > number && matches!(g.state.as_str(), "failed" | "candidate"))
        {
            return Ok(None);
        }
        Ok(generations.into_iter().find(|g| {
            g.number == number && g.state == "current" && g.fingerprint == row.spec_fingerprint
        }))
    }

    fn saved_site_target(
        &self,
        row: DeploymentRow,
        spec: DeploymentSpec,
        generation: &GenerationRow,
    ) -> Result<DeploymentTarget, ProtocolError> {
        let id = &row.deployment_id;
        self.registry.ensure_deployment_execution_available(
            &row.repository_id,
            &row.worktree_id,
            id,
        )?;
        let uid = row.created_by_uid;
        let gid = primary_gid(uid).map_err(systemd_error)?;
        let worktree = self.worktree_path(&row.worktree_id)?;
        let origin = self.store.generation_origin(id, generation.number)?;
        if let Some(origin) = &origin {
            crate::deployment_origin::resolve_for_execution(
                &self.registry,
                origin,
                &row.repository_id,
                uid,
                gid,
            )?;
        }
        let caller = Caller {
            via_edge: false,
            pid: 0,
            uid,
            gid,
            client_kind: devcoordinator2_api::ClientKind::Other,
            model: None,
            effort: None,
            client_session: None,
            work: None,
            identity: None,
        };
        let target = Self::target_from_record(row, worktree, spec, &caller)?;
        if origin.is_none() {
            self.pin_declared_source(&target)?;
        }
        self.ensure_project_runtime(&target)?;
        if !self.valid_recovery_path(&target, generation, origin.is_some()) {
            return Err(ProtocolError::new(
                ErrorCode::ConfigurationConflict,
                "saved site generation path differs from its registered source",
            ));
        }
        Ok(target)
    }

    pub(super) fn valid_recovery_path(
        &self,
        target: &DeploymentTarget,
        generation: &GenerationRow,
        explicit_candidate: bool,
    ) -> bool {
        // Only ordinary worktree deployments run from a mutable source.
        // A rollback can assign a new number to an older retained path.
        (!explicit_candidate && target.source == "worktree" && generation.path == target.worktree)
            || self
                .files
                .owned_generation(&target.deployment_id, &generation.path)
                .is_some()
    }
}

struct SavedSite<'a> {
    service: &'a Deployments,
    target: &'a DeploymentTarget,
    generation: &'a GenerationRow,
    ports: &'a BTreeMap<String, u16>,
    deadline: Instant,
}

impl SavedSite<'_> {
    fn resume(&self, spec: &ComponentSpec, saved: &ComponentRow) -> Result<bool, ProtocolError> {
        if Instant::now() >= self.deadline {
            return Ok(false);
        }
        let port = self.ports.get(&spec.name).copied();
        if spec.wants_port && DeploymentStore::is_owned(spec) && port.is_none() {
            return Ok(false);
        }
        match spec.kind {
            ComponentKind::External => {
                let Some((host, port)) = spec.tcp.as_deref().and_then(|s| s.rsplit_once(':'))
                else {
                    return Ok(false);
                };
                Ok(port.parse().is_ok_and(|port| {
                    self.service
                        .health
                        .tcp_ready(host, port, Duration::from_millis(300), &|| None)
                        .ready
                }))
            }
            ComponentKind::Process => self.process(spec, saved, port),
            ComponentKind::Postgres if spec.shared_from.is_some() => self.shared_postgres(spec),
            ComponentKind::Postgres | ComponentKind::Docker => self.container(spec, saved, port),
            ComponentKind::Compose => self.compose(spec, saved, port),
        }
    }

    fn process(
        &self,
        spec: &ComponentSpec,
        saved: &ComponentRow,
        port: Option<u16>,
    ) -> Result<bool, ProtocolError> {
        let service = self.service;
        let unit = process_unit_name(
            &service.config.deploy_unit_prefix(),
            &self.target.deployment_id,
            &spec.name,
            self.generation.number,
        );
        if saved.binding_kind.as_deref() != Some("unit")
            || saved.binding_identity.as_deref() != Some(unit.as_str())
        {
            return Ok(false);
        }
        let state = service
            .systemd
            .process_state(&unit)
            .map_err(systemd_error)?;
        let start = match state.active_state.as_str() {
            "active" => false,
            "absent" | "inactive" | "failed" => true,
            _ => return Ok(false),
        };
        if start {
            if port.is_some_and(|port| !service.port_availability.bindable(port)) {
                return Ok(false);
            }
            // A missing saved input is a hold, never an instruction to issue
            // credentials, create a replacement environment or start a unit.
            service.saved_environment_path(self.target, spec, self.generation.number)?;
            service.store.set_component_runtime(
                &self.target.deployment_id,
                &spec.name,
                ComponentRuntimePatch {
                    health: Some("unknown".into()),
                    ..Default::default()
                },
            )?;
            service.start_component(
                self.target,
                spec,
                self.generation.number,
                &self.generation.path,
                self.ports,
                true,
            )?;
        }
        if service
            .systemd
            .process_state(&unit)
            .map_err(systemd_error)?
            .state
            != "running"
            || !self.endpoint_ready(spec, &("unit".to_owned(), unit), port)
        {
            return Ok(false);
        }
        if start || saved.health != "healthy" {
            service.store.set_component_runtime(
                &self.target.deployment_id,
                &spec.name,
                ComponentRuntimePatch {
                    health: Some("healthy".into()),
                    state: Some("running".into()),
                    ..Default::default()
                },
            )?;
        }
        Ok(true)
    }

    fn endpoint_ready(
        &self,
        spec: &ComponentSpec,
        binding: &(String, String),
        port: Option<u16>,
    ) -> bool {
        let Some(port) = port else {
            return !spec.wants_port;
        };
        if !self.service.binding_owns_port(spec, binding, port) {
            return false;
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if let Some(health) = &spec.health
            && health.kind == crate::repository_config::HealthKind::Http
        {
            // Allow one full request at normal apply latency. The scheduler
            // supplies retries without holding maintenance for the full apply.
            let timeout = Duration::from_secs(health.timeout_seconds).min(remaining);
            self.service
                .health
                .http_probe(port, health.path.as_deref().unwrap_or("/"), timeout)
        } else {
            let timeout = Duration::from_millis(400).min(remaining);
            self.service
                .health
                .tcp_ready("127.0.0.1", port, timeout, &|| None)
                .ready
        }
    }
}
