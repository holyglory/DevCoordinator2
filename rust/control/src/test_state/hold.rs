//! Bound a diagnostic hold to an exact failed run and its execution owner.
//! A hold stops replacement and retention. Releasing it never removes data.
use super::*;
use devcoordinator2_api::results::TestScratchHold;
use sha2::{Digest, Sha256};

const NAME: &str = "diagnostic-hold.json";
const DAY: u64 = 86_400_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    run_id: String,
    issued_at_ms: u64,
    until_ms: u64,
    summary_sha256: String,
}

fn now_ms() -> Result<u64, TestStateError> {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .try_into()
        .map_err(|_| invalid())
}

fn invalid() -> TestStateError {
    TestStateError::Invalid("Failed-run diagnostic hold or terminal identity is invalid".into())
}

fn identity(current: &File, uid: u32, run_id: &str) -> Result<String, TestStateError> {
    validate_run_id(run_id)?;
    let bytes = read_json_bytes(current, SUMMARY_FILE)?.ok_or_else(invalid)?;
    let row: TestSummary = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    validate_summary(&row)?;
    if row.run_id != run_id
        || row.execution_uid.unwrap_or(row.caller_uid) != uid
        || !matches!(
            row.status,
            TestStatus::Failed
                | TestStatus::TimedOut
                | TestStatus::Interrupted
                | TestStatus::Cancelled
        )
    {
        return Err(TestStateError::Invalid(
            "Select the exact current failed, timed-out, cancelled or interrupted run".into(),
        ));
    }
    Ok(crate::storage::hex(&Sha256::digest(&bytes)))
}

fn read(current: &File) -> Result<Option<Hold>, TestStateError> {
    let Some(hold) = read_json::<Hold>(current, NAME)? else {
        return Ok(None);
    };
    let uid = TestRunStore.owner(current)?.0;
    let stat = unix_fs::statat(current, NAME, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid())?;
    if stat.st_nlink != 1
        || stat.st_uid != uid
        || stat.st_mode & 0o7777 != 0o600
        || hold.until_ms <= hold.issued_at_ms
        || hold.until_ms - hold.issued_at_ms > DAY
    {
        return Err(invalid());
    }
    if hold.until_ms <= now_ms()? {
        return Ok(None);
    }
    if identity(current, uid, &hold.run_id)? != hold.summary_sha256 {
        return Err(invalid());
    }
    Ok(Some(hold))
}

pub(crate) fn held_run(worktree: &Path) -> Result<Option<String>, TestStateError> {
    let Some(root) = open_worktree_for_read(worktree)? else {
        return Ok(None);
    };
    let Some(current) = open_chain_for_read(&root, &[".devcoordinator", "test", "current"])? else {
        return Ok(None);
    };
    Ok(read(&current)?.map(|hold| hold.run_id))
}

pub(super) fn check_replace(test: &File) -> Result<(), TestStateError> {
    if let Some(current) = open_child_for_read(test, "current")?
        && let Some(hold) = read(&current)?
    {
        return Err(TestStateError::Invalid(format!(
            "Diagnostics for {} are held until Unix millisecond {}. Use another checkout or release this run with test.scratch.hold and until_ms 0.",
            hold.run_id, hold.until_ms
        )));
    }
    Ok(())
}

pub(crate) fn set(
    worktree: &Path,
    run_id: &str,
    uid: u32,
    until_ms: u64,
) -> Result<TestScratchHold, TestStateError> {
    let current = TestRunStore.open_current(worktree)?.ok_or_else(invalid)?;
    let (owner, gid) = TestRunStore.owner(&current)?;
    if uid != owner {
        return Err(invalid());
    }
    let summary_sha256 = identity(&current, uid, run_id)?;
    let now = now_ms()?;
    let previous = read(&current)?;
    if until_ms == 0 {
        if previous.is_some() {
            unix_fs::unlinkat(&current, NAME, AtFlags::empty())
                .map_err(|e| errno("release diagnostic hold", e))?;
            current
                .sync_all()
                .map_err(|e| filesystem("sync diagnostic hold release", e))?;
        }
    } else {
        if until_ms <= now || until_ms - now > DAY {
            return Err(TestStateError::Invalid(
                "Set until_ms within the next 24 hours or use 0 to release this run".into(),
            ));
        }
        if previous.is_none_or(|hold| hold.until_ms != until_ms) {
            atomic_json(
                &current,
                NAME,
                &Hold {
                    run_id: run_id.into(),
                    issued_at_ms: now,
                    until_ms,
                    summary_sha256,
                },
                0o600,
                uid,
                gid,
            )?;
        }
    }
    Ok(TestScratchHold {
        run_id: run_id.into(),
        held: until_ms != 0,
        until_ms,
    })
}
