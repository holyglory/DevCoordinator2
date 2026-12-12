//! Only a reviewed whole-checkout plan can consent to losing old empty run scaffolding.
//! Empty directory names need no historical producer assertion in an explicit loss review.
use super::{CheckoutBinding, Context, HostBackend, SourceScope};
use crate::storage::{blocked, evidence};
use crate::test_state::TestRunStore;
use devcoordinator2_api::ProtocolError;
use devcoordinator2_executor_core::log_query::{LogQueryError, review_empty_interrupted_logs};
use std::collections::BTreeSet;
use std::sync::Arc;

impl HostBackend {
    pub(super) fn include_reviewed_checkout_data(
        &self,
        scope: &mut SourceScope,
        binding: &CheckoutBinding,
        context: &Context,
        stage_custody: bool,
    ) -> Result<(), ProtocolError> {
        self.include_retired_database_descriptor(scope, binding, context)?;
        let Some(repository) = context
            .repositories
            .iter()
            .find(|r| r.id == binding.physical_repository_id)
        else {
            return Ok(());
        };
        // Git's ordinary inventory must have named precisely the root-owned native log tree.
        if scope.opaque_log_owner != Some(repository.execution_uid)
            || context.active_worktrees.contains(&binding.path)
            || !matches!(crate::test_logs::active_run_id(&binding.path), Ok(None))
        {
            return Ok(());
        }
        let uid = repository.execution_uid;
        let gid =
            crate::systemd::primary_gid(uid).map_err(|_| blocked("checkout_owner_unverified"))?;
        let tree = match review_empty_interrupted_logs(&binding.path, uid, gid) {
            Ok(valid) => valid,
            Err(LogQueryError::MaintenanceBusy) => return Err(blocked("checkout_active_use")),
            Err(_) => return Ok(()),
        };
        let store = TestRunStore;
        let history = store
            .read_history(&binding.path)
            .map_err(|_| blocked("checkout_run_history_unverified"))?;
        let cutoff = context.now_ms.saturating_sub(
            context
                .retention_age_seconds
                .max(28 * 24 * 3600)
                .saturating_mul(1000),
        );
        if history.iter().any(|row| !row.finished_before(cutoff)) {
            return Ok(());
        }
        let mut contexts = Vec::new();
        for proof in &tree.manifests {
            let Some(row) = crate::test_state::TestHistoryEntry::interrupted_log(
                &history,
                &proof.metadata,
                cutoff,
            ) else {
                return Ok(());
            };
            if store
                .container_run_pending(&binding.path, &row.run_id)
                .unwrap_or(true)
            {
                return Ok(());
            }
            contexts.push((
                row.run_id.as_str(),
                row.interrupted_log_custody(&proof.original),
            ));
        }
        let all_runs: BTreeSet<_> = history.iter().map(|r| r.run_id.as_str()).collect();
        let retries = store
            .read_evidence(&binding.path)
            .map_err(|_| blocked("checkout_run_history_unverified"))?;
        if retries
            .iter()
            .any(|row| !all_runs.contains(row.run_id.as_str()))
        {
            return Ok(());
        }
        if evidence::checkout_runs_are_protected(&self.database, &binding.path, &all_runs)? {
            return Ok(());
        }
        for (run, custody) in contexts {
            evidence::checkout_interrupted_custody(
                &self.database,
                &binding.path,
                run,
                &custody,
                context.now_ms,
                stage_custody,
            )?;
        }
        for entry in &tree.entries {
            scope.allow_reviewed_entry(entry.path.clone(), (&entry.metadata).into(), entry.sha256);
        }
        scope
            .manual_losses
            .insert("interrupted_run_lifecycle_metadata");
        if !stage_custody {
            scope.log_guard = Some(Arc::new(tree));
        }
        Ok(())
    }
}
