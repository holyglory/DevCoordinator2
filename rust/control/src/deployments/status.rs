//! Source checks for ordinary status must fit inside the client read budget.
//! Runtime-only observations never use a checkout to infer what is running.
use super::*;
use devcoordinator2_api::results::SourceCheckLimit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

// Leave capacity for runtime reads even if several unrelated filesystems stall.
const MAX_STATUS_CHECKS: usize = 4;
const SOURCE_BUDGET: Duration = Duration::from_secs(2);

// Source I/O can outlive a response, even after cancellation. Hold the entry
// until the actual reader exits. Do not retain or reuse its result.
#[derive(Clone, Default)]
pub(super) struct SourceChecks(Arc<Mutex<HashSet<String>>>);

struct Reading {
    checks: SourceChecks,
    deployment_id: String,
}

impl SourceChecks {
    fn begin(&self, id: &str) -> Option<Reading> {
        let mut active = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.len() >= MAX_STATUS_CHECKS || !active.insert(id.to_owned()) {
            return None;
        }
        Some(Reading {
            checks: self.clone(),
            deployment_id: id.into(),
        })
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.checks
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.deployment_id);
    }
}

impl Deployments {
    pub fn status(
        &self,
        path: Option<&str>,
        name: Option<&str>,
        deployment_id: Option<&str>,
        caller: &Caller,
    ) -> Result<DeploymentStatus, ProtocolError> {
        self.read_status(path, name, deployment_id, caller, StatusRead::Bounded)
    }

    pub(crate) fn runtime_status(
        &self,
        path: Option<&str>,
        name: Option<&str>,
        deployment_id: Option<&str>,
        caller: &Caller,
    ) -> Result<DeploymentStatus, ProtocolError> {
        self.read_status(path, name, deployment_id, caller, StatusRead::Runtime)
    }

    pub(super) fn read_status(
        &self,
        path: Option<&str>,
        name: Option<&str>,
        deployment_id: Option<&str>,
        caller: &Caller,
        mode: StatusRead<'_>,
    ) -> Result<DeploymentStatus, ProtocolError> {
        let started = Instant::now();
        if let Some(id) = deployment_id
            && self.store.observed_exists(id)?
        {
            return self.store.observed_status(id)?.ok_or_else(|| not_found(id));
        }
        let row = if let Some(id) = deployment_id {
            self.store.get(id)?.ok_or_else(|| not_found(id))?
        } else {
            // Path selectors must still identify the real checkout. A read
            // never registers an unrelated checkout or changes a source pin.
            let target = self.resolve_target_readonly(path, name, None, caller)?;
            target
                .row
                .filter(|row| {
                    row.repository_id == target.repository_id
                        && row.worktree_id == target.worktree_id
                        && row.name == target.specification.name
                        && row.source == target.source
                })
                .ok_or_else(|| not_found(&target.deployment_id))?
        };
        if matches!(mode, StatusRead::Runtime) {
            return self.runtime_projection(row, SourceCheckLimit::Skipped);
        }
        let Some(reading) = self.source_checks.begin(&row.deployment_id) else {
            return self.runtime_projection(row, SourceCheckLimit::Busy);
        };
        if let StatusRead::Full(cancelled) = mode {
            return self.checked_status(row, caller, cancelled);
        }
        if started.elapsed() >= SOURCE_BUDGET {
            return self.runtime_projection(row, SourceCheckLimit::TimedOut);
        }
        let id = row.deployment_id.clone();
        let service = self.clone();
        let caller = caller.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (send, receive) = mpsc::sync_channel(1);
        if thread::Builder::new()
            .name("deployment-source".into())
            .spawn(move || {
                let result = service.checked_status(row, &caller, &stop);
                drop(reading);
                let _ = send.send(result);
            })
            .is_err()
        {
            let current = self.store.get(&id)?.ok_or_else(|| not_found(&id))?;
            return self.runtime_projection(current, SourceCheckLimit::Busy);
        }
        match receive.recv_timeout(SOURCE_BUDGET.saturating_sub(started.elapsed())) {
            Ok(status) => status,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProtocolError::new(
                ErrorCode::InternalError,
                "deployment source check ended unexpectedly",
            )),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancelled.store(true, Ordering::Release);
                // The selected generation or route may have changed during I/O.
                let current = self.store.get(&id)?.ok_or_else(|| not_found(&id))?;
                self.runtime_projection(current, SourceCheckLimit::TimedOut)
            }
        }
    }

    fn runtime_projection(
        &self,
        row: DeploymentRow,
        limit: SourceCheckLimit,
    ) -> Result<DeploymentStatus, ProtocolError> {
        let specification = stored_deployment_specification(&row)?;
        let mut status = self.managed_status(&ResolvedDeployment { row, specification })?;
        if let Some(readiness) = &mut status.readiness {
            readiness.source_check_limit = Some(limit);
        }
        Ok(status)
    }

    fn checked_status(
        &self,
        row: DeploymentRow,
        caller: &Caller,
        cancelled: &AtomicBool,
    ) -> Result<DeploymentStatus, ProtocolError> {
        let origin = row
            .current_generation
            .map(|number| self.store.generation_origin(&row.deployment_id, number))
            .transpose()?
            .flatten();
        let target = match &origin {
            Some(origin) => self.origin_target(&row, origin, caller),
            None => self.resolve_target_readonly(None, None, Some(&row.deployment_id), caller),
        };
        let specification = match (&origin, &target) {
            (None, Ok(target)) => target.specification.clone(),
            _ => stored_deployment_specification(&row)?,
        };
        let resolved = ResolvedDeployment { row, specification };
        let mut status = self.managed_status(&resolved)?;
        match target {
            Ok(target) => self.refresh_readiness_with_cancel(&target, &mut status, cancelled)?,
            Err(error) if origin.is_some() || error.code == ErrorCode::RepositoryConfigInvalid => {
                Self::mark_source_unavailable(&mut status, error)
            }
            Err(error) => return Err(error),
        }
        let latest = self
            .store
            .get(&status.deployment_id)?
            .ok_or_else(|| not_found(&status.deployment_id))?;
        if latest != resolved.row {
            return self.runtime_projection(latest, SourceCheckLimit::DeploymentChanged);
        }
        Ok(status)
    }
}

#[derive(Clone, Copy)]
pub(super) enum StatusRead<'a> {
    Bounded,
    Runtime,
    Full(&'a AtomicBool),
}
