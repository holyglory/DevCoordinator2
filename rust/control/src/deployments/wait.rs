//! Deployment state observation through the existing owned-event scheduler.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Deployments;
use super::status::StatusRead;
use crate::access::Caller;
use crate::daemon::{DeferredOperation, WaitContext};
use crate::events::{EventService, EventVisibility};
use crate::request_deadline::{observation_deadline, parse_deadline, wait_deadline_error};
use devcoordinator2_api::{ErrorCode, ProtocolError, params, results};

type Visibility = Arc<dyn Fn() -> Result<EventVisibility, ProtocolError> + Send + Sync>;

// Dropping the observer on timeout or socket disconnect must stop the
// caller-scoped Git and digest commands, even on the first observation.
#[derive(Default)]
struct Observation(Arc<AtomicBool>);

impl Drop for Observation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn check_deadline(deadline: tokio::time::Instant, id: Option<&str>) -> Result<(), ProtocolError> {
    if tokio::time::Instant::now() >= deadline {
        return Err(wait_deadline_error(
            "deployment did not reach the requested state before the deadline",
            None,
            None,
            id.map(str::to_owned),
        ));
    }
    Ok(())
}

impl Deployments {
    pub(crate) fn prepare_wait(
        &self,
        request: params::DeploymentWait,
        caller: Caller,
        events: EventService,
        visibility: Visibility,
        wait: WaitContext,
    ) -> Result<DeferredOperation, ProtocolError> {
        let deadline = parse_deadline(&request.deadline_at)?;
        check_deadline(deadline, request.deployment_id.as_deref())?;
        let service = self.clone();
        Ok(Box::pin(async move {
            let observation = Observation::default();
            let observe = || {
                let service = service.clone();
                let request = request.clone();
                let caller = caller.clone();
                let visibility = visibility.clone();
                let cancelled = observation.0.clone();
                wait.blocking(move || {
                    check_deadline(deadline, request.deployment_id.as_deref())?;
                    service.wait_status(&request, &caller, &visibility, &cancelled)
                })
            };
            let current = observe().await?;
            // A completed worker can be polled late on a busy runtime.
            check_deadline(deadline, Some(&current.deployment_id))?;
            if deployment_wait_satisfied(&current, request.state) {
                return encode(current);
            }
            let deployment_id = current.deployment_id;
            loop {
                check_deadline(deadline, Some(&deployment_id))?;
                let subscription_events = events.clone();
                let subscription_visibility = visibility.clone();
                let target = deployment_id.clone();
                let heartbeat = observation_deadline(&request.deadline_at)?;
                let subscription = wait
                    .blocking(move || {
                        subscription_events.subscribe_with_visibility(
                            params::EventWait {
                                cursor: None,
                                filters: vec![params::EventFilter {
                                    filter_id: "deployment-wait".into(),
                                    categories: vec![params::EventCategory::Deployment],
                                    kinds: vec![],
                                    repository_ids: vec![],
                                    deployment_ids: vec![target],
                                    deadline_at: Some(heartbeat),
                                }],
                                limit: 10,
                            },
                            subscription_visibility,
                        )
                    })
                    .await?;
                // Arm first: a change between the first status read and this
                // subscription must not require an event that is already past.
                let latest = observe().await?;
                check_deadline(deadline, Some(&deployment_id))?;
                if latest.deployment_id != deployment_id {
                    return Err(ProtocolError::new(
                        ErrorCode::ConfigurationConflict,
                        "the deployment selected by this path changed during the wait",
                    ));
                }
                if deployment_wait_satisfied(&latest, request.state) {
                    return encode(latest);
                }
                // Heartbeats also observe out-of-band source changes. They do
                // not extend the absolute preparation/observation budget.
                let _ = subscription.receive().await?;
            }
        }))
    }

    fn wait_status(
        &self,
        request: &params::DeploymentWait,
        caller: &Caller,
        visibility: &Visibility,
        cancelled: &AtomicBool,
    ) -> Result<results::DeploymentStatus, ProtocolError> {
        use params::DeploymentWaitState::*;
        let mode = match request.state {
            Applied | RouteAcknowledged => StatusRead::Runtime,
            Ready | SourceCurrent | SourceChecked => StatusRead::Full(cancelled),
        };
        let status = self.read_status(
            request.path.as_deref(),
            request.name.as_deref(),
            request.deployment_id.as_deref(),
            caller,
            mode,
        )?;
        // Even the first check may block past a public grant revocation.
        if !caller.is_local() {
            let current = visibility()?;
            if !current.unrestricted && !current.deployment_ids.contains(&status.deployment_id) {
                return Err(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "deployment viewer access is required",
                ));
            }
        }
        Ok(status)
    }
}

fn encode(status: results::DeploymentStatus) -> Result<serde_json::Value, ProtocolError> {
    serde_json::to_value(results::DeploymentWaitResult {
        completed: true,
        timed_out: false,
        status,
    })
    .map_err(|_| ProtocolError::new(ErrorCode::InternalError, "cannot encode deployment wait"))
}

fn deployment_wait_satisfied(
    status: &results::DeploymentStatus,
    state: params::DeploymentWaitState,
) -> bool {
    match state {
        params::DeploymentWaitState::Applied => {
            status.current_generation.is_some() && status.state != "applying"
        }
        params::DeploymentWaitState::Ready => status.readiness.as_ref().is_some_and(|r| r.ready),
        params::DeploymentWaitState::SourceChecked => status
            .readiness
            .as_ref()
            .is_some_and(|r| r.pending_apply.is_some()),
        params::DeploymentWaitState::SourceCurrent => status
            .readiness
            .as_ref()
            .is_some_and(|r| r.pending_apply == Some(false)),
        params::DeploymentWaitState::RouteAcknowledged => {
            status.route_port.is_some() && status.state == "running"
        }
    }
}
