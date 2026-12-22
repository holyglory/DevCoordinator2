use super::{api_proof, api_tier, is_terminal, validate_summary};
use devcoordinator2_api::results::{TestReportIssue, TestSummary};
use devcoordinator2_executor_protocol::{
    CheckReport, ExecutionPlan, ExecutionReport, LeafStatus, RunStatus,
};

/// A retained plan, summary and report must carry one consistent local
/// binding. Legacy ordinary runs omit every field.
pub(crate) fn input_matches(
    plan: &ExecutionPlan,
    summary: &TestSummary,
    report: &ExecutionReport,
) -> bool {
    super::valid_input_receipt(&summary.run_id, summary.supervised_input_id.as_deref())
        && plan.supervised_input == report.supervised_input
        && summary.supervised_input_id.as_ref()
            == plan
                .supervised_input
                .as_ref()
                .map(|input| &input.binding_id)
}

/// Bind the validated plan and report to the controller's terminal record.
/// Each reader still decides which pairs of run statuses it can authorize.
pub(crate) fn matches(
    plan: &ExecutionPlan,
    summary: &TestSummary,
    report: &ExecutionReport,
) -> bool {
    validate_summary(summary).is_ok()
        && is_terminal(&summary.status)
        && summary.run_id == plan.run_id
        && input_matches(plan, summary, report)
        && summary.test == plan.test
        && summary.requested_tier == api_tier(plan.requested_tier)
        && summary.proof == api_proof(plan.proof)
        && summary.selection == plan.selection
        && summary.case_selection == plan.case_selection
        && summary.origin_run_id == plan.origin_run_id
        && report.run_id == plan.run_id
        && report.test == plan.test
        && report.requested_tier == plan.requested_tier
        && report.proof == plan.proof
        && report.selection == plan.selection
        && report.origin_run_id == plan.origin_run_id
        && report.readiness_eligible == plan.readiness_eligible
        && report.source_digest == plan.source_digest
        && report.config_digest == plan.config_digest
        && (!report.source_changed || report.status == RunStatus::Failed)
        && summary
            .source_changed
            .is_none_or(|changed| changed == report.source_changed)
        && summary.report_issue.is_none_or(|issue| {
            issue == TestReportIssue::Incomplete && report.status == RunStatus::Running
        })
        && plan.active_checks().count() == report.checks.len()
        && plan
            .active_checks()
            .zip(&report.checks)
            .all(|(expected, actual)| {
                expected.name == actual.name
                    && expected.tier == actual.tier
                    && expected.role == actual.role
                    && (expected.fingerprint.is_empty()
                        || expected.fingerprint == actual.fingerprint)
            })
        && bounded_times(summary, report)
}

// Both writers use whole UTC seconds. Reject alternate offsets, fractions,
// impossible calendar dates and pre-epoch values rather than rounding.
fn utc(value: &str) -> Option<u64> {
    if value.len() != 20 {
        return None;
    }
    let format =
        time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
    let at = time::PrimitiveDateTime::parse(value, format).ok()?;
    u64::try_from(at.assume_utc().unix_timestamp()).ok()
}

fn bounded_times(summary: &TestSummary, report: &ExecutionReport) -> bool {
    let (Some(admitted), Some(closed), Some(start)) = (
        utc(&summary.started_at),
        summary.finished_at.as_deref().and_then(utc),
        utc(&report.started_at),
    ) else {
        return false;
    };
    // For an interrupted snapshot, controller closure bounds observed check
    // times but does not establish an executor finish.
    let end = match (report.status, report.finished_at.as_deref()) {
        (RunStatus::Running, None) => closed,
        (RunStatus::Passed | RunStatus::Failed, Some(value)) => {
            let Some(end) = utc(value) else { return false };
            end
        }
        _ => return false,
    };
    // The summary may contain only a prefix of the checks. The controller
    // closes outstanding projections at its own finish on interruption.
    let projected = summary.checks.as_deref().unwrap_or_default();
    admitted <= start
        && start <= end
        && end <= closed
        && summary
            .duration_seconds
            .is_none_or(|s| s.is_finite() && s >= 0.0)
        && projected.len() <= report.checks.len()
        && projected.iter().zip(&report.checks).all(|(stored, check)| {
            stored.name == check.name
                && stored.started_at == check.started_at
                && stored.finished_at.as_ref()
                    == check.finished_at.as_ref().or(summary.finished_at.as_ref())
        })
        && report
            .checks
            .iter()
            .all(|check| check_times(check, start, end, report.status == RunStatus::Running))
}

fn check_times(check: &CheckReport, start: u64, end: u64, interrupted: bool) -> bool {
    if let Some(progress) = &check.execution {
        let mut previous = start * 1000;
        for at in [
            Some(progress.queued_at_epoch_ms),
            progress.admitted_at_epoch_ms,
            progress.started_at_epoch_ms,
            progress.finished_at_epoch_ms,
        ]
        .into_iter()
        .flatten()
        {
            if at < previous || at / 1000 > end {
                return false;
            }
            previous = at;
        }
    }
    let lower = match check.started_at.as_deref() {
        Some(value) => {
            let Some(at) = utc(value) else { return false };
            if check.status == LeafStatus::Pending || !(start..=end).contains(&at) {
                return false;
            }
            at
        }
        None if matches!(
            check.status,
            LeafStatus::Pending
                | LeafStatus::Invalidated
                | LeafStatus::NotMeaningful
                | LeafStatus::Cancelled
                | LeafStatus::Reused
        ) && check.exit == Default::default()
            && check
                .execution
                .as_ref()
                .is_none_or(|progress| progress.started_at_epoch_ms.is_none()) =>
        {
            start
        }
        None => return false,
    };
    if !check.status.is_terminal() {
        return interrupted && check.finished_at.is_none();
    }
    check
        .finished_at
        .as_deref()
        .and_then(utc)
        .is_some_and(|at| (lower..=end).contains(&at))
}

/// Match the retry record the controller derives from this report. Neither
/// diagnostic projections nor other runs can establish artifact ownership.
pub(crate) fn receipt_matches(
    receipt: &super::RetryEvidence,
    summary: &TestSummary,
    report: &ExecutionReport,
) -> bool {
    receipt.run_id == report.run_id
        && receipt.supervised_input == report.supervised_input
        && receipt.test == report.test
        && receipt.source_digest == report.source_digest
        && receipt.source_changed == report.source_changed
        && receipt.config_digest == report.config_digest
        && receipt.status == super::retry_status(report.status, &summary.status)
        && receipt.proof == report.proof
        && receipt.requested_tier == report.requested_tier
        && receipt.selection == report.selection
        && receipt.targets == summary.targets
        && receipt.case_selection == summary.case_selection
        && receipt.fresh_from_run_id == summary.fresh_from_run_id
        && receipt.readiness_eligible == report.readiness_eligible
        && receipt.checks.len() == report.checks.len()
        && receipt
            .checks
            .iter()
            .zip(&report.checks)
            .all(|(stored, check)| {
                stored.name == check.name
                    && stored.status
                        == super::retry_check_status(check.status, report.status, &summary.status)
                    && stored.exit == check.exit
                    && stored.artifacts == check.artifacts
            })
}

/// Older runs can lack retry evidence. A contradictory receipt, including
/// a duplicate, is never equivalent to missing evidence.
pub(crate) fn receipts_consistent(
    receipts: &[super::RetryEvidence],
    summary: &TestSummary,
    report: &ExecutionReport,
) -> bool {
    let mut matching = receipts.iter().filter(|row| row.run_id == summary.run_id);
    matching
        .next()
        .is_none_or(|row| receipt_matches(row, summary, report))
        && matching.next().is_none()
}
