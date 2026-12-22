//! Project files stay on the owner side. This module reads only the known
//! registered source worktree and its bounded, current governed records.
use super::*;
use crate::{local_project as local, test_state::TestRunStore};
use devcoordinator2_api::{
    completion::Manifest,
    params::ValidationTier,
    results::{ArtifactCatalog, ArtifactChunk, ProofKind, TestStatus},
};
use devcoordinator2_executor_protocol::{LeafStatus, RunStatus};
use std::path::Path;

pub(super) struct Evidence<'a> {
    pub params: &'a Deliver,
    pub caller: &'a Caller,
    pub catalog: &'a ArtifactCatalog,
    pub completion: &'a Manifest,
    pub completion_sha256: &'a str,
    pub verification: &'a Verification,
    pub file: &'a ArtifactChunk,
    pub started_ms: u64,
}

fn stale() -> ProtocolError {
    invalid(
        "The private project needs matching current source, generation, owner and a complete passing release run",
    )
}

fn seconds(value: &str) -> Option<u64> {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};
    OffsetDateTime::parse(value, &Rfc3339)
        .ok()?
        .unix_timestamp()
        .try_into()
        .ok()
}

pub(super) fn registered(
    connection: &crate::database::Connection,
    params: &Deliver,
    uid: u32,
) -> Result<(), crate::database::DatabaseError> {
    let owned = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM releases l JOIN repositories r USING(repository_id)
         JOIN worktrees w USING(repository_id) WHERE l.release_id=$1 AND w.worktree_path=$2
         AND r.archived_at IS NULL AND r.merged_into_repository_id IS NULL AND r.registered_by_uid=$3)",
        crate::database::params![params.release_id,params.path,uid],
        |row| row.get::<_, bool>(0),
    )?;
    if !owned {
        return Err(stale().into());
    }
    Ok(())
}

impl DeliveryService {
    pub(super) fn authorize_project(
        &self,
        params: &Deliver,
        caller: &Caller,
    ) -> Result<(), ProtocolError> {
        if caller.is_console() || caller.uid == 0 || caller.pid <= 1 {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "Private project verification requires the local non-root owner",
            ));
        }
        local::validate(params)?;
        if self.project_witness.is_none() {
            return Err(invalid(
                "Use local-project deliver on the owner's machine to confirm the saved generation",
            ));
        }
        self.database
            .read(|c| registered(c, params, caller.uid))
            .map_err(database_error)
    }

    pub(super) fn validate_project(&self, evidence: Evidence<'_>) -> Result<(), ProtocolError> {
        let Evidence {
            params,
            caller,
            catalog,
            completion,
            completion_sha256,
            verification,
            file,
            started_ms,
        } = evidence;
        let artifact = catalog.artifact.as_ref().ok_or_else(stale)?;
        if catalog.proof != ProofKind::Complete
            || !catalog.readiness_eligible
            || catalog.requested_tier != ValidationTier::Release
            || catalog.next_offset.is_some()
            || catalog.artifacts.len() != 1
            || catalog
                .entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>()
                != [local::COMPLETION, local::VERIFICATION, local::PROJECT]
            || artifact.files != 3
            || artifact.name != params.artifact
            || file.total_bytes > 8192
            || file.next_offset.is_some()
            || file.file != local::PROJECT
        {
            return Err(stale());
        }
        let root = Path::new(&params.path);
        let store = TestRunStore;
        let (directory, summary) = store
            .open_proof_run(root, &params.run_id, false)
            .ok()
            .flatten()
            .ok_or_else(stale)?;
        let plan = store
            .read_current_plan(&directory)
            .ok()
            .flatten()
            .ok_or_else(stale)?;
        let report = store
            .read_report(&directory)
            .ok()
            .flatten()
            .ok_or_else(stale)?;
        let check =
            local::direct_check(&plan, root, &params.run_id, &params.check, &params.target)?;
        let executed = report
            .checks
            .iter()
            .find(|c| c.name == params.check)
            .ok_or_else(stale)?;
        let [retained] = executed.retained_artifacts.as_slice() else {
            return Err(stale());
        };
        let finished_ms = catalog.run_finished_at_epoch_ms.ok_or_else(stale)?;
        // Executor check timestamps are second precision. The independent
        // run envelope and the product receipts use real milliseconds.
        let check_start = executed
            .started_at
            .as_deref()
            .and_then(seconds)
            .ok_or_else(stale)?;
        let check_end = executed
            .finished_at
            .as_deref()
            .and_then(seconds)
            .ok_or_else(stale)?;
        if store.owner(&directory).map_err(|_| stale())?.0 != caller.uid
            || summary.caller_uid != caller.uid
            || summary.execution_uid.unwrap_or(caller.uid) != caller.uid
            || summary.run_id != params.run_id
            || summary.test != catalog.test
            || !summary.readiness_eligible
            || summary.status != TestStatus::Passed
            || summary.source_changed != Some(false)
            || summary.termination_reason.is_some()
            || summary.finished_at.is_none()
            || summary.exit_code != Some(0)
            || summary.report_issue.is_some()
            || plan.test != catalog.test
            || plan.source_digest != catalog.source_sha256
            || plan.config_digest != catalog.config_sha256
            || !local::covers(completion, &params.run_id, &params.check, &plan)
            || report.run_id != plan.run_id
            || !crate::test_state::terminal_report::input_matches(&plan, &summary, &report)
            || report.test != plan.test
            || report.proof != plan.proof
            || report.requested_tier != plan.requested_tier
            || !report.readiness_eligible
            || report.status != RunStatus::Passed
            || report.source_changed
            || report.source_digest != plan.source_digest
            || report.config_digest != plan.config_digest
            || report.checks.len() != plan.checks.len()
            || !plan.checks.iter().all(|input| {
                report.checks.iter().any(|result| {
                    result.name == input.name
                        && result.status == LeafStatus::Passed
                        && result.fingerprint == input.fingerprint
                        && result.tier == input.tier
                        && result.role == input.role
                })
            })
            || check.retained_artifacts[0].name != params.artifact
            || executed.exit.code != Some(0)
            || executed.exit.signal.is_some()
            || retained.name != artifact.name
            || retained.sha256 != artifact.sha256
            || retained.files != artifact.files
            || retained.size != artifact.size
            || check_start < started_ms / 1000
            || check_end > finished_ms / 1000
            || check_end < verification.checked_at_ms / 1000
        {
            return Err(stale());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&file.base64)
            .map_err(|_| stale())?;
        let proof: local::Observation = serde_json::from_slice(&bytes).map_err(|_| stale())?;
        proof.verify(
            params,
            &plan.config_digest,
            completion_sha256,
            started_ms.max(check_start.saturating_mul(1000))..=verification.checked_at_ms,
            self.project_witness.as_ref().ok_or_else(stale)?,
        )
    }
}
