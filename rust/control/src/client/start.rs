//! Native CLI and MCP continuation for starts the daemon explicitly refused.
//! The client owns the unstarted request until the caller disconnects. The
//! daemon has no queue, and each attempt reauthorizes and resolves the source.
//! A lost response to a mutation is never grounds to submit that mutation again.
use super::{
    ClientContext, ErrorCode, Instant, Path, ProtocolError, ResponseEnvelope, Value, call_once,
};
use devcoordinator2_api::recovery::{Action, Guidance, RecoveryOption};
use devcoordinator2_api::results::TestStatus;
use rustix::fs::{Mode, OFlags};
use serde_json::json;
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::{sleep_until, timeout_at};

const INITIAL_BACKOFF: Duration = Duration::from_millis(50);
const MAX_BACKOFF: Duration = Duration::from_secs(1);

pub(super) fn not_connected(error: ProtocolError, operation: &str) -> ProtocolError {
    let mut guidance = Guidance::transient(
        "The daemon was unavailable before the request was sent.",
        "test_start_not_connected",
    );
    guidance.retryable = true;
    guidance.waitable = false;
    guidance.options.push(RecoveryOption {
        id: "retry-unsubmitted-request".into(),
        action: Action::Retry,
        operation: Some(operation.into()),
        effect: "Submit the same request when the service is available.".into(),
        target: None,
        cost: None,
        risk: None,
        prerequisites: vec!["retain the original selection and any replacement ID".into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

pub(super) fn uncertain_outcome(error: ProtocolError) -> ProtocolError {
    if error.recovery.is_some()
        || !matches!(
            error.code,
            ErrorCode::DaemonUnavailable
                | ErrorCode::ProtocolInvalid
                | ErrorCode::ProtocolUnsupported
        )
    {
        return error;
    }
    let mut guidance = Guidance::transient(
        "The client could not verify the response. The run may already have started.",
        "test_start_outcome_unknown",
    );
    guidance.class = devcoordinator2_api::recovery::Class::External;
    guidance.waitable = false;
    guidance.options.push(RecoveryOption {
        id: "inspect-current-run".into(),
        action: Action::Inspect,
        operation: Some("test.status".into()),
        effect: "Inspect the current run and its selection before submitting any further request."
            .into(),
        target: None,
        cost: None,
        risk: Some("another submission could duplicate a run".into()),
        prerequisites: vec!["use the original worktree path".into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

// Intake pressure and startup recovery can refuse before the daemon knows
// the worktree ID. Keep the existing directory alive under the caller's own
// permissions during that wait. O_DIRECTORY rejects FIFOs and devices.
// The daemon still performs registration, identity checks and authorization.
fn requested_directory(params: &Value) -> Option<File> {
    let path = Path::new(params["path"].as_str()?);
    let directory = if path.is_dir() { path } else { path.parent()? };
    #[cfg(target_os = "linux")]
    let access = OFlags::PATH;
    #[cfg(not(target_os = "linux"))]
    let access = OFlags::RDONLY;
    rustix::fs::open(
        directory,
        access | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()
    .map(File::from)
}

fn same_directory(original: &File, params: &Value) -> bool {
    let identity = |file: &File| file.metadata().map(|m| (m.dev(), m.ino())).ok();
    identity(original)
        .is_some_and(|prior| requested_directory(params).as_ref().and_then(identity) == Some(prior))
}

struct Budget {
    deadline_at: String,
    deadline: Instant,
    operation: String,
    owner: Option<String>,
    backoff: Duration,
}

impl Budget {
    fn new(operation: String, params: &mut Value) -> Result<Self, ProtocolError> {
        let deadline_at = if let Some(deadline) = params["deadline_at"].as_str() {
            deadline.to_owned()
        } else {
            let deadline = (OffsetDateTime::now_utc() + time::Duration::hours(1))
                .format(&Rfc3339)
                .map_err(|_| {
                    ProtocolError::new(ErrorCode::InternalError, "cannot format test deadline")
                })?;
            params["deadline_at"] = json!(deadline);
            deadline
        };
        Ok(Self {
            deadline: crate::request_deadline::parse_deadline(&deadline_at)?,
            deadline_at,
            operation,
            owner: None,
            backoff: INITIAL_BACKOFF,
        })
    }

    fn elapsed(&self) -> ProtocolError {
        let reason = "The admission deadline elapsed. The requested test was not started.";
        let mut guidance = Guidance::transient(reason, "not_admitted");
        guidance.retryable = true;
        guidance.waitable = false;
        guidance.run_id = self.owner.clone();
        guidance.options.push(RecoveryOption {
            id: "resume-test-request".into(),
            action: Action::Retry,
            operation: Some(self.operation.clone()),
            effect: "Submit the original selection with a new admission deadline.".into(),
            target: None,
            cost: None,
            risk: None,
            prerequisites: vec![
                "retain the original selection and supply a new deadline_at".into(),
            ],
            independent_work_safe: true,
            user_action_required: false,
        });
        ProtocolError::new(ErrorCode::WaitDeadlineReached, reason).with_recovery(guidance)
    }

    fn check(&self) -> Result<(), ProtocolError> {
        if Instant::now() >= self.deadline {
            return Err(self.elapsed());
        }
        Ok(())
    }

    // Only failures before admission and interruptions of a passive observer
    // use backoff. Work completion always comes from a supported wait.
    async fn pause(&mut self) -> Result<(), ProtocolError> {
        sleep_until((Instant::now() + self.backoff).min(self.deadline)).await;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        self.check()
    }

    async fn observe(
        &mut self,
        socket: &Path,
        client: &ClientContext,
        path: &Value,
    ) -> Result<(), ProtocolError> {
        let (operation, params) = if let Some(id) = &self.owner {
            (
                "test.wait",
                json!({"path":path,"run_id":id,"deadline_at":self.deadline_at}),
            )
        } else {
            (
                "test.admission.wait",
                json!({"deadline_at":self.deadline_at}),
            )
        };
        loop {
            self.check()?;
            let reply = timeout_at(
                self.deadline,
                call_once(socket, operation.into(), params.clone(), client.clone()),
            )
            .await
            .map_err(|_| self.elapsed())?;
            match reply {
                Ok(ResponseEnvelope::Success { data, .. }) => {
                    let finished = if let Some(id) = &self.owner {
                        data["completed"] == true
                            && data["timed_out"] == false
                            && data["status"]["run_id"] == *id
                            && serde_json::from_value::<TestStatus>(
                                data["status"]["status"].clone(),
                            )
                            .is_ok_and(|status| status != TestStatus::Running)
                    } else {
                        data["state"] == "open"
                            && data["start_request_slots_available"]
                                .as_u64()
                                .is_some_and(|slots| slots > 0)
                    };
                    if !finished {
                        return Err(ProtocolError::new(
                            ErrorCode::ProtocolInvalid,
                            "test wait returned an inconsistent result",
                        ));
                    }
                    return Ok(());
                }
                Ok(ResponseEnvelope::Failure { error, .. }) => match error.code {
                    // The client has received a definite refusal of the
                    // original start. A different owner is reason to recheck
                    // that original selection, never to adopt the new owner.
                    ErrorCode::TestNotFound if self.owner.is_some() => return Ok(()),
                    ErrorCode::WaitDeadlineReached => return Err(self.elapsed()),
                    ErrorCode::DaemonUnavailable => {}
                    ErrorCode::Busy if error.recovery.as_ref().is_some_and(|g| g.retryable) => {}
                    _ => {
                        return Err(ProtocolError {
                            code: error.code,
                            message: error.message,
                            detail: error.detail,
                            recovery: error.recovery,
                        });
                    }
                },
                Err(error) if error.code == ErrorCode::DaemonUnavailable => {}
                Err(error) => return Err(error),
            }
            // Reconnect only the passive wait after a shutdown, retaining
            // both its exact owner and its original absolute deadline.
            self.pause().await?;
        }
    }
}

/// A refusal before worktree resolution has no slot owner. After resolution,
/// pin both the checkout and any resolved default without changing the
/// caller's requested targets, check names, cases, tier, or retry origin.
fn pin_selection(params: &mut Value, guidance: &Guidance, operation: &str) -> Option<()> {
    let option = |id: &str, op: &str| {
        guidance
            .options
            .iter()
            .find(|row| row.id == id && row.operation.as_deref() == Some(op))
    };
    if let Some(owner) = &guidance.run_id
        && option("wait-for-current-run", "test.wait")?.target.as_ref() != Some(owner)
    {
        return None;
    }
    let registering = guidance.state.as_deref() == Some("repository_registration_busy");
    let inspect_operation = if registering {
        "repository.status"
    } else {
        "test.status"
    };
    let Some(inspect) = option("inspect-worktree", inspect_operation) else {
        return guidance.run_id.is_none().then_some(());
    };
    let tree = inspect.target.as_ref()?;
    if params["expected_worktree_id"]
        .as_str()
        .is_some_and(|prior| prior != tree)
    {
        return None;
    }
    if !registering
        && operation == "test.start"
        && params["test"].is_null()
        && params["targets"].as_array().is_none_or(Vec::is_empty)
    {
        let selection = option("resume-unstarted-test", operation)?;
        if let Some(test) = &selection.target {
            params["test"] = json!(test);
        } else if guidance.run_id.is_some() {
            return None;
        }
    }
    params["expected_worktree_id"] = json!(tree);
    Some(())
}

pub(super) async fn submit(
    socket: &Path,
    operation: String,
    mut params: Value,
    client: ClientContext,
    input: Option<&super::Handoff>,
) -> Result<ResponseEnvelope, ProtocolError> {
    let mut budget = Budget::new(operation, &mut params)?;
    let directory = requested_directory(&params);
    let mut continuing = false;
    loop {
        budget.check()?;
        if continuing
            && params["expected_worktree_id"].is_null()
            && directory
                .as_ref()
                .is_some_and(|file| !same_directory(file, &params))
        {
            return Err(crate::test_lifecycle::changed_worktree());
        }
        // Never time out receipt of a finite mutation here. The daemon
        // checks deadline_at before admission. A transport error after writing
        // cannot prove that the mutation did not start.
        let response = match super::attempt(
            socket,
            budget.operation.clone(),
            params.clone(),
            client.clone(),
            input,
        )
        .await
        {
            Err(error)
                if continuing
                    && error.recovery.as_ref().is_some_and(|g| {
                        g.state.as_deref() == Some("test_start_not_connected")
                    }) =>
            {
                budget.pause().await?;
                continue;
            }
            other => other.map_err(uncertain_outcome)?,
        };
        let ResponseEnvelope::Failure { error, .. } = &response else {
            return Ok(response);
        };
        let Some(guidance) = error.recovery.as_ref() else {
            return Ok(response);
        };
        if pin_selection(&mut params, guidance, &budget.operation).is_none() {
            return Ok(response);
        }
        match (error.code, guidance.state.as_deref()) {
            (ErrorCode::WorktreeBusy, Some("worktree_busy" | "inputs_changed"))
                if guidance.waitable
                    && guidance.retryable
                    && guidance.run_id.is_some()
                    && params["replace_run_id"].is_null() =>
            {
                budget.owner = guidance.run_id.clone();
            }
            (ErrorCode::TestsDraining, Some("draining"))
            | (ErrorCode::Busy | ErrorCode::DaemonUnavailable, Some("not_admitted"))
                if guidance.waitable
                    && guidance.options.iter().any(|option| {
                        option.operation.as_deref() == Some("test.admission.wait")
                    }) =>
            {
                budget.owner = None;
            }
            (ErrorCode::Busy, Some("repository_registration_busy" | "test_inputs_changed"))
                if guidance.retryable =>
            {
                continuing = true;
                budget.owner = None;
                budget.pause().await?;
                continue;
            }
            _ => return Ok(response),
        }
        continuing = true;
        budget.observe(socket, &client, &params["path"]).await?;
    }
}
