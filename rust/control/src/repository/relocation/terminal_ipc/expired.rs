//! Version 8: unchanged terminal IPC whose raw run has a native retention receipt.
use super::*;
use std::os::unix::ffi::OsStringExt;

#[derive(Eq, PartialEq, Serialize)]
struct Evidence {
    run_id: String,
    original_root: PathBuf,
    execution_uid: u32,
    execution_gid: u32,
    current_identity: String,
    scratch_identity: String,
    summary_sha256: String,
    plan_sha256: String,
    report_sha256: String,
    retention: crate::storage::evidence::expired_run::Proof,
    absence: AbsenceEvidence,
    absent_diagnostic_paths: Vec<PathBuf>,
    // Omit empty for byte-identical fingerprints of existing v8 receipts.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    diagnostic_directory_paths: BTreeSet<PathBuf>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    idle_fifo_birthtimes: BTreeMap<String, (i64, u32)>,
    entries: Vec<Entry>,
}

struct Absence {
    evidence: AbsenceEvidence,
    _pins: Vec<File>,
}
#[derive(Clone, Eq, PartialEq, Serialize)]
struct AbsenceEvidence {
    existing_parents: Vec<(String, String)>,
    first_missing: String,
    maintenance_lock: Option<Snapshot>,
}
impl Absence {
    fn capture(source: &Path, run: &str) -> Result<Self, ProtocolError> {
        let mut evidence = AbsenceEvidence {
            existing_parents: Vec::new(),
            first_missing: String::new(),
            maintenance_lock: None,
        };
        let mut pins = Vec::new();
        for relative in [
            ".devcoordinator".to_owned(),
            ".devcoordinator/test".into(),
            ".devcoordinator/test/logs".into(),
            ".devcoordinator/test/logs/runs".into(),
            format!(".devcoordinator/test/logs/runs/{run}"),
        ] {
            let path = source.join(&relative);
            if crate::storage::fs::absent(&path)? {
                evidence.first_missing = relative;
                break;
            }
            let directory = crate::storage::fs::open_directory(&path)?;
            evidence
                .existing_parents
                .push((relative.clone(), directory_identity(&path)?));
            if relative == ".devcoordinator/test/logs" {
                let lock = match unix::openat(
                    &directory,
                    "maintenance.lock",
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                    Mode::empty(),
                ) {
                    Ok(v) => File::from(v),
                    Err(_) => {
                        return Err(blocked(
                            "terminal retained log maintenance lock is unavailable",
                        ));
                    }
                };
                let m = unix::fstat(&lock).map_err(|_| fail())?;
                if FileType::from_raw_mode(m.st_mode) != FileType::RegularFile
                    || m.st_size != 0
                    || m.st_nlink != 1
                {
                    return Err(fail());
                }
                unix::flock(&lock, unix::FlockOperation::NonBlockingLockShared)
                    .map_err(|_| blocked("terminal retained log maintenance lease is active"))?;
                evidence.maintenance_lock = Some(snapshot(&m));
                pins.push(lock);
            }
            pins.push(directory);
        }
        if evidence.first_missing.is_empty() {
            return Err(blocked("retired terminal raw run has reappeared"));
        }
        Ok(Self {
            evidence,
            _pins: pins,
        })
    }
}

pub(in crate::repository::relocation) struct Observation {
    evidence: Evidence,
    _pins: Vec<File>,
    _absence: Absence,
    idle_fifos: bool,
}

fn evidence(
    source: &Path,
    proof: &crate::storage::evidence::expired_run::Proof,
    idle_fifos: bool,
) -> Result<Observation, ProtocolError> {
    let scratch_path = source.join(SCRATCH);
    if crate::storage::fs::absent(&scratch_path)? {
        return Err(fail());
    }
    let scratch = crate::storage::fs::open_directory(&scratch_path)?;
    let specials = names(&scratch)?;
    if specials.is_empty() {
        return Err(fail());
    }
    // Ordinary pipes/sockets retain their old refusal, even in test scratch.
    if specials.len() > MAX_IPC
        || specials.keys().any(|name| {
            !name.starts_with("clr-debug-pipe-") && !name.starts_with("dotnet-diagnostic-")
        })
    {
        return Err(fail());
    }
    let store = TestRunStore;
    let current = store
        .open_current(source)
        .map_err(|_| fail())?
        .ok_or_else(fail)?;
    let owner = store.owner(&current).map_err(|_| fail())?;
    if owner.0 == 0 {
        return Err(fail());
    }
    let summary_bytes = read_regular(&current, SUMMARY_FILE, owner)?;
    let plan_bytes = read_regular(&current, PLAN_FILE, owner)?;
    let report_bytes = read_regular(&current, REPORT_FILE, owner)?;
    let summary: TestSummary = serde_json::from_slice(&summary_bytes).map_err(|_| fail())?;
    let current_summary = store
        .read_current_summary(source)
        .map_err(|_| fail())?
        .ok_or_else(fail)?;
    let plan = ExecutionPlan::from_json(&plan_bytes).map_err(|_| fail())?;
    let report = ExecutionReport::from_json(&report_bytes).map_err(|_| fail())?;
    let history = store
        .find_history(source, &summary.run_id)
        .map_err(|_| fail())?
        .ok_or_else(fail)?;
    if summary != current_summary
        || summary.status == TestStatus::Running
        || summary.finished_at.is_none()
        || summary.execution_uid.unwrap_or(summary.caller_uid) != owner.0
        || history.status != summary.status
        || history.supervised_input_id != summary.supervised_input_id
        || !crate::test_state::terminal_report::input_matches(&plan, &summary, &report)
        || history.started_at != summary.started_at
        || history.finished_at != summary.finished_at
        || plan.run_id != summary.run_id
        || plan.test != summary.test
        || report.run_id != summary.run_id
        || report.test != summary.test
        || report.status == RunStatus::Running
        || (summary.status == TestStatus::Passed) != (report.status == RunStatus::Passed)
        || plan.source_digest != report.source_digest
        || plan.config_digest != report.config_digest
    {
        return Err(fail());
    }
    let original_root = PathBuf::from(&plan.worktree_root);
    if !original_root.is_absolute()
        || original_root != proof.original_root
        || summary.run_id != proof.run_id
        || Path::new(&plan.current_dir) != original_root.join(".devcoordinator/test/current")
        || Path::new(&plan.log_dir)
            != original_root
                .join(".devcoordinator/test/logs/runs")
                .join(&summary.run_id)
    {
        return Err(fail());
    }
    let absence = Absence::capture(source, &summary.run_id)?;
    if proof.completed_at_ms
        < utc(summary.finished_at.as_ref().unwrap())?
            .try_into()
            .map_err(|_| fail())?
    {
        return Err(fail());
    }
    let scratch_stat = unix::fstat(&scratch).map_err(|_| fail())?;
    if (scratch_stat.st_uid, scratch_stat.st_gid) != owner {
        return Err(fail());
    }
    let boot = std::fs::read_to_string("/proc/stat")
        .map_err(|_| fail())?
        .lines()
        .find_map(|line| {
            line.strip_prefix("btime ")
                .and_then(|v| v.parse::<i128>().ok())
        })
        .ok_or_else(fail)?;
    // SAFETY: sysconf only reads the fixed kernel clock-tick constant.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return Err(fail());
    }
    let started = utc(&summary.started_at)?;
    let finished = utc(summary.finished_at.as_ref().unwrap())?;
    let mut entries = Vec::new();
    let mut matched = BTreeSet::new();
    let mut pins = Vec::new();
    let mut absent_diagnostic_paths = BTreeSet::new();
    let mut diagnostic_directory_paths = BTreeSet::new();
    let mut idle_fifo_birthtimes = BTreeMap::new();
    if idle_fifos
        && specials
            .values()
            .any(|m| FileType::from_raw_mode(m.st_mode) != FileType::Fifo)
    {
        return Err(fail());
    }
    let mut pairs = BTreeSet::new();
    for name in specials
        .keys()
        .filter_map(|s| s.strip_prefix("clr-debug-pipe-"))
    {
        if let Some(body) = name
            .strip_suffix("-in")
            .or_else(|| idle_fifos.then(|| name.strip_suffix("-out")).flatten())
        {
            pairs.insert(body);
        }
    }
    for body in pairs {
        let (pid, ticks) = body.split_once('-').ok_or_else(fail)?;
        let pid = u32::try_from(decimal(pid)?).map_err(|_| fail())?;
        let ticks = decimal(ticks)?;
        let producer = boot * 1000 + i128::from(ticks) * 1000 / i128::from(hz);
        let before_this_boot = finished < boot * 1000;
        if !(idle_fifos && before_this_boot)
            && (producer < started - 2000 || producer > finished + 2000)
        {
            return Err(fail());
        }
        let full = original_root
            .join(SCRATCH)
            .join(format!("dotnet-diagnostic-{pid}-{ticks}-socket"));
        let full_bytes = full.as_os_str().as_bytes();
        let capped = &full_bytes[..full_bytes.len().min(107)];
        let socket = Path::new(std::ffi::OsStr::from_bytes(capped))
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(fail)?;
        let capped_path = Path::new(std::ffi::OsStr::from_bytes(capped));
        let socket_in_scratch = capped_path.parent() == Some(original_root.join(SCRATCH).as_path());
        let present_socket = socket_in_scratch && specials.contains_key(socket);
        if !present_socket {
            // A closed diagnostic endpoint can leave its debugger FIFO pair.
            // The Linux name can end at one of the directories already held
            // open for this run. Prove that exact directory in that case.
            for absolute in [&full, capped_path] {
                let relative = absolute.strip_prefix(&original_root).map_err(|_| fail())?;
                let pinned_directory = if relative == Path::new(SCRATCH) {
                    Some(&scratch)
                } else if relative == Path::new(".devcoordinator/test/current") {
                    Some(&current)
                } else {
                    None
                };
                if let Some(directory) = pinned_directory {
                    let metadata = directory.metadata().map_err(|_| fail())?;
                    if directory_identity(&source.join(relative))?
                        != open_directory_identity(directory, &metadata)?
                    {
                        return Err(fail());
                    }
                    diagnostic_directory_paths.insert(relative.components().collect());
                    continue;
                }
                if relative.as_os_str().is_empty()
                    || !crate::storage::fs::absent(&source.join(relative))?
                {
                    return Err(blocked(
                        "terminal diagnostic socket name is occupied or unknown",
                    ));
                }
                absent_diagnostic_paths.insert(relative.to_owned());
            }
        }
        let input = format!("clr-debug-pipe-{pid}-{ticks}-in");
        let out = format!("clr-debug-pipe-{pid}-{ticks}-out");
        let mut owned = Vec::new();
        for entry in [&input, &out] {
            if specials.contains_key(entry) {
                owned.push((entry.as_str(), FileType::Fifo, 0o700));
            } else if idle_fifos && crate::storage::fs::absent(&scratch_path.join(entry))? {
                absent_diagnostic_paths.insert(PathBuf::from(SCRATCH).join(entry));
            } else {
                return Err(fail());
            }
        }
        if present_socket {
            owned.push((socket, FileType::Socket, 0o600));
        }
        for (entry, kind, mode) in owned {
            let m = specials.get(entry).ok_or_else(fail)?;
            if !matched.insert(entry.to_owned())
                || FileType::from_raw_mode(m.st_mode) != kind
                || m.st_mode & 0o777 != mode
                || (m.st_uid, m.st_gid) != owner
                || m.st_nlink != 1
                || m.st_dev != scratch_stat.st_dev
                || i128::from(m.st_mtime) * 1000 + i128::from(m.st_mtime_nsec) / 1_000_000
                    > finished + 2000
            {
                return Err(fail());
            }
            let pin = File::from(
                unix::openat(
                    &scratch,
                    entry,
                    OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| fail())?,
            );
            if snapshot(m) != snapshot(&unix::fstat(&pin).map_err(|_| fail())?) {
                return Err(fail());
            }
            if idle_fifos {
                // Inode creation cannot be backdated by restoring mtimes. A
                // historical boot clock and a missing peer are never inferred.
                let extended =
                    unix::statx(&pin, "", unix::AtFlags::EMPTY_PATH, unix::StatxFlags::BTIME)
                        .map_err(|_| fail())?;
                if extended.stx_mask & unix::StatxFlags::BTIME.bits() == 0 {
                    return Err(fail());
                }
                let born = extended.stx_btime;
                let ms = i128::from(born.tv_sec) * 1000 + i128::from(born.tv_nsec) / 1_000_000;
                if ms < started - 2000 || ms > finished + 2000 {
                    return Err(fail());
                }
                idle_fifo_birthtimes.insert(entry.to_owned(), (born.tv_sec, born.tv_nsec));
            }
            entries.push(Entry {
                name: entry.into(),
                pid,
                ticks,
                metadata: snapshot(m),
            });
            pins.push(pin);
        }
    }
    if entries.is_empty() || matched.len() != specials.len() {
        return Err(fail());
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let data = Evidence {
        retention: proof.clone(),
        absence: absence.evidence.clone(),
        run_id: summary.run_id,
        original_root,
        execution_uid: owner.0,
        execution_gid: owner.1,
        current_identity: directory_identity(&source.join(".devcoordinator/test/current"))?,
        scratch_identity: directory_identity(&scratch_path)?,
        summary_sha256: lower_hex(&Sha256::digest(&summary_bytes)),
        plan_sha256: lower_hex(&Sha256::digest(&plan_bytes)),
        report_sha256: lower_hex(&Sha256::digest(&report_bytes)),
        absent_diagnostic_paths: absent_diagnostic_paths.into_iter().collect(),
        diagnostic_directory_paths,
        idle_fifo_birthtimes,
        entries,
    };
    pins.extend([current, scratch]);
    Ok(Observation {
        evidence: data,
        _pins: pins,
        _absence: absence,
        idle_fifos,
    })
}

pub(super) fn candidate(source: &Path) -> Result<Option<String>, ProtocolError> {
    let Ok(scratch) = crate::storage::fs::open_directory(&source.join(SCRATCH)) else {
        return Ok(None);
    };
    let entries = names(&scratch)?;
    if entries.is_empty()
        || entries
            .keys()
            .any(|v| !v.starts_with("clr-debug-pipe-") && !v.starts_with("dotnet-diagnostic-"))
    {
        return Ok(None);
    }
    let summary = TestRunStore
        .read_current_summary(source)
        .map_err(|_| fail())?
        .ok_or_else(fail)?;
    let path = source
        .join(".devcoordinator/test/logs/runs")
        .join(&summary.run_id);
    Ok(crate::storage::fs::absent(&path)?.then_some(summary.run_id))
}

pub(super) fn assert_absent(source: &Path, run: &str) -> Result<(), ProtocolError> {
    let _guard = Absence::capture(source, run)?;
    Ok(())
}
impl Observation {
    pub(super) fn capture(
        source: &Path,
        proof: &crate::storage::evidence::expired_run::Proof,
        deadline: std::time::Instant,
        idle_fifos: bool,
    ) -> Result<Self, ProtocolError> {
        let observed = evidence(source, proof, idle_fifos)?;
        let mut names = observed
            .evidence
            .absent_diagnostic_paths
            .iter()
            .flat_map(|relative| {
                [
                    source.join(relative).into_os_string().into_vec(),
                    observed
                        .evidence
                        .original_root
                        .join(relative)
                        .into_os_string()
                        .into_vec(),
                ]
            })
            .collect::<BTreeSet<_>>();
        // A live listener may retain a name after unlink even when a directory
        // now occupies its former pathname. Check both raw kernel spellings.
        for relative in &observed.evidence.diagnostic_directory_paths {
            for root in [source, &observed.evidence.original_root] {
                let mut name = root.join(relative).into_os_string().into_vec();
                names.insert(name.clone());
                name.push(b'/');
                names.insert(name);
            }
        }
        inspect::ensure_with_missing(source, &observed.evidence.entries, deadline, &names)?;
        Ok(observed)
    }
    pub(super) fn allows(&self, path: &Path, metadata: &Stat) -> bool {
        path.parent() == Some(Path::new(SCRATCH))
            && path
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|name| {
                    self.evidence
                        .entries
                        .iter()
                        .any(|entry| entry.name == name && entry.metadata == snapshot(metadata))
                })
    }
    pub(super) fn bind(&self, digest: &mut Sha256) -> Result<(), ProtocolError> {
        digest.update(b"\0terminal-governed-runtime-retained-ipc-v8\0");
        digest.update(serde_json::to_vec(&self.evidence).map_err(|_| fail())?);
        Ok(())
    }
    pub(super) fn unchanged(
        &self,
        source: &Path,
        proof: &crate::storage::evidence::expired_run::Proof,
        deadline: std::time::Instant,
    ) -> Result<(), ProtocolError> {
        let next = Self::capture(source, proof, deadline, self.idle_fifos)?;
        if self.evidence != next.evidence {
            return Err(blocked(
                "retained terminal run, native IPC or absence proof changed",
            ));
        }
        Ok(())
    }
}
