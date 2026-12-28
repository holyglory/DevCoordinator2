//! A start may observe existing work, explicitly replace that exact run, or
//! take an empty slot. All three paths validate the same requested coverage.
use super::*;
use devcoordinator2_api::params::StartMode;
use devcoordinator2_api::results::{RegisteredRepository, TestConfigDiagnostic};
use devcoordinator2_executor_protocol::ArtifactReceipt;

#[derive(Debug, Eq, PartialEq)]
pub(super) struct RunCoverage {
    pub(super) supervised_input: Option<devcoordinator2_executor_protocol::SupervisedInput>,
    pub(super) test: String,
    pub(super) targets: Vec<String>,
    pub(super) selection: Vec<String>,
    pub(super) timed_checks: Vec<String>,
    pub(super) case_selection: BTreeMap<String, Vec<String>>,
    pub(super) requested_tier: ValidationTier,
    pub(super) proof: ProofKind,
    pub(super) origin_run_id: Option<String>,
    pub(super) fresh_from_run_id: Option<String>,
    pub(super) source_digest: String,
    pub(super) config_digest: String,
}

impl RunCoverage {
    pub(super) fn readiness_eligible(&self) -> bool {
        self.proof == ProofKind::Complete && self.requested_tier == ValidationTier::Release
    }

    pub(super) fn summary(
        &self,
        run_id: &str,
        started_at: &str,
        uid: u32,
        client: &str,
    ) -> TestSummary {
        let mut summary = initial_summary(
            run_id,
            &self.test,
            started_at,
            uid,
            client,
            self.proof,
            self.selection.clone(),
            self.origin_run_id.clone(),
            self.requested_tier,
        );
        summary.targets = self.targets.clone();
        summary.supervised_input_id = self.supervised_input.as_ref().map(|i| i.binding_id.clone());
        summary.case_selection = self.case_selection.clone();
        summary.timed_checks = self.timed_checks.clone();
        summary.fresh_from_run_id = self.fresh_from_run_id.clone();
        summary
    }
}

impl RunHandle {
    pub(super) fn started(
        &self,
        attached: bool,
        superseded_run_id: Option<String>,
        config_diagnostics: Vec<TestConfigDiagnostic>,
    ) -> TestStarted {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let coverage = &self.coverage;
        TestStarted {
            supervised_input_id: coverage
                .supervised_input
                .as_ref()
                .map(|i| i.binding_id.clone()),
            run_id: self.run_id.clone(),
            repository_id: self.repository_id.clone(),
            worktree_id: self.worktree_id.clone(),
            status: if attached {
                state.final_status.clone().unwrap_or(TestStatus::Running)
            } else {
                TestStatus::Running
            },
            test: coverage.test.clone(),
            targets: coverage.targets.clone(),
            proof: api_proof(coverage.proof),
            selection: coverage.selection.clone(),
            timed_checks: coverage.timed_checks.clone(),
            case_selection: coverage.case_selection.clone(),
            origin_run_id: coverage.origin_run_id.clone(),
            fresh_from_run_id: coverage.fresh_from_run_id.clone(),
            requested_tier: api_tier(coverage.requested_tier),
            readiness_eligible: state.terminal_summary.as_ref().map_or_else(
                || coverage.readiness_eligible(),
                |summary| summary.readiness_eligible && summary.source_changed != Some(true),
            ),
            source_digest: coverage.source_digest.clone(),
            config_digest: coverage.config_digest.clone(),
            config_diagnostics,
            attached,
            superseded_run_id,
            unit: self.unit.clone(),
            summary_ref: "summary.json".into(),
        }
    }
}

/// Timing is a property of the resolved execution, never a request to expand
/// the graph. Use the same canonical names for matching, admission and status.
pub(super) fn timed_checks(
    params: &StartTest,
    specification: &TestSpec,
    selected: &[CheckPlan],
) -> Result<Vec<String>, ProtocolError> {
    use devcoordinator2_executor_protocol::{CheckPhase, CheckRole, CompletionMode};

    if params.timed_checks.is_empty() {
        return Ok(Vec::new());
    }
    if params.supervised_check.is_some() {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            "timed_checks is unavailable for supervised runs",
        ));
    }
    if params.timed_checks.len() > devcoordinator2_api::params::MAX_TIMED_CHECKS {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            "timed_checks exceeds the maximum number of checks in a run",
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    for requested in &params.timed_checks {
        let name = specification
            .check_aliases
            .get(requested)
            .unwrap_or(requested);
        if !selected.iter().any(|check| {
            &check.name == name
                && check.phase == CheckPhase::Check
                && check.role == CheckRole::Work
                && check.completion == CompletionMode::Process
                && check.command.is_some()
                && !check.cacheable
        }) {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "timed_checks must name selected, uncached direct process checks in the check phase",
            ));
        }
        if !names.insert(name.clone()) {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "timed_checks repeats a check name or alias",
            ));
        }
    }
    Ok(names.into_iter().collect())
}

pub(super) fn validate_replacement(params: &StartTest) -> Result<(), ProtocolError> {
    match (params.mode, params.replace_run_id.as_deref()) {
        (StartMode::Attach, None) => Ok(()),
        (StartMode::Replace, Some(id)) if crate::test_state::validate_run_id(id).is_ok() => Ok(()),
        _ => Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            "replacing a test requires both mode=replace and the active replace_run_id",
        )),
    }
}

pub(super) fn check_deadline(deadline: Option<tokio::time::Instant>) -> Result<(), ProtocolError> {
    if deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
        return Err(crate::request_deadline::wait_deadline_error(
            "The admission deadline elapsed before this request could start. No run was started.",
            Some("not_admitted".into()),
            None,
            None,
        ));
    }
    Ok(())
}

pub(super) fn changed_owner(owner: Option<&RunHandle>) -> ProtocolError {
    let reason = "The identified run is no longer active. No replacement was made.";
    inspect_run_error(
        owner,
        ErrorCode::WorktreeBusy,
        recovery::Class::Conflict,
        "replacement_changed",
        reason,
        "test.status",
        "Check current work before deciding whether to submit a separate request.",
    )
}

pub(crate) fn changed_worktree() -> ProtocolError {
    inspect_run_error(
        None,
        ErrorCode::ConfigurationConflict,
        recovery::Class::Conflict,
        "worktree_changed",
        "This path no longer identifies the requested worktree. No run was started.",
        "repository.status",
        "Verify the worktree path and identity before submitting another request.",
    )
}

/// A launcher was already spawned. Never invite an automatic resubmission.
pub(super) fn unconfirmed(handle: &RunHandle, state: &str, reason: &str) -> ProtocolError {
    inspect_run_error(
        Some(handle),
        ErrorCode::TestStartFailed,
        recovery::Class::Terminal,
        state,
        reason,
        "test.status",
        "Inspect this run's final status and evidence before deciding whether to start another test.",
    )
}

fn inspect_run_error(
    owner: Option<&RunHandle>,
    code: ErrorCode,
    class: recovery::Class,
    state: &str,
    reason: &str,
    operation: &str,
    effect: &str,
) -> ProtocolError {
    ProtocolError::new(code, reason).with_recovery(recovery::Guidance {
        class,
        retryable: false,
        waitable: false,
        safe_to_continue: true,
        state: Some(state.into()),
        reason: reason.into(),
        run_id: owner.map(|owner| owner.run_id.clone()),
        repository_id: owner.map(|owner| owner.repository_id.clone()),
        deployment_id: None,
        generation: None,
        options: vec![recovery::RecoveryOption {
            id: "inspect-current-run".into(),
            action: recovery::Action::Inspect,
            operation: Some(operation.into()),
            effect: effect.into(),
            target: owner.map(|owner| owner.run_id.clone()),
            cost: None,
            risk: None,
            prerequisites: vec![],
            independent_work_safe: true,
            user_action_required: false,
        }],
        field_errors: Vec::new(),
        example: None,
    })
}

fn held_by(owner: &RunHandle, coverage: &RunCoverage, operation: &str) -> ProtocolError {
    let changed = owner.coverage.source_digest != coverage.source_digest
        || owner.coverage.config_digest != coverage.config_digest;
    let reason = if changed {
        "The active run covers earlier source or configuration. It cannot certify the current inputs."
    } else {
        "The active run does not cover this request. The requested validation has not started."
    };
    let id = &owner.run_id;
    ProtocolError::new(ErrorCode::WorktreeBusy, reason).with_recovery(recovery::Guidance {
        class: recovery::Class::Conflict,
        retryable: true,
        waitable: true,
        safe_to_continue: true,
        state: Some(
            if changed {
                "inputs_changed"
            } else {
                "worktree_busy"
            }
            .into(),
        ),
        reason: reason.into(),
        run_id: Some(id.clone()),
        repository_id: Some(owner.repository_id.clone()),
        deployment_id: None,
        generation: None,
        options: vec![
            recovery::RecoveryOption {
                id: "wait-for-current-run".into(),
                action: recovery::Action::Wait,
                operation: Some("test.wait".into()),
                effect: "Wait for this run to finish, then resubmit the original request.".into(),
                target: Some(id.clone()),
                cost: Some("bounded by your deadline".into()),
                risk: None,
                prerequisites: vec!["use the same path, run_id and absolute deadline_at".into()],
                independent_work_safe: true,
                user_action_required: false,
            },
            recovery::RecoveryOption {
                id: "replace".into(),
                action: recovery::Action::Replace,
                operation: Some(operation.into()),
                effect: "Stop and replace only the identified active run.".into(),
                target: Some(id.clone()),
                cost: Some("discards its remaining execution".into()),
                risk: Some("loses unfinished validation progress".into()),
                prerequisites: vec![format!("set mode=replace and replace_run_id={id}")],
                independent_work_safe: false,
                user_action_required: false,
            },
        ],
        field_errors: vec![],
        example: None,
    })
}

/// A continuation may pin only identities resolved by this admission pass.
/// Early capacity refusals have no owner and must never invent a run ID.
pub(super) fn scoped(
    mut error: ProtocolError,
    registered: &RegisteredRepository,
    operation: &str,
    test: Option<&str>,
) -> ProtocolError {
    if let Some(guidance) = error.recovery.as_mut()
        && (guidance.retryable || guidance.waitable)
    {
        guidance.repository_id = Some(registered.repository_id.clone());
        guidance.options.extend([
            recovery::RecoveryOption {
                id: "resume-unstarted-test".into(),
                action: recovery::Action::Retry,
                operation: Some(operation.into()),
                effect:
                    "Recheck the original selection against the current source and configuration."
                        .into(),
                target: test.map(str::to_owned),
                cost: Some("a new run if still needed".into()),
                risk: None,
                prerequisites: vec!["wait for the named blocker to clear".into()],
                independent_work_safe: true,
                user_action_required: false,
            },
            recovery::RecoveryOption {
                id: "inspect-worktree".into(),
                action: recovery::Action::Inspect,
                operation: Some("test.status".into()),
                effect: "Inspect the current run independently of this request.".into(),
                target: Some(registered.worktree_id.clone()),
                cost: None,
                risk: None,
                prerequisites: vec![],
                independent_work_safe: true,
                user_action_required: false,
            },
        ]);
    }
    error
}

pub(super) fn launch_in_progress() -> ProtocolError {
    let reason =
        "The worktree is admitting another request. No new run has been accepted for this request.";
    let mut guidance = recovery::Guidance::transient(reason, "test_launch_pending");
    guidance.retryable = true;
    guidance.waitable = false;
    guidance.options.push(recovery::RecoveryOption {
        id: "retry-unstarted-request".into(),
        action: recovery::Action::Retry,
        operation: None,
        effect: "Retry the same request after launch or maintenance finishes.".into(),
        target: None,
        cost: None,
        risk: None,
        prerequisites: vec!["retain the original selection and any replacement ID".into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    ProtocolError::new(ErrorCode::Busy, reason).with_recovery(guidance)
}

pub(super) fn changed_inputs() -> ProtocolError {
    let reason = "Test inputs changed during admission. No execution started.";
    let mut guidance = recovery::Guidance::transient(reason, "test_inputs_changed");
    guidance.waitable = false;
    guidance.retryable = true;
    guidance.options.push(recovery::RecoveryOption {
        id: "retry-original-request".into(),
        action: recovery::Action::Retry,
        operation: None,
        effect: "Resolve the same request against the current configuration.".into(),
        target: None,
        cost: None,
        risk: None,
        prerequisites: vec!["use the original selection".into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    ProtocolError::new(ErrorCode::Busy, reason).with_recovery(guidance)
}

/// Invalid receipts cannot prove which selection to run. A valid but stale
/// receipt is handled separately by reusable_prerequisites.
pub(super) fn validate_origin(
    origin: RetryEvidence,
    test: Option<&str>,
) -> Result<RetryEvidence, ProtocolError> {
    if test.is_some_and(|name| name != origin.test) {
        return Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            "retry evidence belongs to another test",
        ));
    }
    if origin.proof != ProofKind::Complete
        || !origin.selection.is_empty()
        || !origin.case_selection.is_empty()
        || origin.fresh_from_run_id.is_some()
    {
        return Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            "a retry requires an original complete run",
        ));
    }
    let mut names = HashSet::new();
    if [&origin.source_digest, &origin.config_digest]
        .iter()
        .any(|digest| {
            digest.len() != 64
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
        || origin
            .checks
            .iter()
            .any(|row| row.name.is_empty() || !names.insert(&row.name))
    {
        return Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            "retry evidence has an invalid fingerprint or ambiguous check identity",
        ));
    }
    Ok(origin)
}

pub(super) fn invalid_retry_origin(error: ProtocolError, run_id: &str) -> ProtocolError {
    inspect_retry(
        error,
        run_id,
        "retry_origin_invalid",
        "The original run cannot establish a valid retry. No run was started.",
    )
}

pub(super) fn invalid_retry_selection(
    error: ProtocolError,
    origin: Option<&RetryEvidence>,
) -> ProtocolError {
    let Some(origin) = origin else {
        return error;
    };
    inspect_retry(
        error,
        &origin.run_id,
        "retry_selection_invalid",
        "The original selection is no longer valid for this configuration. No run was started.",
    )
}

fn inspect_retry(error: ProtocolError, id: &str, state: &str, reason: &str) -> ProtocolError {
    if error.recovery.is_some() || crate::test_state::validate_run_id(id).is_err() {
        return error;
    }
    let mut guidance = recovery::Guidance::transient(reason, state);
    guidance.class = recovery::Class::Invalid;
    guidance.waitable = false;
    guidance.run_id = Some(id.to_owned());
    guidance.options.push(recovery::RecoveryOption {
        id: "inspect-original-selection".into(),
        action: recovery::Action::Inspect,
        operation: Some("test.history".into()),
        target: guidance.run_id.clone(),
        effect: "Compare the failed selection with the current test declaration before choosing another check.".into(),
        cost: None,
        risk: None,
        prerequisites: vec!["use the same worktree path".into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

impl TestLifecycle {
    pub(super) fn check_worktree_units(&self, worktree_id: &str) -> Result<(), ProtocolError> {
        let previous = self.current_handle(worktree_id);
        // Never stop an unknown active unit by wildcard. Reconciliation owns
        // orphan recovery, while replacement owns only an identified handle.
        let pattern = crate::ids::unit_glob(&self.inner.config.unit_prefix, worktree_id);
        for unit in self
            .inner
            .systemd
            .list_matching_units(&pattern)
            .map_err(systemd_error)?
        {
            if previous.as_ref().is_some_and(|handle| handle.unit == unit) {
                continue;
            }
            let state = self
                .inner
                .systemd
                .process_state(&unit)
                .map_err(systemd_error)?;
            if state.main_pid != 0 || !matches!(state.active_state.as_str(), "inactive" | "failed")
            {
                self.inner.reconcile_wake.notify_one();
                return Err(ProtocolError::new(
                    ErrorCode::WorktreeBusy,
                    "an unverified test unit still owns this worktree; inspect test.status before starting",
                ));
            }
        }

        Ok(())
    }

    /// The worktree permit is still held here. No new caller can replace the
    /// accepted slot while verifying files prepared for the executor.
    pub(super) fn verify_launch_inputs(
        &self,
        worktree: &Path,
        coverage: &RunCoverage,
        execution: (u32, u32),
    ) -> Result<(), ProtocolError> {
        let source = self
            .inner
            .command
            .source_digest(&self.inner.executor, worktree, execution.0, execution.1)
            .map_err(command_start_error)?;
        if source != coverage.source_digest
            || crate::repository_config::test_config_digest(worktree).map_err(config_error)?
                != coverage.config_digest
        {
            return Err(changed_inputs());
        }
        if let Some(input) = &self.supervised {
            input
                .verify(execution.0)
                .map_err(|_| crate::supervised::refuse())?;
        }
        Ok(())
    }

    pub(super) fn current_handle(&self, worktree_id: &str) -> Option<Arc<RunHandle>> {
        self.inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(worktree_id)
            .cloned()
    }

    /// The worktree permit is held across selection, comparison, spawn and
    /// publication. A second caller cannot fill this slot after the check.
    pub(super) fn attach(
        &self,
        registered: &RegisteredRepository,
        coverage: &RunCoverage,
        execution: (u32, u32),
        operation: &str,
        diagnostics: &[TestConfigDiagnostic],
    ) -> Result<Option<TestStarted>, ProtocolError> {
        let Some(handle) = self.current_handle(&registered.worktree_id) else {
            return Ok(None);
        };
        let equivalent = handle.repository_id == registered.repository_id
            && handle.worktree == Path::new(&registered.worktree_path)
            && (handle.caller_uid, handle.caller_gid) == execution
            && handle.coverage == *coverage;
        let state = handle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.final_status.is_some() && (state.cleanup_complete || !equivalent) {
            return Ok(None);
        }
        if !equivalent || (state.stop.is_some() && state.final_status.is_none()) {
            return Err(scoped(
                held_by(&handle, coverage, operation),
                registered,
                operation,
                coverage
                    .targets
                    .is_empty()
                    .then_some(coverage.test.as_str()),
            ));
        }
        drop(state);
        Ok(Some(handle.started(true, None, diagnostics.to_vec())))
    }

    /// Recover a missing legacy receipt only from the exact terminal current
    /// summary and its matching report. Never manufacture evidence for a run
    /// that is still active, missing, or has a different identity.
    pub(super) fn retry_origin(
        &self,
        worktree: &Path,
        run_id: &str,
        execution: (u32, u32),
    ) -> Result<RetryEvidence, ProtocolError> {
        let store = &self.inner.store;
        if let Some(origin) = store
            .find_evidence(worktree, run_id)
            .map_err(state_start_error)?
        {
            if let Some(input) = &origin.supervised_input {
                let summary = store
                    .read_current_summary(worktree)
                    .map_err(state_start_error)?;
                self.verify_retry_input(worktree, run_id, summary.as_ref(), input)?;
            }
            return Ok(origin);
        }
        if let Some(summary) = store
            .read_current_summary(worktree)
            .map_err(state_start_error)?
            && summary.run_id == run_id
            && summary.status != TestStatus::Running
            && let Some(current) = store.open_current(worktree).map_err(state_start_error)?
            && let Some(report) = store.read_report(&current).map_err(|_| {
                ProtocolError::new(
                    ErrorCode::TestStartFailed,
                    "retained check report cannot establish retry evidence",
                )
            })?
            && report.run_id == run_id
            && report.supervised_input.as_ref().map(|i| &i.binding_id)
                == summary.supervised_input_id.as_ref()
            && report.test == summary.test
            && api_proof(report.proof) == summary.proof
            && report.selection == summary.selection
            && report.origin_run_id == summary.origin_run_id
            && api_tier(report.requested_tier) == summary.requested_tier
        {
            if let Some(input) = &report.supervised_input {
                self.verify_retry_input(worktree, run_id, Some(&summary), input)?;
            }
            store
                .record_evidence(
                    worktree,
                    &report,
                    &summary.status,
                    summary.work.as_ref(),
                    execution.0,
                    execution.1,
                )
                .map_err(state_start_error)?;
            if let Some(origin) = store
                .find_evidence(worktree, run_id)
                .map_err(state_start_error)?
            {
                return Ok(origin);
            }
        }
        Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            format!("no completed evidence for run {run_id}"),
        ))
    }

    /// A valid but stale origin permits a new selected execution. Do not mix
    /// receipts from an old prerequisite closure into that fresh execution.
    pub(super) fn reusable_prerequisites(
        &self,
        origin: &RetryEvidence,
        coverage: &RunCoverage,
        selected: &[CheckPlan],
        worktree: &Path,
        execution: (u32, u32),
    ) -> Result<Option<BTreeMap<String, Vec<ArtifactReceipt>>>, ProtocolError> {
        if origin.source_changed
            || origin.source_digest != coverage.source_digest
            || origin.config_digest != coverage.config_digest
        {
            return Ok(None);
        }
        let mut reused = BTreeMap::new();
        for check in selected {
            let Some(previous) = origin.checks.iter().find(|row| row.name == check.name) else {
                continue;
            };
            if coverage.selection.contains(&check.name)
                || coverage
                    .supervised_input
                    .as_ref()
                    .is_some_and(|input| input.check == check.name)
                || check.completion != devcoordinator2_executor_protocol::CompletionMode::Process
                || check.command.is_none()
                || previous.artifacts.is_empty()
                || !matches!(previous.status, LeafStatus::Passed | LeafStatus::Reused)
            {
                continue;
            }
            if !previous
                .artifacts
                .iter()
                .map(|row| &row.path)
                .eq(check.produces.iter())
            {
                return Ok(None);
            }
            match self.inner.command.receipts_match(
                &self.inner.executor,
                worktree,
                &previous.artifacts,
                execution.0,
                execution.1,
            ) {
                Ok(true) => {}
                // The helper reports a changed output as false and a missing
                // or unreadable one as a command failure. Neither proves
                // reuse. A fresh diagnostic explicitly rebuilds all of them.
                Ok(false) | Err(crate::test_command::TestCommandError::Command(_)) => {
                    return Ok(None);
                }
                Err(error) => return Err(command_start_error(error)),
            }
            reused.insert(check.name.clone(), previous.artifacts.clone());
        }
        Ok(Some(reused))
    }
}
