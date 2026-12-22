use super::*;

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
        let explicit_candidate = self.store.generation_origin(id, number)?.is_some();
        if !explicit_candidate {
            let identity = crate::repository::resolve_worktree(
                &target.worktree,
                Some((target.caller_uid, target.caller_gid)),
            )
            .and_then(|info| self.registry.observed_identity_for_info(&info));
            if identity.ok() != Some((row.repository_id.clone(), row.worktree_id.clone())) {
                return Ok(None);
            }
        }
        if !self.valid_recovery_path(target, &generation, explicit_candidate)
            || !self
                .compose_context(target, spec, &generation.path, number)
                .is_ok_and(|context| {
                    context.project == identity
                        && self
                            .compose_recovery_starts(target, spec, number, &context)
                            .is_ok_and(|starts| starts.is_some_and(|ids| ids.is_empty()))
                })
            || self
                .route_runtime_failure(id, &spec.name, port, row.domain.as_deref())?
                .is_some()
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
