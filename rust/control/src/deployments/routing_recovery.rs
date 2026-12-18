use super::*;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Recovery {
    Restored,
    Deferred,
    NotApplicable,
}

impl Deployments {
    /// Advisory only. Do not start a service, change intent, allocate a lease,
    /// record a finite completion, or publish anything from a status read.
    pub(super) fn compose_route_action(
        &self,
        target: &DeploymentTarget,
        selected: Option<u32>,
        components: &[Component],
        reason: Option<RouteWithdrawalReason>,
    ) -> Result<Option<devcoordinator2_api::recovery::RecoveryOption>, ProtocolError> {
        let (Some(row), Some(number), Some(spec), Some(reason)) = (
            target.row.as_ref(),
            selected,
            target.specification.route_component(),
            reason,
        ) else {
            return Ok(None);
        };
        if spec.kind != ComponentKind::Compose
            || !spec.independent_control
            || row.state != "degraded"
            || row.current_generation != selected
            || !matches!(
                reason,
                RouteWithdrawalReason::PortOwnershipUnverified
                    | RouteWithdrawalReason::ListenerUnreachable
                    | RouteWithdrawalReason::ComponentUnhealthy
            )
            || components.iter().any(|component| {
                !matches!(component.state.as_str(), "running" | "completed")
                    || component.health != "healthy"
                    || component.last_error.as_deref().is_some_and(|error| {
                        component.name != spec.name || error != "route_lease_conflict"
                    })
            })
        {
            return Ok(None);
        }
        let id = &target.deployment_id;
        let Some(live) = components
            .iter()
            .find(|component| component.name == spec.name)
        else {
            return Ok(None);
        };
        let (Some(port), Some(lease), Some(identity)) = (
            live.port,
            live.lease_id.as_deref(),
            live.binding.identity.as_deref(),
        ) else {
            return Ok(None);
        };
        if !live.owned
            || live.r#type != "compose"
            || live.generation != Some(0)
            || live.state != "running"
            || live.binding.kind.as_deref() != Some("compose")
            || !compose_services_ready(live, spec, number)
            || self
                .registry
                .ensure_deployment_execution_available(&row.repository_id, &row.worktree_id, id)
                .is_err()
        {
            return Ok(None);
        }
        let Some(generation) = self.store.generation(id, number)? else {
            return Ok(None);
        };
        if generation.state != "current"
            || generation.fingerprint != row.spec_fingerprint
            || stored_deployment_specification(row)
                .ok()
                .as_ref()
                .and_then(DeploymentSpec::route_component)
                != Some(spec)
        {
            return Ok(None);
        }
        // Explicit origins have already passed origin_target's read-only
        // identity check. Never acquire a new source pin from status.
        if self.store.generation_origin(id, number)?.is_none() {
            let identity = crate::repository::resolve_worktree(
                &target.worktree,
                Some((target.caller_uid, target.caller_gid)),
            )
            .and_then(|info| self.registry.observed_identity_for_info(&info));
            if identity.ok() != Some((row.repository_id.clone(), row.worktree_id.clone())) {
                return Ok(None);
            }
        }
        if (generation.path != target.worktree
            && self.files.owned_generation(id, &generation.path).is_none())
            || !self
                .compose_context(target, spec, &generation.path, number)
                .is_ok_and(|context| context.project == identity)
            || self.route_runtime_failure(id, &spec.name, port)?.is_some()
        {
            return Ok(None);
        }
        // Reconfirm the recorded route, selected generation and stable lease
        // after the live probes. A replacement lease on the same port is
        // insufficient, even when it belongs to this deployment.
        let domain =
            DeploymentStore::effective_domain(Some(row), &target.specification, &target.source);
        let exact = self
            .database
            .read_transaction(|connection| {
                let Some(route) = ManagedRoute::read(connection, id)? else {
                    return Ok(false);
                };
                let Some(withdrawal) = route.withdrawal(connection, id)? else {
                    return Ok(false);
                };
                Ok(withdrawal.was_running
                    && withdrawal.reason == reason
                    && route.component == spec.name
                    && route.generation == selected
                    && Some(route.domain.as_str()) == domain.as_deref()
                    && withdrawal.route.port == Some(port)
                    && withdrawal.route.lease_id.as_deref() == Some(lease)
                    && withdrawal.route.lease_failure(connection, id)?.is_none()
                    && !connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM compose_service_desires WHERE deployment_id=$1 AND component=$2 AND desired_state!='running')",
                        (id, &spec.name), |row| row.get::<_, bool>(0),
                    )?)
            })
            .map_err(database_error)?;
        if !exact
            || !self.store.components(id)?.iter().any(|saved| {
                saved.name == spec.name
                    && saved.desired_state == "running"
                    && saved.generation == Some(0)
                    && saved.last_error.is_none()
                    && saved.binding_kind.as_deref() == Some("compose")
                    && saved.binding_identity.as_deref() == Some(identity)
                    && saved.spec_fingerprint == DeploymentStore::component_fingerprint(spec)
            })
            || self.store.get(id)?.as_ref() != Some(row)
            || self
                .busy
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(id)
                .is_some_and(|entry| entry.owner.is_some() || entry.pending > 0)
        {
            return Ok(None);
        }
        Ok(Some(devcoordinator2_api::recovery::RecoveryOption {
            id: "restore-compose-route".into(),
            action: devcoordinator2_api::recovery::Action::Repair,
            operation: Some("deployment.start".into()),
            target: Some(id.clone()),
            effect: format!(
                "Start component {} on deployment {id} to recheck health and restore the route for generation {number}.",
                spec.name
            ),
            cost: Some(
                "Uses the existing Compose project and stable port without a rebuild.".into(),
            ),
            risk: Some("Start may resume stopped services if their state changes.".into()),
            prerequisites: vec![
                "Confirm the same component, generation and lease are still selected.".into(),
            ],
            independent_work_safe: true,
            user_action_required: false,
        }))
    }
}

fn compose_services_ready(live: &Component, spec: &ComponentSpec, number: u32) -> bool {
    let services = live.services.as_deref().unwrap_or_default();
    services.iter().any(|service| service.role == "running")
        && spec
            .services
            .iter()
            .all(|name| services.iter().any(|service| &service.name == name))
        && services.iter().all(|service| {
            if spec.finite_services.contains(&service.name) {
                service.state == "completed"
                    && live.completed_services.as_ref().is_some_and(|receipts| {
                        receipts.iter().any(|receipt| {
                            receipt.service == service.name
                                && receipt.generation == number
                                && receipt.exit_code == 0
                        })
                    })
            } else {
                service.state == "running"
                    && service.desired_state == "running"
                    && service.containers > 0
            }
        })
}

/// Restore only a missing process for the exact committed routed generation.
/// This runs before ordinary route validation, because validation intentionally
/// withdraws a route whose listener is absent. No lease, generation, source,
/// environment or deployment intent is created by this path.
pub(crate) fn restore_route(
    deployments: &Deployments,
    deployment_id: &str,
) -> Result<Recovery, ProtocolError> {
    let Some(route) = deployments
        .database
        .read(|connection| ManagedRoute::read(connection, deployment_id))
        .map_err(database_error)?
    else {
        return Ok(Recovery::NotApplicable);
    };
    let Some(generation) = route.generation else {
        return Ok(Recovery::NotApplicable);
    };
    let component_name = route.component.clone();
    let row = deployments
        .store
        .get(deployment_id)?
        .ok_or_else(|| not_found(deployment_id))?;
    if matches!(row.state.as_str(), "applying" | "starting" | "stopping") {
        return Ok(Recovery::Deferred);
    }
    if row.current_generation != Some(generation) {
        return Ok(Recovery::NotApplicable);
    }
    let stored = deployments
        .store
        .components(deployment_id)?
        .into_iter()
        .find(|component| component.name == component_name)
        .ok_or_else(|| {
            ProtocolError::new(ErrorCode::DeploymentNotFound, "routed component is missing")
        })?;
    if stored.desired_state != "running" || stored.generation != Some(generation) {
        return Ok(Recovery::NotApplicable);
    }
    let caller = Caller {
        via_edge: false,
        pid: 0,
        uid: row.created_by_uid,
        gid: primary_gid(row.created_by_uid).map_err(systemd_error)?,
        client_kind: devcoordinator2_api::ClientKind::Other,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    };
    let target = deployments.resolve_recorded_target(deployment_id, &caller)?;
    // Recovery uses the saved deployment and component fingerprint for the
    // applied generation, independently of later declaration edits.
    let saved_spec: serde_json::Value = serde_json::from_str(&row.spec_json).map_err(|_| {
        ProtocolError::new(
            ErrorCode::InternalError,
            "stored deployment specification is invalid",
        )
    })?;
    let saved: ComponentSpec = saved_spec
        .get("components")
        .and_then(Value::as_array)
        .and_then(|components| {
            components.iter().find(|value| {
                value.get("name").and_then(Value::as_str) == Some(component_name.as_str())
            })
        })
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::InternalError,
                "saved routed component is invalid",
            )
        })?;
    if DeploymentStore::component_fingerprint(&saved) != stored.spec_fingerprint
        || saved.is_finite_workload()
        || saved.kind != ComponentKind::Process
    {
        return Ok(Recovery::NotApplicable);
    }
    let identity = stored.binding_identity.clone().ok_or_else(|| {
        ProtocolError::new(
            ErrorCode::DeploymentActionFailed,
            "saved routed process identity is missing",
        )
    })?;
    let expected = process_unit_name(
        &deployments.config.deploy_unit_prefix(),
        deployment_id,
        &component_name,
        generation,
    );
    if stored.binding_kind.as_deref() != Some("unit") || identity != expected {
        return Ok(Recovery::NotApplicable);
    }
    let state = deployments
        .systemd
        .process_state(&identity)
        .map_err(systemd_error)?;
    if matches!(state.active_state.as_str(), "activating" | "deactivating") {
        return Ok(Recovery::Deferred);
    }
    let port = deployments.database.read(|connection| {
        let withdrawal = route.withdrawal(connection, deployment_id)?;
        if withdrawal.as_ref().is_some_and(|receipt| matches!(receipt.reason,
            RouteWithdrawalReason::DomainConflict | RouteWithdrawalReason::LeaseMismatch
            | RouteWithdrawalReason::GenerationMismatch | RouteWithdrawalReason::BindingMismatch)) {
            return Ok(None);
        }
        let stable = connection.query_row(
            "SELECT port,lease_id FROM port_assignments WHERE deployment_id=$1 AND component=$2 AND generation=0 AND lease_id IS NOT NULL",
            crate::database::params![deployment_id, component_name],
            |row| Ok((row.get::<_, u16>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        let Some((port, lease)) = stable else {
            return Ok(None);
        };
        // A withdrawal clears the public fields, not the identity that must
        // match. Recheck the rejected route even on subsequent passes.
        let original = withdrawal.as_ref().map(|saved| &saved.route)
            .or_else(|| route.port.is_some().then_some(&route));
        if original.is_some_and(|original| original.port != Some(port)
            || original.lease_id.as_ref() != Some(&lease)) {
            return Ok(None);
        }
        Ok(Some(port))
    }).map_err(database_error)?;
    let Some(port) = port else {
        return Ok(Recovery::NotApplicable);
    };
    if route.port.is_some() && state.active_state == "active" {
        // The normal validator will prove the existing listener and health;
        // avoid rewriting a healthy route or restarting its unit.
        return Ok(Recovery::NotApplicable);
    }
    if !deployments.port_availability.bindable(port)
        && !deployments.systemd.owns_tcp_listener(&identity, port)
    {
        return Ok(Recovery::NotApplicable);
    }
    let generation_path = deployments
        .store
        .generation(deployment_id, generation)?
        .map(|generation| generation.path)
        .ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::DeploymentActionFailed,
                "saved generation path is missing",
            )
        })?;
    if state.active_state != "active" {
        deployments.ensure_project_runtime(&target)?;
    }
    let environment_file = deployments
        .files
        .environment_path(deployment_id, &component_name, generation)
        .map_err(file_apply_error)?;
    let working_directory = generation_path
        .join(&saved.cwd)
        .canonicalize()
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::DeploymentActionFailed,
                "saved process working directory is unavailable",
            )
            .with_detail(error.to_string())
        })?;
    if !working_directory.starts_with(&generation_path) {
        return Ok(Recovery::NotApplicable);
    }
    // A reader may already hold the old healthy component row when the new
    // process becomes running. Status reads the route after the live runtime,
    // so withdraw its publishable binding before restarting or proving health.
    // The stable port allocation, generation and desired intent remain intact.
    if route.port.is_some() {
        deployments.store.set_route(
            Some(&route.domain),
            deployment_id,
            Some(&component_name),
            None,
            Some(generation),
        )?;
    }
    deployments.store.set_component_runtime(
        deployment_id,
        &component_name,
        ComponentRuntimePatch {
            health: Some("unknown".into()),
            ..Default::default()
        },
    )?;
    deployments.routes.publish_current()?;
    if state.active_state != "active" {
        let log_path = deployments
            .files
            .reserve_process_log(
                deployment_id,
                &component_name,
                generation,
                row.created_by_uid,
                primary_gid(row.created_by_uid).map_err(systemd_error)?,
            )
            .map_err(file_apply_error)?;
        deployments
            .systemd
            .start_persistent(&PersistentUnitSpec {
                unit: identity.clone(),
                slice_name: deployment_slice(
                    &deployments.config.deploy_unit_prefix(),
                    deployment_id,
                ),
                uid: row.created_by_uid,
                gid: primary_gid(row.created_by_uid).map_err(systemd_error)?,
                working_directory,
                environment_file,
                command: saved.command.iter().map(OsString::from).collect(),
                log_path,
                allow_new_privileges: saved.allow_new_privileges,
            })
            .map_err(|error| {
                apply_runtime_error("saved routed process failed to restart", error)
            })?;
    }
    let mut ports =
        crate::ports::assigned(&deployments.database, deployment_id, 0).map_err(runtime_error)?;
    ports.insert(component_name.clone(), port);
    let readiness = deployments.prove_health(
        &target,
        &saved,
        &("unit".into(), identity.clone()),
        &ports,
        generation,
    )?;
    if !readiness.ready {
        return Ok(Recovery::Deferred);
    }
    deployments.store.set_component_runtime(
        deployment_id,
        &component_name,
        ComponentRuntimePatch {
            desired_state: Some("running".into()),
            state: Some("running".into()),
            health: Some("healthy".into()),
            generation: Some(Some(generation)),
            binding_kind: Some(Some("unit".into())),
            binding_identity: Some(Some(identity)),
            last_error: Some(None),
            ..Default::default()
        },
    )?;
    deployments.store.set_route(
        Some(&route.domain),
        deployment_id,
        Some(&component_name),
        Some(port),
        Some(generation),
    )?;
    // A prior lease withdrawal marks the deployment degraded. Recompute from
    // every component so a recovered route clears that marker only when the
    // rest of the deployment is healthy too.
    deployments.recompute_state(&target)?;
    Ok(Recovery::Restored)
}
