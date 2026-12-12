//! A reviewed terminal pytest temporary directory can include complete generated test cases.
//! The evidence decision binds the whole directory and the native producing run before staging.
mod manifest;

use super::*;
use crate::database::{Database, DatabaseError, OptionalExtension, params};
use crate::test_state::TestRunStore;
use devcoordinator2_api::{ProtocolError, results::RegisteredRepository};
use devcoordinator2_executor_protocol::{ExecutionPlan, ExecutionReport, LeafStatus, RunStatus};
use serde::Deserialize;

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assessment {
    kind: String,
    worktree_id: String,
    run_id: String,
    name: String,
    origin: String,
    plan_sha256: String,
    report_sha256: String,
    summary_sha256: String,
    conftest_sha256: String,
    manifest_sha256: String,
    user_consent_source: String,
    device: u64,
    inode: u64,
    pub(super) logical_bytes: u64,
}

pub(super) fn producer_name(name: &str) -> bool {
    if let Some(user) = name.strip_prefix("pytest-of-") {
        return !user.is_empty()
            && user.len() <= 32
            && user
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'));
    }
    name.strip_prefix("airfoilfoam-tests-").is_some_and(|id| {
        id.len() == 8
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    })
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Assessment {
    fn binds(
        &self,
        registration: &RegisteredRepository,
        request: &RetireAgedCurrentScratch,
        name: &str,
    ) -> bool {
        self.kind == "terminal_pytest_scratch_tree_v1"
            && self.worktree_id == registration.worktree_id
            && self.run_id == request.run_id
            && self.name == name
            && self.summary_sha256 == request.summary_sha256
            && self
                .user_consent_source
                .split_once("#user-message-sha256-")
                .is_some_and(|(source, sha)| {
                    !source.is_empty() && !source.chars().any(char::is_whitespace) && digest(sha)
                })
            && [
                &self.plan_sha256,
                &self.report_sha256,
                &self.conftest_sha256,
                &self.manifest_sha256,
            ]
            .into_iter()
            .all(|v| digest(v))
    }
}

pub(crate) fn assessment(
    database: &Database,
    registration: &RegisteredRepository,
    request: &RetireAgedCurrentScratch,
) -> Result<Option<Assessment>, ProtocolError> {
    let Some(selection) = &request.directory else {
        return Ok(None);
    };
    let title = format!(
        "Verify terminal scratch directory {} for {}",
        selection.name, registration.worktree_id
    );
    database.read(|db| {
        let raw = db.query_row(
            "SELECT technical_note FROM decisions WHERE repository_id=$1 AND decision_id=$2
             AND title=$3 AND aspect='data' AND superseded_by IS NULL",
            params![registration.repository_id, selection.decision_id, title],
            |r|r.get::<_,Option<String>>(0),
        ).optional()?.flatten();
        let Some(proof) = raw.as_deref().and_then(|raw| serde_json::from_str::<Assessment>(raw).ok()) else {return Ok(None)};
        if !proof.binds(registration,request,&selection.name) {return Ok(None)}
        // Follow only committed moves of the same physical checkout to its sealed plan origin.
        let bound: bool = db.query_row(
            "WITH RECURSIVE paths(path) AS (
             SELECT w.worktree_path FROM worktrees w WHERE w.worktree_id=$1 AND w.repository_id=$2 AND w.worktree_path=$3
             UNION SELECT a.old_path FROM paths p JOIN registry_path_aliases a ON a.new_path=p.path
               AND a.worktree_id=$1 AND a.repository_id=$2
               JOIN repository_relocations m ON m.relocation_id=a.relocation_id AND m.state='committed')
             SELECT EXISTS(SELECT 1 FROM paths WHERE path=$4)",
            params![registration.worktree_id, registration.repository_id, request.path, proof.origin],
            |r|r.get(0),
        )?;
        Ok::<_,DatabaseError>(bound.then_some(proof))
    }).map_err(crate::storage::db_error)
}

fn source_matches(
    review: &Assessment,
    request: &RetireAgedCurrentScratch,
    root: &File,
    current: &File,
    summary: &TestSummary,
) -> Result<bool, TestStateError> {
    let Some(plan_bytes) = read_json_bytes(current, "check-plan.json")? else {
        return Ok(false);
    };
    let Some(report_bytes) = read_json_bytes(current, "check-report.json")? else {
        return Ok(false);
    };
    if crate::storage::hash(&plan_bytes) != review.plan_sha256
        || crate::storage::hash(&report_bytes) != review.report_sha256
    {
        return Ok(false);
    }
    let Ok(plan) = ExecutionPlan::from_json(&plan_bytes) else {
        return Ok(false);
    };
    let Ok(report) = ExecutionReport::from_json(&report_bytes) else {
        return Ok(false);
    };
    let origin = Path::new(&review.origin);
    if plan.run_id != request.run_id
        || plan.test != summary.test
        || plan.worktree_root != review.origin
        || Path::new(&plan.current_dir) != origin.join(".devcoordinator/test/current")
        || Path::new(&plan.log_dir)
            != origin
                .join(".devcoordinator/test/logs/runs")
                .join(&review.run_id)
        || report.source_changed
        || report.run_id != plan.run_id
        || report.test != plan.test
        || report.source_digest != plan.source_digest
        || report.config_digest != plan.config_digest
        || report.started_at != summary.started_at
        || report.finished_at != summary.finished_at
        || !matches!(
            (&report.status, &summary.status),
            (RunStatus::Passed, TestStatus::Passed) | (RunStatus::Failed, TestStatus::Failed)
        )
    {
        return Ok(false);
    }
    let [check] = &plan.checks[..] else {
        return Ok(false);
    };
    let [result] = &report.checks[..] else {
        return Ok(false);
    };
    if result.name != check.name
        || result.fingerprint != check.fingerprint
        || result.started_at.is_none()
        || !matches!(result.status, LeafStatus::Passed | LeafStatus::Failed)
    {
        return Ok(false);
    }
    let Some([python, module, pytest, test, ..]) = check.command.as_deref() else {
        return Ok(false);
    };
    if python != ".venv/bin/python"
        || module != "-m"
        || pytest != "pytest"
        || !test.starts_with("tests/")
        || !test
            .split('/')
            .all(|c| c != "." && c != ".." && !c.is_empty())
    {
        return Ok(false);
    }
    let Some(tests) = open_child(root, "tests")? else {
        return Ok(false);
    };
    let Some(conftest) = read_json_bytes(&tests, "conftest.py")? else {
        return Ok(false);
    };
    if crate::storage::hash(&conftest) != review.conftest_sha256
        || !std::str::from_utf8(&conftest).is_ok_and(|src| {
            src.lines().any(|line| {
                line.trim() == r#"_TMP = tempfile.mkdtemp(prefix="airfoilfoam-tests-")"#
            })
        })
    {
        return Ok(false);
    }
    let history = TestRunStore.read_history(Path::new(&request.path))?;
    let mut matching = history.iter().filter(|h| h.run_id == summary.run_id);
    Ok(matching.next().is_some_and(|h| {
        h.test == summary.test
            && h.status == summary.status
            && h.started_at == summary.started_at
            && h.finished_at == summary.finished_at
    }) && matching.next().is_none())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn retire(
    review: &Assessment,
    request: &RetireAgedCurrentScratch,
    root: &File,
    test: &File,
    current: &File,
    scratch: &File,
    summary: &TestSummary,
    owner: u32,
    cutoff_ms: u64,
    review_current: impl Fn() -> bool,
) -> Result<(Status, Option<String>), TestStateError> {
    let refused = Ok((Status::Unverified, None));
    if owner == 0 || !source_matches(review, request, root, current, summary).unwrap_or(false) {
        return refused;
    }
    if let Some(user) = review.name.strip_prefix("pytest-of-")
        && !crate::usage::user_record(owner)
            .is_ok_and(|record| record.name == std::ffi::OsStr::new(user))
    {
        return refused;
    }
    let recovery_name = format!(".aged-scratch-tree-{}", &review.manifest_sha256[..32]);
    let staging_name = recovery_name.as_str();
    // A previous interruption keeps its exact staged path discoverable on retry.
    if open_child(test, staging_name)?.is_some() {
        return Ok((Status::Unverified, Some(recovery_name)));
    }
    let Some(source) = open_child(scratch, &review.name)? else {
        return Ok((Status::Missing, None));
    };
    let identity = directory_key(&source)?;
    if identity != (review.device, review.inode, owner) || review.device != request.scratch.device {
        return refused;
    }
    let scope = manifest::Scope::new(review, request, owner, cutoff_ms, scratch)?;
    let Ok(seal) = scope.scan(&source) else {
        return refused;
    };
    if seal.digest() != review.manifest_sha256 || seal.bytes != review.logical_bytes {
        return refused;
    }
    // Re-open current and check the same summary and producer after the potentially expensive walk.
    let Some(reopened) = open_worktree_if_present(Path::new(&request.path))? else {
        return refused;
    };
    let Some(latest) = open_chain(&reopened, CURRENT)? else {
        return refused;
    };
    let Some(latest_scratch) = open_child(&latest, "scratch")? else {
        return refused;
    };
    if directory_key(&latest)? != directory_key(current)?
        || directory_key(&latest_scratch)? != directory_key(scratch)?
        || !matches_directory(&reopened, &request.worktree, owner)?
        || !read_json_bytes(&latest, SUMMARY_FILE)?
            .is_some_and(|p| crate::storage::hash(&p) == request.summary_sha256)
        || crate::storage::ensure_relocation_inactive(&[
            Path::new(&request.path).join(".devcoordinator/test/current/scratch")
        ])
        .is_err()
    {
        return refused;
    }
    if !review_current() {
        return refused;
    }
    let vault = create_directory(test, staging_name, 0o700, None)?;
    test.sync_all()
        .map_err(|e| filesystem("sync scratch recovery directory", e))?;
    let mutation = (|| {
        unix_fs::renameat_with(
            scratch,
            review.name.as_str(),
            &vault,
            "tree",
            RenameFlags::NOREPLACE,
        )
        .map_err(|e| errno("stage reviewed scratch directory", e))?;
        let verified = open_child(&vault, "tree")?.is_some_and(|staged| {
            directory_key(&staged).is_ok_and(|key| key == identity)
                && scope.scan(&staged).is_ok_and(|after| after == seal)
        });
        scratch
            .sync_all()
            .map_err(|e| filesystem("sync staged scratch source", e))?;
        vault
            .sync_all()
            .map_err(|e| filesystem("sync staged scratch custody", e))?;
        if !verified || !review_current() {
            let _ = unix_fs::renameat_with(
                &vault,
                "tree",
                scratch,
                review.name.as_str(),
                RenameFlags::NOREPLACE,
            );
            return Ok(Status::Unverified);
        }
        // Only the pinned and sealed entries may be removed; a changed entry stays in custody.
        seal.remove(&source)?;
        unix_fs::unlinkat(&vault, "tree", AtFlags::REMOVEDIR)
            .map_err(|e| errno("retire reviewed scratch root", e))?;
        Ok::<_, TestStateError>(Status::Retired)
    })();
    let recovery = unix_fs::unlinkat(test, staging_name, AtFlags::REMOVEDIR)
        .is_err()
        .then(|| staging_name.to_string());
    for parent in [scratch, test] {
        parent
            .sync_all()
            .map_err(|e| filesystem("sync scratch directory retirement", e))?
    }
    Ok((mutation.unwrap_or(Status::Unverified), recovery))
}
