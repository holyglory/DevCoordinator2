//! Checkout-only exceptions for proven outputs of the selected terminal test run.
use super::{CheckoutBinding, Context, HostBackend, SourceScope};
use crate::database::{DatabaseError, params};
use crate::storage::{db_error, evidence, fs};
use crate::test_state::{
    CONTAINER_CREATION_CLOSED_FILE, TestRunStore, container_creation_seal_bytes,
};
use devcoordinator2_api::{ProtocolError, results::TestStatus};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

const CURRENT: &str = ".devcoordinator/test/current";
const FOUR_WEEKS_SECONDS: u64 = 28 * 24 * 60 * 60;

impl HostBackend {
    pub(super) fn include_terminal_current(
        &self,
        sources: &mut SourceScope,
        binding: &CheckoutBinding,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        let root = &binding.path;
        let store = TestRunStore;
        let Ok(Some(current)) = store.open_current(root) else {
            return Ok(());
        };
        let Ok(Some(summary)) = store.read_current_summary(root) else {
            return Ok(());
        };
        if summary.status == TestStatus::Running
            || context.active_worktrees.iter().any(|path| path == root)
        {
            return Ok(());
        }
        let Some(finished) = summary.finished_at.as_ref().and_then(|value| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
        }) else {
            return Ok(());
        };
        let cutoff = context.now_ms.saturating_sub(
            context
                .retention_age_seconds
                .max(FOUR_WEEKS_SECONDS)
                .saturating_mul(1000),
        );
        if finished.unix_timestamp_nanos() / 1_000_000 >= i128::from(cutoff)
            || finished.unix_timestamp() < 0
        {
            return Ok(());
        }
        let uid = summary.execution_uid.unwrap_or(summary.caller_uid);
        if uid == 0
            || !context
                .repositories
                .iter()
                .any(|repo| repo.id == binding.physical_repository_id && repo.execution_uid == uid)
            || !current.metadata().is_ok_and(|st| st.uid() == uid)
        {
            return Ok(());
        }
        let Ok(Some(plan)) = store.read_current_plan(&current) else {
            return Ok(());
        };
        let origin = Path::new(&plan.worktree_root);
        if plan.run_id != summary.run_id
            || plan.test != summary.test
            || Path::new(&plan.current_dir) != origin.join(CURRENT)
            || Path::new(&plan.log_dir)
                != origin
                    .join(".devcoordinator/test/logs/runs")
                    .join(&summary.run_id)
        {
            return Ok(());
        }
        if !self.matches_current_plan_origin(binding, origin)? {
            return Ok(());
        }
        let Ok(history) = store.read_history(root) else {
            return Ok(());
        };
        let mut selected = history
            .iter()
            .filter(|entry| entry.run_id == summary.run_id);
        if !selected.next().is_some_and(|entry| {
            entry.test == summary.test
                && entry.status == summary.status
                && entry.started_at == summary.started_at
                && entry.finished_at == summary.finished_at
        }) || selected.next().is_some()
        {
            return Ok(());
        }
        let Ok(retries) = store.read_evidence(root) else {
            return Ok(());
        };
        let retained_runs = history
            .iter()
            .map(|row| row.run_id.as_str())
            .chain(retries.iter().map(|row| row.run_id.as_str()))
            .collect();
        if evidence::checkout_runs_are_protected(&self.database, root, &retained_runs)? {
            return Ok(());
        }
        let base = Path::new(CURRENT);
        if let Ok(seal) = container_creation_seal_bytes(&summary.run_id) {
            sources.allow_terminal_file(
                base.join(CONTAINER_CREATION_CLOSED_FILE),
                uid,
                seal.len() as u64,
                Sha256::digest(seal).into(),
            );
        }
        for name in ["checks", "artifacts", "scratch"] {
            sources.allow_terminal_directory(base.join(name), uid);
        }
        for check in &plan.checks {
            if safe_output_path(Path::new(&check.name)) {
                sources.allow_terminal_directory(base.join("scratch").join(&check.name), uid);
                sources.allow_terminal_directory(base.join("checks").join(&check.name), uid);
            }
        }
        if !plan.environment_files.is_empty() || !plan.postgres_databases.is_empty() {
            // The empty owner list contains no recoverable container or private value.
            sources.allow_terminal_file(
                base.join("containers.json"),
                uid,
                3,
                Sha256::digest(b"[]\n").into(),
            );
        }
        // A declared artifact may be retained inside the framework directories.
        // Both the producer's declaration and its matching run receipt are required;
        // the descriptor-bound filesystem walk checks the actual bytes and owner.
        if let Ok(Some(report)) = store.read_report(&current)
            && report.run_id == summary.run_id
            && report.test == summary.test
            && report.source_digest == plan.source_digest
            && report.config_digest == plan.config_digest
            && report.started_at == summary.started_at
            && report.finished_at == summary.finished_at
            && matches!(
                (&report.status, &summary.status),
                (
                    devcoordinator2_executor_protocol::RunStatus::Passed,
                    TestStatus::Passed
                ) | (
                    devcoordinator2_executor_protocol::RunStatus::Failed,
                    TestStatus::Failed
                )
            )
        {
            for result in &report.checks {
                let Some(check) = plan.checks.iter().find(|check| check.name == result.name) else {
                    continue;
                };
                for receipt in &result.artifacts {
                    let path = Path::new(&receipt.path);
                    let framework_output = ["artifacts", "scratch", "checks"].iter().any(|name| {
                        path.strip_prefix(base.join(name))
                            .is_ok_and(safe_output_path)
                    });
                    // A database descriptor may contain private credentials. Its
                    // name alone proves nothing: require the issuing check's exact
                    // environment-file binding as well as a matching producer receipt.
                    let database_output = plan
                        .environment_files
                        .get(&check.name)
                        .is_some_and(|file| path == base.join(file));
                    if !check.produces.contains(&receipt.path)
                        || !(framework_output || database_output)
                    {
                        continue;
                    }
                    if let Some(digest) = receipt_digest(&receipt.sha256) {
                        sources.allow_terminal_file(path.to_owned(), uid, receipt.size, digest);
                    }
                }
            }
        }
        Ok(())
    }
    /// The original execution plan survives relocation unchanged. Bind it
    /// through the registry without opening a historical path. Each relocation must advance
    /// the checkout revision along one unambiguous chain to its currently registered path.
    pub(super) fn matches_current_plan_origin(
        &self,
        binding: &CheckoutBinding,
        origin: &Path,
    ) -> Result<bool, ProtocolError> {
        self.database
            .read(|connection| {
                connection
                    .query_row(
                        "WITH RECURSIVE chain(path, revision) AS (
                            SELECT $4::text, 0::bigint FROM worktrees
                            WHERE worktree_id=$1 AND repository_id=$2 AND worktree_path=$3
                            UNION ALL
                            SELECT a.new_path, m.checkout_revision FROM chain c
                            JOIN registry_path_aliases a ON a.old_path=c.path
                                AND a.worktree_id=$1 AND a.repository_id=$2
                            JOIN repository_relocations m ON m.relocation_id=a.relocation_id
                                AND m.worktree_id=a.worktree_id AND m.repository_id=a.repository_id
                                AND m.old_path=a.old_path AND m.new_path=a.new_path
                                AND m.state='committed' AND m.committed_at IS NOT NULL
                                AND m.checkout_revision>c.revision
                            WHERE c.path<>$3
                                AND NOT EXISTS (SELECT 1 FROM worktrees w WHERE w.worktree_path=c.path)
                                AND NOT EXISTS (SELECT 1 FROM registry_path_aliases other
                                    WHERE other.worktree_id=a.worktree_id AND other.new_path=a.new_path
                                        AND other.old_path<>a.old_path)
                         )
                         SELECT EXISTS (SELECT 1 FROM chain WHERE path=$3)
                             AND ($3=$4 OR NOT EXISTS (SELECT 1 FROM registry_path_aliases WHERE old_path=$3))",
                        params![
                            binding.worktree_id,
                            binding.physical_repository_id,
                            binding.path.to_string_lossy().as_ref(),
                            origin.to_string_lossy().as_ref()
                        ],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(DatabaseError::from)
            })
            .map_err(db_error)
    }
}

fn safe_output_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|component| {
            let Component::Normal(name) = component else {
                return false;
            };
            name.to_str()
                .is_some_and(|name| !name.starts_with('.') && !name.chars().any(char::is_control))
                && !fs::protected_metadata_name(name)
                && HostBackend::ignored_review_path_allowed(Path::new(name))
        })
}

fn receipt_digest(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.is_ascii() {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(digest)
}
