//! A reviewed terminal pytest temporary directory can include complete generated test cases.
//! The evidence decision binds the whole directory and the native producing run before staging.
#[cfg(target_os = "linux")]
mod manifest;
mod producer;

use super::*;
use crate::database::{Database, DatabaseError, OptionalExtension, params};
#[cfg(target_os = "linux")]
use crate::test_state::TestRunStore;
use devcoordinator2_api::{ProtocolError, results::RegisteredRepository};
#[cfg(target_os = "linux")]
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
    producer::temp_prefix(name).is_some()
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
    database
        .read(|db| {
            let raw = db
                .query_row(
                    "SELECT technical_note FROM decisions WHERE repository_id=$1 AND decision_id=$2
             AND title=$3 AND aspect='data' AND superseded_by IS NULL",
                    params![registration.repository_id, selection.decision_id, title],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            let Some(proof) = raw
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Assessment>(raw).ok())
            else {
                return Ok(None);
            };
            if !proof.binds(registration, request, &selection.name) {
                return Ok(None);
            }
            let bound = crate::repository::relocation::terminal_origin_matches(
                db,
                &registration.worktree_id,
                &registration.repository_id,
                &request.path,
                &proof.origin,
            )?;
            Ok::<_, DatabaseError>(bound.then_some(proof))
        })
        .map_err(crate::storage::db_error)
}

#[cfg(target_os = "linux")]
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
        || !crate::test_state::terminal_report::matches(&plan, summary, &report)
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
    let Some(suite) = producer::suite(check) else {
        return Ok(false);
    };
    let Some(tests) = open_child(root, suite)? else {
        return Ok(false);
    };
    let before = stat(&tests, "conftest.py")?;
    let Some(conftest) = read_json_bytes(&tests, "conftest.py")? else {
        return Ok(false);
    };
    if before.st_nlink != 1
        || stat_key(&before) != stat_key(&stat(&tests, "conftest.py")?)
        || crate::storage::hash(&conftest) != review.conftest_sha256
        || !producer::matches(&review.name, &conftest)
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

#[cfg(target_os = "linux")]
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
    // Re-open both before and after the staging rename. A producer, sealed
    // report, history or approval that changed during either scan must hold
    // the whole directory, even when the file manifest still matches.
    let still_reviewed = || -> Result<bool, TestStateError> {
        let Some(reopened) = open_worktree_if_present(Path::new(&request.path))? else {
            return Ok(false);
        };
        let Some(latest) = open_chain(&reopened, CURRENT)? else {
            return Ok(false);
        };
        let Some(latest_scratch) = open_child(&latest, "scratch")? else {
            return Ok(false);
        };
        Ok(directory_key(&latest)? == directory_key(current)?
            && directory_key(&latest_scratch)? == directory_key(scratch)?
            && matches_directory(&reopened, &request.worktree, owner)?
            && read_json_bytes(&latest, SUMMARY_FILE)?
                .is_some_and(|p| crate::storage::hash(&p) == request.summary_sha256)
            && source_matches(review, request, &reopened, &latest, summary)?
            && review_current())
    };
    if crate::storage::ensure_relocation_inactive(&[
        Path::new(&request.path).join(".devcoordinator/test/current/scratch")
    ])
    .is_err()
        || !still_reviewed().unwrap_or(false)
    {
        return refused;
    }
    let vault = create_directory(test, staging_name, 0o700, None)?;
    test.sync_all()
        .map_err(|e| filesystem("sync scratch recovery directory", e))?;
    let mutation = (|| {
        if !stage_reviewed(scratch, &review.name, &vault, |staged| {
            directory_key(staged).is_ok_and(|key| key == identity)
                && scope.scan(staged).is_ok_and(|after| after == seal)
                && still_reviewed().unwrap_or(false)
        })? {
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

#[cfg(any(target_os = "linux", test))]
fn stage_reviewed(
    scratch: &File,
    name: &str,
    vault: &File,
    verify: impl FnOnce(&File) -> bool,
) -> Result<bool, TestStateError> {
    unix_fs::renameat_with(scratch, name, vault, "tree", RenameFlags::NOREPLACE)
        .map_err(|e| errno("stage reviewed scratch directory", e))?;
    let verified = scratch.sync_all().is_ok()
        && vault.sync_all().is_ok()
        && open_child(vault, "tree")
            .ok()
            .flatten()
            .as_ref()
            .is_some_and(verify);
    if !verified {
        // Never overwrite a replacement. A nonempty vault remains available
        // through the existing recovery_directory receipt.
        let _ = unix_fs::renameat_with(vault, "tree", scratch, name, RenameFlags::NOREPLACE);
    }
    Ok(verified)
}

#[test]
fn rejected_stage_restores_only_to_an_unoccupied_name() {
    use std::os::unix::fs::MetadataExt as _;
    let root = tempfile::tempdir().unwrap();
    let parent = File::open(root.path()).unwrap();
    let vault = create_directory(&parent, "vault", 0o700, None).unwrap();
    let scratch = create_directory(&parent, "scratch", 0o700, None).unwrap();
    let original = root.path().join("scratch/selected");
    let staged = root.path().join("vault/tree");
    std::fs::create_dir(&original).unwrap();
    std::fs::write(original.join("keep"), b"reviewed").unwrap();
    for replacement in [false, true] {
        let approved = stage_reviewed(&scratch, "selected", &vault, |_| {
            assert!(!original.exists());
            assert_eq!(vault.metadata().unwrap().mode() & 0o777, 0o700);
            assert_eq!(std::fs::read(staged.join("keep")).unwrap(), b"reviewed");
            if replacement {
                std::fs::create_dir(&original).unwrap();
                std::fs::write(original.join("keep"), b"replacement").unwrap();
            }
            false
        })
        .unwrap();
        assert!(!approved);
        if replacement {
            assert_eq!(
                std::fs::read(original.join("keep")).unwrap(),
                b"replacement"
            );
            assert_eq!(std::fs::read(staged.join("keep")).unwrap(), b"reviewed");
        } else {
            assert_eq!(std::fs::read(original.join("keep")).unwrap(), b"reviewed");
            assert!(!staged.exists());
        }
    }
}
