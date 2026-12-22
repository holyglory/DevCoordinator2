//! A preservation proof, never cleanup, for a terminal run's Linux .NET IPC.
//! Linux runtime names bind PID and /proc start ticks; legacy default sockets
//! can end exactly at sockaddr_un's 107-byte pathname boundary.
//! https://learn.microsoft.com/dotnet/core/diagnostics/diagnostic-port
use super::*;
use crate::test_state::{PLAN_FILE, REPORT_FILE, SUMMARY_FILE, TestRunStore};
use devcoordinator2_api::results::{TestStatus, TestSummary};
use devcoordinator2_executor_protocol::{ExecutionPlan, ExecutionReport, RunStatus};
use rustix::fs::{self as unix, AtFlags, Dir, FileType, Mode, OFlags, Stat};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;

mod expired;
mod inspect;
pub(crate) use inspect::dump_current_namespace;

const SCRATCH: &str = ".devcoordinator/test/current/scratch";
const MAX_IPC: usize = 4096;
const STATE_LIMIT: u64 = 2 * 1024 * 1024;
type Snapshot = [i128; 11];

pub(super) fn snapshot(m: &Stat) -> Snapshot {
    [
        m.st_dev as i128,
        m.st_ino as i128,
        m.st_mode as i128,
        m.st_uid as i128,
        m.st_gid as i128,
        m.st_nlink as i128,
        m.st_size as i128,
        m.st_mtime as i128,
        m.st_mtime_nsec as i128,
        m.st_ctime as i128,
        m.st_ctime_nsec as i128,
    ]
}

#[derive(Clone, Eq, PartialEq, Serialize)]
pub(super) struct Entry {
    pub name: String,
    pub pid: u32,
    pub ticks: u64,
    pub metadata: Snapshot,
}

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
    run_identity: String,
    run_manifest_sha256: String,
    run_lease_identity: Snapshot,
    entries: Vec<Entry>,
}

pub(super) struct LiveObservation {
    evidence: Evidence,
    // O_PATH pins prevent an inode from being recycled during the proof.
    _pins: Vec<File>,
}

fn fail() -> ProtocolError {
    blocked("terminal test runtime IPC ownership or state cannot be proven")
}

pub(super) fn read_regular(
    directory: &File,
    name: &str,
    owner: (u32, u32),
) -> Result<Vec<u8>, ProtocolError> {
    let file = File::from(
        unix::openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| fail())?,
    );
    let before = unix::fstat(&file).map_err(|_| fail())?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile
        || before.st_size < 1
        || before.st_size as u64 > STATE_LIMIT
        || (before.st_uid, before.st_gid) != owner
        || before.st_nlink != 1
    {
        return Err(fail());
    }
    let mut bytes = Vec::new();
    (&file)
        .take(STATE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| fail())?;
    if bytes.len() as u64 > STATE_LIMIT
        || snapshot(&before) != snapshot(&unix::fstat(&file).map_err(|_| fail())?)
    {
        return Err(fail());
    }
    Ok(bytes)
}

fn names(directory: &File) -> Result<BTreeMap<String, Stat>, ProtocolError> {
    let mut result = BTreeMap::new();
    let mut visited = 0usize;
    for row in Dir::read_from(directory).map_err(|_| fail())? {
        let row = row.map_err(|_| fail())?;
        let raw = row.file_name().to_bytes();
        if matches!(raw, b"." | b"..") {
            continue;
        }
        visited += 1;
        if visited > 65_536 {
            return Err(fail());
        }
        let stat = unix::statat(directory, row.file_name(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| fail())?;
        if matches!(
            FileType::from_raw_mode(stat.st_mode),
            FileType::Fifo | FileType::Socket
        ) {
            let name = std::str::from_utf8(raw).map_err(|_| fail())?.to_owned();
            result.insert(name, stat);
        }
    }
    Ok(result)
}

fn decimal(value: &str) -> Result<u64, ProtocolError> {
    let number = value.parse::<u64>().map_err(|_| fail())?;
    if number == 0 || number.to_string() != value {
        return Err(fail());
    }
    Ok(number)
}

fn utc(value: &str) -> Result<i128, ProtocolError> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(|time| time.unix_timestamp_nanos() / 1_000_000)
        .map_err(|_| fail())
}

fn evidence(source: &Path, preparing: bool) -> Result<Option<LiveObservation>, ProtocolError> {
    let scratch_path = source.join(SCRATCH);
    if crate::storage::fs::absent(&scratch_path)? {
        return Ok(None);
    }
    let scratch = crate::storage::fs::open_directory(&scratch_path)?;
    let specials = names(&scratch)?;
    if specials.is_empty() {
        return Ok(None);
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
    // New requests also require a consistent controller/executor interval.
    // Existing v6 receipts still compare their original evidence encoding.
    if (preparing && !crate::test_state::terminal_report::matches(&plan, &summary, &report))
        || summary != current_summary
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
        || Path::new(&plan.current_dir) != original_root.join(".devcoordinator/test/current")
        || Path::new(&plan.log_dir)
            != original_root
                .join(".devcoordinator/test/logs/runs")
                .join(&summary.run_id)
    {
        return Err(fail());
    }
    let log_path = source
        .join(".devcoordinator/test/logs/runs")
        .join(&summary.run_id);
    let run = crate::storage::fs::open_directory(&log_path)?;
    match unix::statat(&run, "finalization.pending", AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => {}
        Ok(_) => return Err(blocked("terminal run log finalization is still pending")),
        Err(_) => return Err(fail()),
    }
    let run_bytes = read_regular(&run, "run.json", owner)?;
    let run_manifest: devcoordinator2_executor_core::RunLogMetadata =
        serde_json::from_slice(&run_bytes).map_err(|_| fail())?;
    run_manifest.validate().map_err(|_| fail())?;
    if run_manifest.run_id != summary.run_id
        || run_manifest.test != summary.test
        || run_manifest.status != report.status
    {
        return Err(fail());
    }
    let run_lease = File::from(
        unix::openat(
            &run,
            "active.lock",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| fail())?,
    );
    let lease_stat = unix::fstat(&run_lease).map_err(|_| fail())?;
    if FileType::from_raw_mode(lease_stat.st_mode) != FileType::RegularFile
        || lease_stat.st_size != 0
        || (lease_stat.st_uid, lease_stat.st_gid) != owner
        || lease_stat.st_nlink != 1
    {
        return Err(fail());
    }
    // Shared observation leases coexist with the repeated proof but exclude
    // the executor's and retention service's existing exclusive run leases.
    unix::flock(&run_lease, unix::FlockOperation::NonBlockingLockShared)
        .map_err(|_| blocked("terminal run log lease is still active"))?;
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
    let mut pins = vec![run_lease];
    for name in specials
        .keys()
        .filter(|name| name.starts_with("clr-debug-pipe-") && name.ends_with("-in"))
    {
        let body = name
            .strip_prefix("clr-debug-pipe-")
            .unwrap()
            .strip_suffix("-in")
            .unwrap();
        let (pid, ticks) = body.split_once('-').ok_or_else(fail)?;
        let pid = u32::try_from(decimal(pid)?).map_err(|_| fail())?;
        let ticks = decimal(ticks)?;
        let producer = boot * 1000 + i128::from(ticks) * 1000 / i128::from(hz);
        if producer < started - 2000 || producer > finished + 2000 {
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
        let out = format!("clr-debug-pipe-{pid}-{ticks}-out");
        for (entry, kind, mode) in [
            (name.as_str(), FileType::Fifo, 0o700),
            (out.as_str(), FileType::Fifo, 0o700),
            (socket, FileType::Socket, 0o600),
        ] {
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
        run_id: summary.run_id,
        original_root,
        execution_uid: owner.0,
        execution_gid: owner.1,
        current_identity: directory_identity(&source.join(".devcoordinator/test/current"))?,
        scratch_identity: directory_identity(&scratch_path)?,
        summary_sha256: lower_hex(&Sha256::digest(&summary_bytes)),
        plan_sha256: lower_hex(&Sha256::digest(&plan_bytes)),
        report_sha256: lower_hex(&Sha256::digest(&report_bytes)),
        run_identity: directory_identity(&log_path)?,
        run_manifest_sha256: lower_hex(&Sha256::digest(&run_bytes)),
        run_lease_identity: snapshot(&lease_stat),
        entries,
    };
    Ok(Some(LiveObservation {
        evidence: data,
        _pins: pins,
    }))
}

pub(super) fn prepare(source: &Path) -> Result<Option<terminal_lineage::Origin>, ProtocolError> {
    let path = source.join(SCRATCH);
    // This only selects the additional profile. An ordinary file or symlink
    // in this metadata path keeps the original walk and its original guards;
    // never follow it or add a refusal for a checkout with no proven IPC.
    let Ok(directory) = crate::storage::fs::open_directory(&path) else {
        return Ok(None);
    };
    let rows = names(&directory)?;
    if rows.is_empty()
        || rows.keys().any(|name| {
            !name.starts_with("clr-debug-pipe-") && !name.starts_with("dotnet-diagnostic-")
        })
    {
        return Ok(None);
    }
    // The admission transaction proves the source is the original plan path
    // or an exact successor. This observation alone grants no permission.
    evidence(source, true)?
        .map(|live| live.origin())
        .transpose()
}

impl LiveObservation {
    fn origin(&self) -> Result<terminal_lineage::Origin, ProtocolError> {
        let mut digest = Sha256::new();
        self.bind(&mut digest)?;
        Ok(terminal_lineage::Origin {
            run_id: self.evidence.run_id.clone(),
            original_root: self.evidence.original_root.clone(),
            plan_sha256: self.evidence.plan_sha256.clone(),
            evidence_sha256: lower_hex(&digest.finalize()),
        })
    }

    pub(super) fn capture(
        source: &Path,
        deadline: std::time::Instant,
    ) -> Result<Self, ProtocolError> {
        let observed = evidence(source, false)?.ok_or_else(fail)?;
        inspect::ensure(source, &observed.evidence.entries, deadline)?;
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
        digest.update(b"\0terminal-governed-runtime-ipc\0");
        digest.update(serde_json::to_vec(&self.evidence).map_err(|_| fail())?);
        Ok(())
    }
    pub(super) fn unchanged(
        &self,
        source: &Path,
        deadline: std::time::Instant,
    ) -> Result<(), ProtocolError> {
        let next = Self::capture(source, deadline)?;
        if self.evidence != next.evidence {
            return Err(blocked(
                "terminal runtime IPC or retained run changed during relocation proof",
            ));
        }
        Ok(())
    }
}

pub(super) enum Observation {
    Live(Box<LiveObservation>),
    Expired(Box<expired::Observation>),
}
impl Observation {
    pub(super) fn capture(
        source: &Path,
        deadline: std::time::Instant,
        expected: Option<&terminal_lineage::Origin>,
    ) -> Result<Self, ProtocolError> {
        let live = LiveObservation::capture(source, deadline)?;
        if let Some(expected) = expected
            && live.origin()? != *expected
        {
            return Err(blocked(
                "the terminal run or its IPC proof changed during relocation",
            ));
        }
        Ok(Self::Live(Box::new(live)))
    }
    pub(super) fn capture_retained(
        source: &Path,
        proof: &crate::storage::evidence::expired_run::Proof,
        deadline: std::time::Instant,
        idle_fifos: bool,
    ) -> Result<Self, ProtocolError> {
        Ok(Self::Expired(Box::new(expired::Observation::capture(
            source, proof, deadline, idle_fifos,
        )?)))
    }
    pub(super) fn allows(&self, path: &Path, metadata: &Stat) -> bool {
        match self {
            Self::Live(v) => v.allows(path, metadata),
            Self::Expired(v) => v.allows(path, metadata),
        }
    }
    pub(super) fn bind(&self, digest: &mut Sha256) -> Result<(), ProtocolError> {
        match self {
            Self::Live(v) => v.bind(digest),
            Self::Expired(v) => v.bind(digest),
        }
    }
    pub(super) fn unchanged(
        &self,
        source: &Path,
        deadline: std::time::Instant,
    ) -> Result<(), ProtocolError> {
        match self {
            Self::Live(v) => v.unchanged(source, deadline),
            Self::Expired(_) => Err(fail()),
        }
    }
    pub(super) fn unchanged_retained(
        &self,
        source: &Path,
        proof: &crate::storage::evidence::expired_run::Proof,
        deadline: std::time::Instant,
    ) -> Result<(), ProtocolError> {
        match self {
            Self::Expired(v) => v.unchanged(source, proof, deadline),
            Self::Live(_) => Err(fail()),
        }
    }
}

pub(super) fn retained_run_candidate(source: &Path) -> Result<Option<String>, ProtocolError> {
    expired::candidate(source)
}

pub(super) fn assert_retained_run_absent(source: &Path, run: &str) -> Result<(), ProtocolError> {
    expired::assert_absent(source, run)
}
