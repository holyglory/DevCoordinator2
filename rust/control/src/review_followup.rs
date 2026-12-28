//! The latest revision of an applied change owns the pending measurement.
//! Other records can acknowledge it but can never replace its baseline.
use super::*;
use crate::database::{Connection, DatabaseError};

// Use the GIN index on the immutable document and the existing revision key.
// The storage retention checks use this same predicate for active baselines.
pub(crate) const OPEN_ACTIONS: &str = r#"
    SELECT r.* FROM review_records r
    WHERE r.record_json @> '{"version":2,"experiment":{"disposition":"applied"}}'
      AND NOT EXISTS (
          SELECT 1 FROM review_records later
          WHERE later.record_id=r.record_id AND later.revision>r.revision
      )"#;

pub(super) fn pending(
    connection: &Connection,
    repository: &str,
    workstream: Option<&str>,
) -> Result<Option<Revision>, DatabaseError> {
    let row = connection.query_row(
        &format!("SELECT record_id,revision,recorded_at_ms,record_json FROM ({OPEN_ACTIONS}) a
                 WHERE repository_id=$1 AND record_json->>'workstreamId' IS NOT DISTINCT FROM $2::text"),
        crate::database::params![repository, workstream],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, u64>(2)?, r.get::<_, String>(3)?)),
    ).optional()?;
    let Some((record_id, revision, recorded_at_ms, encoded)) = row else {
        return Ok(None);
    };
    let record = serde_json::from_str(&encoded).map_err(|_| invalid("Invalid pending review"))?;
    Ok(Some(Revision {
        reference: format!("{record_id}@{revision}"),
        record_id,
        revision,
        recorded_at_ms,
        completed: review_completed(&record),
        record,
    }))
}

/// Recheck after taking the repository lock. A prepare response might predate
/// another writer's application, measurement, or intervening revision.
pub(super) fn validate(connection: &Connection, revision: &Revision) -> Result<(), DatabaseError> {
    let record = &revision.record;
    let efficiency = record
        .efficiency
        .as_ref()
        .ok_or_else(|| invalid("Missing efficiency"))?;
    let measured = matches!(
        record.experiment.disposition,
        Disposition::Retained | Disposition::Reverted
    );
    let pending = pending(
        connection,
        &record.repository_id,
        record.workstream_id.as_deref(),
    )?;
    if efficiency.follow_up_of.as_ref() != pending.as_ref().map(|action| &action.reference) {
        return Err(invalid("Follow-up changed or missing. Check review.prepare pending_follow_up and cite its exact reference in efficiency.followUpOf").into());
    }
    let Some(applied) = pending else {
        if measured {
            return Err(invalid("Retain or revert only an applied revision").into());
        }
        return Ok(());
    };
    let mut expected = applied
        .record
        .efficiency
        .ok_or_else(|| invalid("Invalid pending review"))?;
    if applied.record_id != revision.record_id {
        if !matches!(
            record.experiment.disposition,
            Disposition::Unchanged | Disposition::Inconclusive
        ) || record.window_end_ms <= applied.record.window_end_ms
        {
            return Err(invalid("Measure the pending change first, or document why it cannot be measured in a later unchanged or inconclusive review").into());
        }
        if efficiency.owner != expected.owner
            || efficiency.next_measurement != expected.next_measurement
        {
            return Err(invalid(
                "A deferral must preserve the pending owner and next measurement trigger",
            )
            .into());
        }
        return Ok(());
    }

    if !measured
        || applied.record.assessment != record.assessment
        || efficiency
            .result
            .as_ref()
            .is_none_or(|result| result.started_at_ms < applied.recorded_at_ms)
    {
        return Err(invalid("An applied action needs a retained or reverted measurement from work started after application").into());
    }
    let original = &applied.record.experiment;
    // Comparison revisions inherit the original findings. Newly discovered
    // causes need their own assessment, even if they appeared during a trial.
    let causes = |experiment: &OptimizationExperiment| {
        experiment
            .observations
            .iter()
            .enumerate()
            .filter(|(_, o)| o.kind == ObservationKind::AvoidableWork)
            .map(|(i, o)| (i, o.interpretation.clone()))
            .collect::<Vec<_>>()
    };
    if causes(original) != causes(&record.experiment) {
        return Err(invalid("Preserve the original avoidable observations. Address new findings in a separate review").into());
    }
    expected.follow_up_of = Some(applied.reference);
    expected.result = efficiency.result.clone();
    if efficiency != &expected
        || original.baseline.evidence_refs != record.experiment.baseline.evidence_refs
        || original.chosen_action != record.experiment.chosen_action
        || original.success_criteria != record.experiment.success_criteria
        || original.rollback_condition != record.experiment.rollback_condition
    {
        return Err(invalid("Preserve the applied workflow, owner, measurement plan, baseline and decision criteria").into());
    }
    Ok(())
}
