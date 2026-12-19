//! Run records live with the executor logs. Their lifetime is governed by the
//! same retention lock and budget. Never copy the environment or scratch here.
use super::*;
use sha2::{Digest, Sha256};

const RECORDS: [&str; 3] = [PLAN_FILE, SUMMARY_FILE, REPORT_FILE];
const PROOF: &str = "run-proof";
const SEAL: &str = "seal.json";

fn invalid() -> TestStateError {
    TestStateError::Invalid("retained run records are incomplete or changed".into())
}

struct Records {
    files: [Vec<u8>; 3],
}

impl Records {
    fn read(dir: &File, private_owner: Option<u32>) -> Result<Self, TestStateError> {
        let mut files = [vec![], vec![], vec![]];
        for (index, name) in RECORDS.into_iter().enumerate() {
            if let Some(uid) = private_owner {
                check_file(dir, name, uid)?;
            }
            files[index] = read_json_bytes(dir, name)?.ok_or_else(invalid)?;
        }
        Ok(Self { files })
    }

    fn digest(&self, run_id: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(b"devcoordinator2/run-proof/v1\0");
        for bytes in std::iter::once(run_id.as_bytes()).chain(self.files.iter().map(Vec::as_slice))
        {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
        crate::storage::hex(&hash.finalize())
    }

    fn validate(&self, run_id: &str) -> Result<TestSummary, TestStateError> {
        let plan = ExecutionPlan::from_json(&self.files[0]).map_err(|_| invalid())?;
        let summary: TestSummary = serde_json::from_slice(&self.files[1]).map_err(|_| invalid())?;
        let report: ExecutionReport =
            serde_json::from_slice(&self.files[2]).map_err(|_| invalid())?;
        report.validate().map_err(|_| invalid())?;
        // The report carries the individual artifact tree digests. Delivery
        // checks them again against the actual retained files and catalog.
        if plan.run_id != run_id || !terminal_report::matches(&plan, &summary, &report) {
            return Err(invalid());
        }
        Ok(summary)
    }
}

fn check_file(dir: &File, name: &str, uid: u32) -> Result<(), TestStateError> {
    let stat = unix_fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid())?;
    if unix_fs::FileType::from_raw_mode(stat.st_mode) != unix_fs::FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_uid != uid
        || stat.st_mode & 0o7777 != 0o600
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn seal(root: &File, run: &File, run_id: &str) -> Result<(), TestStateError> {
    let (uid, gid) = TestRunStore.owner(run)?;
    let Ok(marker) = unix_fs::statat(run, "finalization.pending", AtFlags::SYMLINK_NOFOLLOW) else {
        return Ok(());
    };
    if !owned_empty_log_file(&marker, uid) {
        return Err(invalid());
    }
    let Some(current) = open_chain(root, &[".devcoordinator", "test", "current"])? else {
        return Ok(());
    };
    // An interrupted process or a malformed executor result is still a
    // terminal run, but cannot supply a proof. Do not block its cleanup.
    let Ok(records) = Records::read(&current, None) else {
        return Ok(());
    };
    let Ok(summary) = records.validate(run_id) else {
        return Ok(());
    };
    if summary.execution_uid.unwrap_or(summary.caller_uid) != uid
        || TestRunStore.owner(&current)?.0 != uid
    {
        return Ok(());
    }
    let executor = open_child(run, "executor")?.ok_or_else(invalid)?;
    if TestRunStore.owner(&executor)?.0 != uid {
        return Err(invalid());
    }
    let digest = records.digest(run_id);
    let proof = match open_child(&executor, PROOF)? {
        None => create_directory(&executor, PROOF, 0o700, Some((uid, gid)))?,
        Some(dir) => {
            if TestRunStore.owner(&dir)?.0 != uid {
                return Err(invalid());
            }
            if let Some(previous) = read_json::<String>(&dir, SEAL)? {
                check_file(&dir, SEAL, uid)?;
                return if previous == digest
                    && Records::read(&dir, Some(uid))?.digest(run_id) == digest
                {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
            dir
        }
    };
    for (name, bytes) in RECORDS.into_iter().zip(&records.files) {
        atomic_bytes(&proof, name, bytes, 0o600, uid, gid)?;
    }
    atomic_json(&proof, SEAL, &digest, 0o600, uid, gid)?;
    executor
        .sync_all()
        .map_err(|e| filesystem("sync run proof", e))
}

impl TestRunStore {
    pub(crate) fn open_proof_run(
        &self,
        worktree: &Path,
        run_id: &str,
        running: bool,
    ) -> Result<Option<(File, TestSummary)>, TestStateError> {
        validate_run_id(run_id)?;
        let current = self.open_current(worktree)?;
        let live = if let Some(dir) = current {
            let summary = read_json::<TestSummary>(&dir, SUMMARY_FILE)?;
            if let Some(row) = summary.filter(|row| row.run_id == run_id) {
                validate_summary(&row)?;
                Some((dir, row))
            } else {
                if self
                    .read_current_plan(&dir)?
                    .is_some_and(|p| p.run_id == run_id)
                {
                    return Err(invalid());
                }
                None
            }
        } else {
            None
        };
        // Only a live, running check can authorize a new save.
        if running {
            return Ok(live);
        }
        let root = open_worktree(worktree)?;
        let Some(proof) = open_chain(
            &root,
            &[
                ".devcoordinator",
                "test",
                "logs",
                "runs",
                run_id,
                "executor",
                PROOF,
            ],
        )?
        else {
            // Compatibility with a current result from before run archives.
            return Ok(live);
        };
        let uid = self.owner(&proof)?.0;
        check_file(&proof, SEAL, uid)?;
        let records = Records::read(&proof, Some(uid))?;
        let digest = records.digest(run_id);
        if read_json::<String>(&proof, SEAL)? != Some(digest.clone()) {
            return Err(invalid());
        }
        let row = records.validate(run_id)?;
        if let Some((dir, _)) = live
            && (self.owner(&dir)?.0 != uid || Records::read(&dir, None)?.digest(run_id) != digest)
        {
            return Err(invalid());
        }
        Ok(Some((proof, row)))
    }
}
