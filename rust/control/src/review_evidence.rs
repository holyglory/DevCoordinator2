use super::*;
use devcoordinator2_api::results::TestStatus;
use devcoordinator2_api::results::UsageCoverage;

#[derive(Clone, Debug)]
pub(super) struct InputIdentity {
    workload: String,
    source: String,
    configuration: String,
    work: Option<devcoordinator2_api::work_context::WorkContext>,
    release_id: Option<String>,
}

impl ReviewService {
    pub(super) fn validate_review_evidence(
        &self,
        record: &ReviewRecord,
        prepared: &Prepared,
        now_ms: u64,
        deadline: Instant,
    ) -> Result<Option<devcoordinator2_api::performance::EfficiencyComparison>, ProtocolError> {
        let experiment = &record.experiment;
        let concluded = matches!(
            experiment.disposition,
            Disposition::Retained | Disposition::Reverted
        );
        let expected = usage_ref(
            &record.repository_id,
            record.window_start_ms,
            record.window_end_ms,
        );
        let mut baseline_inputs = Vec::new();
        let assessment = record.efficiency.as_ref();
        let baseline = assessment.and_then(|a| a.baseline.as_ref());
        let result = assessment.and_then(|a| a.result.as_ref());
        if let Some(sample) = baseline {
            if sample.verified_at_ms < record.window_start_ms
                || sample.verified_at_ms > record.window_end_ms
            {
                return Err(invalid(
                    "The baseline outcome must be verified within the review window",
                ));
            }
            baseline_inputs.push(self.timed_input(record, sample)?);
            if let Some(row) = outcome_effort(record, sample, &prepared.usage)
                && let Some(assessment) = assessment
                && !row.activities.is_empty()
                && !row.activities.contains_key(&assessment.activity)
            {
                return Err(invalid(
                    "Select an agent activity observed for the baseline outcome",
                ));
            }
        }
        if experiment.disposition == Disposition::Applied && !measured(&prepared.usage.coverage) {
            return Err(invalid(
                "An applied action needs measured baseline usage. Retry pending reads or report the gap as inconclusive",
            ));
        }
        for reference in &experiment.baseline.evidence_refs {
            if reference.kind == EvidenceKind::Usage {
                if reference != &expected {
                    return Err(invalid("Baseline usage must match the exact review window"));
                }
            } else if !baseline.is_some_and(|sample| sample.quality == *reference)
                && let Some(identity) = self.validate_reference(
                    &record.repository_id,
                    reference.clone(),
                    EvidenceUse::Baseline {
                        end_ms: record.window_end_ms,
                    },
                )?
                && baseline.is_none()
            {
                baseline_inputs.push(identity);
            }
        }
        let mut context = experiment
            .evidence_refs
            .iter()
            .chain(
                experiment
                    .observations
                    .iter()
                    .flat_map(|observation| &observation.evidence_refs),
            )
            .cloned()
            .collect::<Vec<_>>();
        if let Some(outcome) = &record.outcome_id {
            context.push(EvidenceRef {
                kind: EvidenceKind::Outcome,
                reference: outcome.clone(),
            });
        }
        for reference in context {
            if reference.kind == EvidenceKind::Usage {
                if reference != expected && !experiment.result_evidence_refs.contains(&reference) {
                    return Err(invalid(
                        "Usage citations must name the baseline or a declared result window",
                    ));
                }
            } else {
                self.validate_reference(&record.repository_id, reference, EvidenceUse::Context)?;
            }
        }
        let repository = self.repository(&record.repository_id)?;
        let mut measured_result = false;
        let mut seen_usage = std::collections::HashSet::new();
        let mut result_inputs = Vec::new();
        let mut comparison = None;
        if let Some(sample) = result {
            result_inputs.push(self.timed_input(record, sample)?);
        }
        for reference in &experiment.result_evidence_refs {
            if reference.kind == EvidenceKind::Usage {
                let (start, end) = result_window(&reference.reference, record, now_ms)?;
                if !seen_usage.insert(reference.reference.clone()) {
                    continue;
                }
                if let Some(sample) = result
                    && (seen_usage.len() != 1
                        || start > sample.started_at_ms
                        || end < sample.verified_at_ms)
                {
                    return Err(invalid(
                        "Provide one canonical result window covering the complete follow-up outcome",
                    ));
                }
                let usage = self.usage.review_window(
                    &repository,
                    record.workstream_id.as_deref(),
                    start,
                    end,
                    deadline,
                )?;
                measured_result |= measured(&usage.coverage);
                if let (Some(baseline), Some(result)) = (baseline, result) {
                    comparison = Some(super::performance::efficiency_comparison(
                        baseline,
                        result,
                        outcome_effort(record, baseline, &prepared.usage),
                        outcome_effort(record, result, &usage),
                        baseline.started_at_ms >= record.window_start_ms
                            && priced_scope(&prepared.usage)
                            && priced_scope(&usage),
                    ));
                }
                if usage.coverage.has_gaps {
                    require_gap(record, "result_usage_partial_or_unavailable")?;
                }
                if usage.totals.total_tokens.is_none() {
                    require_gap(record, "result_total_tokens_unavailable")?;
                }
                if usage
                    .coverage
                    .unavailable_reasons
                    .contains_key("query_budget_exhausted")
                {
                    require_gap(record, "result_usage_query_budget_exhausted")?;
                }
                if usage.time.summed_agent_active.unknown_intervals > 0 {
                    require_gap(record, "result_active_time_partial")?;
                }
            } else if !result.is_some_and(|sample| sample.quality == *reference) {
                let purpose = if concluded {
                    EvidenceUse::Result {
                        start_ms: record.window_end_ms,
                        end_ms: now_ms,
                    }
                } else {
                    EvidenceUse::Context
                };
                if let Some(identity) =
                    self.validate_reference(&record.repository_id, reference.clone(), purpose)?
                    && result.is_none()
                {
                    result_inputs.push(identity);
                }
            }
        }
        if concluded {
            if !measured(&prepared.usage.coverage) || !measured_result {
                return Err(invalid(
                    "Retained/reverted needs actual before and after canonical measurements; otherwise use inconclusive",
                ));
            }
            if baseline_inputs.is_empty() || result_inputs.is_empty() {
                require_gap(record, "comparison_input_identity_unavailable")?;
            } else {
                let pairs = baseline_inputs
                    .iter()
                    .flat_map(|before| result_inputs.iter().map(move |after| (before, after)))
                    .filter(|(before, after)| before.workload == after.workload)
                    .collect::<Vec<_>>();
                if pairs.is_empty() {
                    return Err(invalid(
                        "Result evidence covers a different workload or target; use inconclusive",
                    ));
                }
                if !pairs.iter().any(|(before, after)| {
                    before.source == after.source && before.configuration == after.configuration
                }) && experiment
                    .comparison
                    .as_ref()
                    .and_then(|comparison| comparison.input_change_reason.as_ref())
                    .is_none()
                {
                    return Err(invalid(
                        "Explain the observed source/configuration change in comparison.inputChangeReason or use inconclusive",
                    ));
                }
            }
        }
        if experiment.disposition == Disposition::Retained
            && record.version == 2
            && !comparison
                .as_ref()
                .is_some_and(super::performance::improved)
        {
            return Err(invalid(
                "Retention needs faster verified work or, at equal wall time, a lower complete official API cost for the two outcomes",
            ));
        }
        Ok(comparison)
    }

    pub(super) fn timed_input(
        &self,
        record: &ReviewRecord,
        sample: &OutcomeTiming,
    ) -> Result<InputIdentity, ProtocolError> {
        let repository = record.repository_id.clone();
        let task = sample.outcome_id.clone();
        // Never derive design time by summing operations or substituting a
        // reporting window. First entry into work includes retries and waits.
        let (start, done, kind, verified, release) = self.database.read(|connection| {
            let (start, done, kind, verified, mut release) = connection.query_row(
                "SELECT COALESCE((SELECT at FROM plan_events WHERE repository_id=t.repository_id AND subject_kind='task' AND subject_id=t.task_id AND event='status' AND to_value='in_progress' ORDER BY event_id LIMIT 1), t.created_at),
                 (SELECT at FROM plan_events WHERE repository_id=t.repository_id AND subject_kind='task' AND subject_id=t.task_id AND event='status' AND to_value='done' ORDER BY event_id DESC LIMIT 1),
                 kind, status='done' AND length(btrim(coalesce(verification,'')))>0,release_id
                 FROM tasks t WHERE repository_id=$1 AND task_id=$2",
                crate::database::params![repository,task],
                |row| Ok((row.get::<_,String>(0)?, row.get::<_,Option<String>>(1)?, row.get::<_,String>(2)?, row.get::<_,bool>(3)?, row.get::<_,Option<String>>(4)?))
            ).optional()?.ok_or_else(|| invalid("Timed outcome is missing or belongs to another repository"))?;
            if sample.quality.kind == EvidenceKind::Release {
                // Undo moves newer than the receipt. An attachment made *after*
                // delivery cannot validate that delivery, even if current.
                let mut history = connection.prepare("SELECT at,from_value,to_value FROM plan_events WHERE repository_id=$1 AND subject_kind='task' AND subject_id=$2 AND event='release_move' ORDER BY event_id DESC")?;
                let mut rows = history.query(crate::database::params![repository,task])?;
                while let Some(row) = rows.next()? {
                    let at = unix_ms(&row.get::<_,String>(0)?).ok_or_else(||invalid("Invalid release move time"))?;
                    if at <= sample.verified_at_ms { break; }
                    if row.get::<_,Option<String>>(2)? != release {
                        return Err(invalid("Release history is inconsistent").into());
                    }
                    release = row.get(1)?;
                }
            }
            Ok((start,done,kind,verified,release))
        }).map_err(database_error)?;
        if unix_ms(&start) != Some(sample.started_at_ms) {
            return Err(invalid(
                "Use the task's first in-progress timestamp, or its creation time when it began in progress",
            ));
        }
        if sample.quality.kind == EvidenceKind::Outcome {
            if !verified
                || sample.quality.reference != sample.outcome_id
                || done.as_deref().and_then(unix_ms) != Some(sample.verified_at_ms)
            {
                return Err(invalid(
                    "Outcome quality requires matching task verification and its recorded completion time",
                ));
            }
            return Ok(InputIdentity {
                workload: format!("outcome:{kind}"),
                source: String::new(),
                configuration: String::new(),
                work: None,
                release_id: None,
            });
        }
        let identity = self
            .validate_reference(
                &record.repository_id,
                sample.quality.clone(),
                EvidenceUse::Measured {
                    verified_at_ms: sample.verified_at_ms,
                },
            )?
            .ok_or_else(|| {
                invalid("Timed quality evidence needs retained workload and input identity")
            })?;
        if let Some(work) = &identity.work {
            if work.outcome_id.as_ref() != Some(&sample.outcome_id)
                || record
                    .workstream_id
                    .as_ref()
                    .is_some_and(|id| Some(id) != work.workstream_id.as_ref())
            {
                return Err(invalid(
                    "Verification belongs to a different task or workstream",
                ));
            }
        } else if identity.release_id.is_none() || identity.release_id != release {
            return Err(invalid(
                "Use a task-bound run, a qualified release linked to the task, or verified task completion",
            ));
        }
        Ok(identity)
    }

    pub(super) fn validate_reference(
        &self,
        repository_id: &str,
        reference: EvidenceRef,
        purpose: EvidenceUse,
    ) -> Result<Option<InputIdentity>, ProtocolError> {
        let repository_id = repository_id.to_owned();
        self.database.read(move |connection| {
            match reference.kind {
                EvidenceKind::Usage => Err(invalid("Unexpected usage reference").into()),
                EvidenceKind::Outcome | EvidenceKind::Decision => {
                    let query = if reference.kind == EvidenceKind::Outcome {
                        "SELECT EXISTS(SELECT 1 FROM tasks WHERE repository_id=$1 AND task_id=$2)"
                    } else {
                        "SELECT EXISTS(SELECT 1 FROM decisions WHERE repository_id=$1 AND (decision_id=$2 OR ref=$2))"
                    };
                    let exists: bool = connection.query_row(query, crate::database::params![repository_id, reference.reference], |row| row.get(0))?;
                    if !exists { return Err(invalid("Evidence is missing or belongs to another repository").into()); }
                    Ok(None)
                }
                EvidenceKind::Release => {
                    let encoded = connection.query_row("SELECT receipt_json FROM release_evidence WHERE repository_id=$1 AND receipt_id=$2", crate::database::params![repository_id,reference.reference], |row| row.get::<_, String>(0)).optional()?
                        .ok_or_else(|| invalid("Release evidence is missing or belongs to another repository"))?;
                    let receipt: devcoordinator2_api::delivery::Receipt = serde_json::from_str(&encoded).map_err(|_| invalid("Invalid delivery receipt"))?;
                    check_time(purpose, receipt.verified_at_ms)?;
                    if matches!(purpose, EvidenceUse::Result { .. } | EvidenceUse::Measured { .. })
                        && (!receipt.qualified || receipt.qualification != devcoordinator2_api::delivery::Qualification::Qualified || receipt.verified_at_ms != receipt.delivered_at_ms) {
                        return Err(invalid("Result delivery is not qualified").into());
                    }
                    let mut inputs = identity(format!("release:{:?}:{}", receipt.kind, receipt.target), receipt.source_sha256, receipt.config_sha256)?;
                    inputs.release_id = Some(receipt.release_id);
                    Ok(Some(inputs))
                }
                EvidenceKind::Run => {
                    let (worktree, run_id) = reference.reference.split_once('/').ok_or_else(|| invalid("Run reference must be worktree_id/run_id"))?;
                    let path = connection.query_row("SELECT worktree_path FROM worktrees WHERE repository_id=$1 AND worktree_id=$2", crate::database::params![repository_id,worktree], |row| row.get::<_, String>(0)).optional()?
                        .ok_or_else(|| invalid("Run worktree belongs to another repository"))?;
                    let run = TestRunStore
                        .find_history(std::path::Path::new(&path), run_id)
                        .map_err(|error| {
                            invalid("Run history unavailable").with_detail(error.to_string())
                        })?
                        .ok_or_else(|| invalid("Run evidence unavailable"))?;
                    check_time(purpose, run.finished_at.as_deref().and_then(unix_ms))?;
                    let require_pass = matches!(purpose, EvidenceUse::Result { .. } | EvidenceUse::Measured { .. });
                    if require_pass && run.status != TestStatus::Passed { return Err(invalid("Result run must pass").into()); }
                    let Some(metadata) = TestRunStore
                        .find_evidence(std::path::Path::new(&path), run_id)
                        .map_err(|error| {
                            invalid("Run input evidence unavailable").with_detail(error.to_string())
                        })?
                    else { return Ok(None); };
                    if metadata.test != run.test || (require_pass && metadata.status != devcoordinator2_executor_protocol::RunStatus::Passed) {
                        return Err(invalid("Run history and retained input evidence disagree").into());
                    }
                    let mut inputs = identity(format!("run:{}", run.test), metadata.source_digest, metadata.config_digest)?;
                    inputs.work = run.work.and_then(|work| work.context);
                    Ok(Some(inputs))
                }
            }
        }).map_err(database_error)
    }
}

fn check_time(purpose: EvidenceUse, observed: Option<u64>) -> Result<(), ProtocolError> {
    let valid = match purpose {
        EvidenceUse::Context => true,
        EvidenceUse::Measured { verified_at_ms } => observed == Some(verified_at_ms),
        EvidenceUse::Baseline { end_ms } => observed.is_some_and(|observed| observed <= end_ms),
        EvidenceUse::Result { start_ms, end_ms } => {
            observed.is_some_and(|observed| observed >= start_ms && observed <= end_ms)
        }
    };
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "Quality evidence timestamp is missing or outside the required baseline/result window",
        ))
    }
}

pub(super) fn result_window(
    reference: &str,
    record: &ReviewRecord,
    now_ms: u64,
) -> Result<(u64, u64), ProtocolError> {
    let prefix = format!("canonical-usage:{}:", record.repository_id);
    let (start, end) = reference.strip_prefix(&prefix).and_then(|window| window.split_once(':')).ok_or_else(|| invalid("Result usage must reference the same repository and explicit start/end milliseconds"))?;
    let start = start
        .parse::<u64>()
        .map_err(|_| invalid("Invalid result usage start"))?;
    let end = end
        .parse::<u64>()
        .map_err(|_| invalid("Invalid result usage end"))?;
    window(start, end)?;
    if start < record.window_end_ms
        || end > now_ms
        || usage_ref(&record.repository_id, start, end).reference != reference
    {
        return Err(invalid(
            "Result usage must be a canonical post-baseline window ending no later than now",
        ));
    }
    Ok((start, end))
}

fn measured(coverage: &UsageCoverage) -> bool {
    coverage.available_collectors > 0 && coverage.contributing_collectors > 0
}

// Missing active-time intervals alone do not invalidate exact cost. Missing
// collectors or unassigned effort can hide part of either task's price.
fn priced_scope(usage: &ReviewUsage) -> bool {
    let coverage = &usage.coverage;
    coverage.available_collectors == coverage.configured_collectors
        && coverage.loading.is_none()
        && usage.outcomes.unattributed.operations == 0
        && usage.outcomes.unattributed_reasons.is_empty()
        && usage.outcomes.totals.provider_total_tokens.exact.is_some()
}

fn outcome_effort<'a>(
    record: &ReviewRecord,
    sample: &OutcomeTiming,
    usage: &'a ReviewUsage,
) -> Option<&'a devcoordinator2_api::outcomes::OutcomeEffort> {
    let mut rows = usage.outcomes.rows.iter().filter(|row| {
        row.outcome_id == sample.outcome_id
            && (record.workstream_id.is_none() || row.workstream_id == record.workstream_id)
    });
    let first = rows.next()?;
    rows.next().is_none().then_some(&first.effort)
}

fn require_gap(record: &ReviewRecord, gap: &str) -> Result<(), ProtocolError> {
    if record
        .experiment
        .baseline
        .missing_measurements
        .iter()
        .any(|known| known == gap)
    {
        Ok(())
    } else {
        Err(invalid(&format!(
            "Acknowledge coverage gap {gap} in baseline.missingMeasurements"
        )))
    }
}

fn identity(
    workload: String,
    source: String,
    configuration: String,
) -> Result<InputIdentity, ProtocolError> {
    if [&source, &configuration]
        .iter()
        .any(|digest| digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(invalid("Run source/configuration identity is invalid"));
    }
    Ok(InputIdentity {
        workload,
        source,
        configuration,
        work: None,
        release_id: None,
    })
}
