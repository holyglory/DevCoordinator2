//! Read an entire directory-only interrupted log tree under the native writer locks.
//! Retention never obtains this whole-checkout review capability.
use super::*;

pub struct ReviewedLogEntry {
    pub path: PathBuf,
    pub metadata: std::fs::Metadata,
    pub sha256: Option<[u8; 32]>,
}

pub struct ReviewedRunManifest {
    pub metadata: RunLogMetadata,
    pub original: String,
}

pub struct ReviewedLogTree {
    pub entries: Vec<ReviewedLogEntry>,
    pub manifests: Vec<ReviewedRunManifest>,
    // Pins survive final verification until the reviewed checkout is removed.
    _maintenance: RetentionLock,
    _leases: Vec<File>,
}

impl ReviewedLogTree {
    fn record(
        &mut self,
        relative: PathBuf,
        file: &File,
        uid: u32,
        gid: u32,
        mode: u32,
        bytes: Option<&[u8]>,
    ) -> Result<(), LogQueryError> {
        let st = file.metadata().map_err(|_| LogQueryError::Unavailable)?;
        if st.uid() != uid
            || st.gid() != gid
            || st.mode() & 0o7777 != mode
            || bytes.is_none() != st.is_dir()
            || bytes
                .is_some_and(|raw| !st.is_file() || st.nlink() != 1 || st.len() != raw.len() as u64)
        {
            return Err(LogQueryError::StoreMalformed);
        }
        self.entries.push(ReviewedLogEntry {
            path: relative,
            metadata: st,
            sha256: bytes.map(|raw| Sha256::digest(raw).into()),
        });
        Ok(())
    }
}

/// Any additional file, active writer or missing bound identity keeps the tree protected.
pub fn review_empty_interrupted_logs(
    worktree: &Path,
    uid: u32,
    gid: u32,
) -> Result<ReviewedLogTree, LogQueryError> {
    if uid == 0 {
        return Err(LogQueryError::StoreMalformed);
    }
    let maintenance = existing_retention_lock(worktree)?;
    let logs = maintenance
        .logs()
        .try_clone()
        .map_err(|_| LogQueryError::Unavailable)?;
    let lock = interrupted_run::entry(&logs, "maintenance.lock", false)?;
    let runs = interrupted_run::entry(&logs, "runs", true)?;
    let mut names = retention_names(&logs, 2)?;
    names.sort();
    if names != ["maintenance.lock", "runs"]
        || file_identity(&lock)? != file_identity(&maintenance._file)?
    {
        return Err(LogQueryError::StoreMalformed);
    }
    let base = Path::new(".devcoordinator/test/logs");
    let mut result = ReviewedLogTree {
        entries: vec![],
        manifests: vec![],
        _maintenance: maintenance,
        _leases: vec![],
    };
    result.record(base.into(), &logs, 0, 0, 0o711, None)?;
    result.record(base.join("maintenance.lock"), &lock, 0, 0, 0o600, Some(&[]))?;
    result.record(base.join("runs"), &runs, 0, 0, 0o711, None)?;
    let mut ids = retention_names(&runs, 32)?;
    ids.sort();
    if ids.is_empty() {
        return Err(LogQueryError::StoreMalformed);
    }
    for id in ids {
        validate_run_id(&id).map_err(|_| LogQueryError::StoreMalformed)?;
        let run = interrupted_run::entry(&runs, &id, true)?;
        let rel = base.join("runs").join(&id);
        result.record(rel.clone(), &run, uid, gid, 0o700, None)?;
        let lease = interrupted_run::entry(&run, "active.lock", false)?;
        unix_fs::flock(&lease, FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| LogQueryError::MaintenanceBusy)?;
        result.record(rel.join("active.lock"), &lease, uid, gid, 0o600, Some(&[]))?;
        result._leases.push(lease);
        let mut manifest = interrupted_run::entry(&run, "run.json", false)?;
        let mut bytes = Vec::new();
        (&mut manifest)
            .take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| LogQueryError::Unavailable)?;
        if bytes.len() > 4096 {
            return Err(LogQueryError::StoreMalformed);
        }
        let metadata: RunLogMetadata =
            serde_json::from_slice(&bytes).map_err(|_| LogQueryError::StoreMalformed)?;
        metadata
            .validate()
            .map_err(|_| LogQueryError::StoreMalformed)?;
        if metadata.run_id != id || metadata.complete || metadata.finished_at_epoch_ms.is_some() {
            return Err(LogQueryError::StoreMalformed);
        }
        result.record(
            rel.join("run.json"),
            &manifest,
            uid,
            gid,
            0o600,
            Some(&bytes),
        )?;
        result.manifests.push(ReviewedRunManifest {
            metadata,
            original: String::from_utf8(bytes).map_err(|_| LogQueryError::StoreMalformed)?,
        });
        let directories = interrupted_run::empty_directories(&run, uid, gid)?
            .ok_or(LogQueryError::StoreMalformed)?;
        for dir in directories {
            result.record(rel.join(dir.relative), &dir.file, uid, gid, 0o700, None)?;
        }
    }
    Ok(result)
}
