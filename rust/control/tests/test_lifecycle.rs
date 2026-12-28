use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::ffi::CString;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use devcoordinator2_api::ErrorCode;
use devcoordinator2_api::params::{
    ReconcileTestLogFinalization, RetryTest, StartTest, ValidationTier as ApiValidationTier,
};
use devcoordinator2_api::results::{
    ProofKind as ApiProofKind, StopTest, TestLogFinalizationStatus, TestStarted, TestStatus,
};
use devcoordinator2_control::access::Caller;
use devcoordinator2_control::capacity::{CapacityBroker, HostMemory};
use devcoordinator2_control::config::Config;
use devcoordinator2_control::database::Database;
use devcoordinator2_control::docker::{
    ContainerLogCapture, CreateContainerRequest, DockerControl, DockerError, DockerInvocation,
    DockerOutput, ExactContainerId, LogFollower, RunDetachedRequest,
};
use devcoordinator2_control::platform::{Clock, MonotonicClock, RandomSource};
use devcoordinator2_control::repository::Registry;
use devcoordinator2_control::systemd::{
    PersistentUnitSpec, ProcessState, SystemdControl, SystemdError, TransientUnitSpec, UnitProcess,
};
use devcoordinator2_control::test_command::{TestCommand, TestCommandError};
use devcoordinator2_control::test_lifecycle::{TestLifecycle, TestLifecycleEvent};
use devcoordinator2_control::test_logs::TestLogService;
use devcoordinator2_control::test_state::{REPORT_FILE, TestRunStore, initial_summary};
use devcoordinator2_executor_protocol::{
    ArtifactReceipt, CapacityReport, CheckReport, DiagnosticExit, ExecutionPlan, ExecutionReport,
    LeafStatus, ProofKind, RunStatus, Schema2, ValidationTier,
};
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use tempfile::tempdir;
use time::{OffsetDateTime, macros::datetime};

fn lower_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct FixtureClock;

impl Clock for FixtureClock {
    fn now_utc(&self) -> OffsetDateTime {
        datetime!(2026-09-04 00:00 UTC)
    }
}

struct FixtureMonotonic {
    started: Instant,
    advance: AtomicU64,
}

impl FixtureMonotonic {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            advance: AtomicU64::new(0),
        }
    }
}

impl MonotonicClock for FixtureMonotonic {
    fn seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 100.0 + self.advance.load(Ordering::SeqCst) as f64
    }
}

struct SequenceRandom(AtomicU64);

impl RandomSource for SequenceRandom {
    fn fill(&self, destination: &mut [u8]) -> Result<(), getrandom::Error> {
        let value = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        for (index, byte) in destination.iter_mut().enumerate() {
            *byte = value.wrapping_add(index as u64) as u8;
        }
        Ok(())
    }
}

#[derive(Default)]
struct FixtureCommand {
    edit_while_hashing_receipts: AtomicBool,
    // The test supervisor retains this adapter through terminal publication.
    _lifetime: Option<std::sync::mpsc::Sender<()>>,
}

impl TestCommand for FixtureCommand {
    fn source_digest(
        &self,
        _executor: &Path,
        worktree: &Path,
        uid: u32,
        _gid: u32,
    ) -> Result<String, TestCommandError> {
        // Exercise the same tracked and untracked inputs as the executor.
        // Native root fixtures simulate a different execution account.
        if uid != rustix::process::getuid().as_raw() {
            return Ok("a".repeat(64));
        }
        devcoordinator2_executor_core::source_digest(worktree)
            .map_err(|error| TestCommandError::Command(error.to_string()))
    }

    fn receipts_match(
        &self,
        _executor: &Path,
        worktree: &Path,
        receipts: &[ArtifactReceipt],
        uid: u32,
        _gid: u32,
    ) -> Result<bool, TestCommandError> {
        assert_eq!(uid, rustix::process::getuid().as_raw());
        if self
            .edit_while_hashing_receipts
            .swap(false, Ordering::SeqCst)
        {
            std::fs::write(worktree.join("NOTES.md"), "edited during receipt check").unwrap();
        }
        devcoordinator2_executor_core::receipts_match(worktree, receipts)
            .map_err(|error| TestCommandError::Command(error.to_string()))
    }

    fn executable(&self, _candidate: &Path, _uid: u32, _gid: u32) -> bool {
        true
    }

    fn executor_available(&self, _executor: &Path) -> bool {
        true
    }
}

struct FixtureDocker;

impl DockerControl for FixtureDocker {
    fn invoke(&self, _invocation: DockerInvocation) -> Result<DockerOutput, DockerError> {
        Err(DockerError::InvalidRequest("unexpected Docker call".into()))
    }

    fn spawn_follow_logs(
        &self,
        _container_id: &ExactContainerId,
    ) -> Result<LogFollower, DockerError> {
        Err(DockerError::InvalidRequest("unexpected Docker logs".into()))
    }

    fn list_ids_by_labels(
        &self,
        _labels: &BTreeMap<String, String>,
    ) -> Result<Vec<ExactContainerId>, DockerError> {
        Ok(Vec::new())
    }
}

type RemovalGate = Arc<(Mutex<(bool, bool)>, Condvar)>;

// These contention tests wait for actual Linux inotify close events.
#[cfg(target_os = "linux")]
struct FixtureFileEvents {
    file: std::fs::File,
    close_mask: u32,
    directory: bool,
}

#[cfg(target_os = "linux")]
impl FixtureFileEvents {
    fn watch_closes(path: &Path, directory: bool) -> Self {
        // SAFETY: the returned descriptor is checked and transferred exactly
        // once into File; the CString remains live throughout add_watch.
        let descriptor = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        assert!(
            descriptor >= 0,
            "cannot create fixture event watch: {}",
            io::Error::last_os_error()
        );
        let file = unsafe { std::fs::File::from_raw_fd(descriptor) };
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        let close_mask = if directory {
            libc::IN_CLOSE_NOWRITE
        } else {
            libc::IN_CLOSE_WRITE
        };
        let watch = unsafe { libc::inotify_add_watch(file.as_raw_fd(), name.as_ptr(), close_mask) };
        assert!(
            watch >= 0,
            "cannot watch fixture progress: {}",
            io::Error::last_os_error()
        );
        Self {
            file,
            close_mask,
            directory,
        }
    }

    fn wait_for_closes(&mut self, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut observed = 0;
        let mut buffer = [0_u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "fixture did not observe {expected} descriptor closes"
            );
            let mut descriptor = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll receives one valid descriptor and a bounded timeout.
            let ready = unsafe {
                libc::poll(
                    &mut descriptor,
                    1,
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
                )
            };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            assert!(ready > 0, "fixture progress event deadline elapsed");
            let size = match self.file.read(&mut buffer) {
                Ok(size) => size,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => panic!("cannot read fixture progress event: {error}"),
            };
            let mut offset = 0;
            while offset + std::mem::size_of::<libc::inotify_event>() <= size {
                // SAFETY: a complete POD event header is present; the byte
                // buffer need not have the native struct's alignment.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                let next = offset + std::mem::size_of::<libc::inotify_event>() + event.len as usize;
                assert!(
                    next <= size && event.mask & libc::IN_Q_OVERFLOW == 0,
                    "fixture progress events were lost"
                );
                if event.len == 0
                    && event.mask & self.close_mask != 0
                    && (event.mask & libc::IN_ISDIR != 0) == self.directory
                {
                    observed += 1;
                }
                offset = next;
            }
            if observed >= expected {
                return;
            }
        }
    }
}

struct FinalizationClock {
    armed: AtomicBool,
    gate: RemovalGate,
}

impl Clock for FinalizationClock {
    fn now_utc(&self) -> OffsetDateTime {
        if self.armed.swap(false, Ordering::SeqCst) {
            let mut state = self.gate.0.lock().unwrap();
            state.0 = true;
            self.gate.1.notify_all();
            drop(self.gate.1.wait_while(state, |state| !state.1).unwrap());
        }
        datetime!(2026-09-04 00:00 UTC)
    }
}

struct PostgresDocker {
    disk: bool,
    usage_unavailable: bool,
    readiness_timeout: bool,
    samples: AtomicU64,
    removed: AtomicU64,
    provisioned: AtomicU64,
    present: AtomicBool,
    labels: Mutex<BTreeMap<String, String>>,
    image_labels: Mutex<BTreeMap<String, String>>,
    name: Mutex<String>,
    fail_remove: AtomicBool,
    timeout_after_remove: AtomicBool,
    reused_name: AtomicBool,
    exited: AtomicBool,
    container_exit_code: AtomicI32,
    oom_killed: AtomicBool,
    diagnostic_logs: Mutex<String>,
    fail_capture: AtomicBool,
    captured: AtomicU64,
    removal_gate: Mutex<Option<RemovalGate>>,
    creation_gate: Mutex<Option<RemovalGate>>,
}

impl PostgresDocker {
    fn new() -> Self {
        Self {
            disk: false,
            usage_unavailable: false,
            readiness_timeout: false,
            samples: AtomicU64::new(0),
            removed: AtomicU64::new(0),
            provisioned: AtomicU64::new(0),
            present: AtomicBool::new(false),
            labels: Mutex::new(BTreeMap::new()),
            image_labels: Mutex::new(BTreeMap::new()),
            name: Mutex::new(String::new()),
            fail_remove: AtomicBool::new(false),
            timeout_after_remove: AtomicBool::new(false),
            reused_name: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            container_exit_code: AtomicI32::new(0),
            oom_killed: AtomicBool::new(false),
            diagnostic_logs: Mutex::new(String::new()),
            fail_capture: AtomicBool::new(false),
            captured: AtomicU64::new(0),
            removal_gate: Mutex::new(None),
            creation_gate: Mutex::new(None),
        }
    }

    fn observed_labels(&self) -> BTreeMap<String, String> {
        let mut labels = self.image_labels.lock().unwrap().clone();
        labels.extend(self.labels.lock().unwrap().clone());
        labels
    }

    fn exit_unexpectedly(&self, oom_killed: bool, logs: &str) {
        self.oom_killed.store(oom_killed, Ordering::SeqCst);
        self.exited.store(true, Ordering::SeqCst);
        self.container_exit_code.store(1, Ordering::SeqCst);
        *self.diagnostic_logs.lock().unwrap() = logs.into();
    }
}

impl DockerControl for PostgresDocker {
    fn create_container(
        &self,
        request: &CreateContainerRequest,
    ) -> Result<ExactContainerId, DockerError> {
        if let Some(gate) = self.creation_gate.lock().unwrap().clone() {
            let mut state = gate.0.lock().unwrap();
            state.0 = true;
            gate.1.notify_all();
            drop(gate.1.wait_while(state, |state| !state.1).unwrap());
        }
        *self.labels.lock().unwrap() = devcoordinator2_control::docker::managed_labels(
            &request.label_context,
            &BTreeMap::new(),
        )
        .unwrap();
        *self.name.lock().unwrap() = request.name.clone();
        self.exited.store(false, Ordering::SeqCst);
        self.oom_killed.store(false, Ordering::SeqCst);
        self.diagnostic_logs.lock().unwrap().clear();
        self.provisioned.fetch_add(1, Ordering::SeqCst);
        self.present.store(true, Ordering::SeqCst);
        ExactContainerId::parse("d".repeat(64))
    }
    fn invoke(&self, invocation: DockerInvocation) -> Result<DockerOutput, DockerError> {
        let args = invocation
            .args()
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        let mut output = DockerOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        match args.as_slice() {
            [
                "exec",
                id,
                "df",
                "-Pk",
                "/var/lib/postgresql/data",
                "/dev/shm",
            ] => {
                assert_eq!(*id, "d".repeat(64));
                let capacity = if self.disk { 4_194_304 } else { 1_048_576 };
                output.stdout = format!(
                    "Filesystem 1024-blocks Used Available Capacity Mounted on\nfixture {capacity} 512 {} 1% /var/lib/postgresql\nshm 65536 64 65472 1% /dev/shm\n",
                    capacity - 512
                );
            }
            ["exec", id, "du", "-sk", "/var/lib/postgresql/data"] => {
                assert_eq!(*id, "d".repeat(64));
                let used = if self.samples.fetch_add(1, Ordering::SeqCst) == 0 {
                    384
                } else {
                    256
                };
                output.stdout = format!("{used}\t/var/lib/postgresql/data\n");
            }
            ["logs", id] => {
                assert_eq!(*id, "d".repeat(64));
                if self.readiness_timeout {
                    // Exercise the real private log sink with only fixture data.
                    return devcoordinator2_control::docker::DockerCli::new("/bin/echo")
                        .invoke(invocation);
                }
                output.stderr = self.diagnostic_logs.lock().unwrap().clone();
                return Ok(output);
            }
            _ => return Err(DockerError::InvalidRequest("unexpected Docker call".into())),
        }
        if self.usage_unavailable {
            output.exit_code = 1;
            output.stderr = "never-forward".into();
        }
        Ok(output)
    }

    fn spawn_follow_logs(
        &self,
        _container_id: &ExactContainerId,
    ) -> Result<LogFollower, DockerError> {
        Err(DockerError::InvalidRequest(
            "high-level readiness fixture expected".into(),
        ))
    }

    fn available(&self) -> bool {
        true
    }

    fn ensure_digest_image(&self, _image: &str) -> Result<(), DockerError> {
        Ok(())
    }

    fn ensure_image(&self, image: &str) -> Result<(), DockerError> {
        assert_eq!(image, "postgres:18");
        Ok(())
    }

    fn run_detached(&self, request: &RunDetachedRequest) -> Result<ExactContainerId, DockerError> {
        assert_eq!(
            request.env_names,
            [
                "POSTGRES_USER",
                "POSTGRES_PASSWORD",
                "POSTGRES_DB",
                "PGDATA"
            ]
        );
        assert_eq!(request.env_values["PGDATA"], "/var/lib/postgresql/data");
        assert_eq!(request.publish, ["127.0.0.1::5432"]);
        assert_eq!(
            request.parallel_postgres,
            self.disk
                && request
                    .command
                    .last()
                    .is_some_and(|cmd| cmd == "max_connections=512")
        );
        if self.disk {
            assert!(request.tmpfs.is_empty());
        } else {
            assert_eq!(
                request.tmpfs,
                ["/var/lib/postgresql/data:rw,size=1g,mode=0700"]
            );
        }
        assert_eq!(request.label_context.purpose, "test");
        assert_eq!(request.label_context.data_class, "disposable");
        *self.labels.lock().unwrap() = devcoordinator2_control::docker::managed_labels(
            &request.label_context,
            &BTreeMap::new(),
        )
        .unwrap();
        *self.name.lock().unwrap() = request.name.clone();
        self.exited.store(false, Ordering::SeqCst);
        self.oom_killed.store(false, Ordering::SeqCst);
        self.diagnostic_logs.lock().unwrap().clear();
        self.provisioned.fetch_add(1, Ordering::SeqCst);
        self.present.store(true, Ordering::SeqCst);
        ExactContainerId::parse("d".repeat(64))
    }

    fn published_host_port(
        &self,
        _container_id: &ExactContainerId,
        _container_port: &str,
    ) -> Result<u16, DockerError> {
        Ok(45_432)
    }

    fn wait_postgres_ready(
        &self,
        _container_id: &ExactContainerId,
        user: &str,
        database: &str,
        _timeout: Duration,
    ) -> Result<(), DockerError> {
        assert_eq!((user, database), ("app", "app_test"));
        if self.readiness_timeout {
            return Err(DockerError::Timeout {
                operation: "postgres readiness".into(),
            });
        }
        Ok(())
    }

    fn wait_postgres_ready_cancellable(
        &self,
        container: &ExactContainerId,
        user: &str,
        database: &str,
        timeout: Duration,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> Result<(), DockerError> {
        assert!(
            !cancellation
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        );
        self.wait_postgres_ready(container, user, database, timeout)
    }

    fn list_ids_by_labels(
        &self,
        labels: &BTreeMap<String, String>,
    ) -> Result<Vec<ExactContainerId>, DockerError> {
        let actual = self.observed_labels();
        if self.present.load(Ordering::SeqCst)
            && labels
                .iter()
                .all(|(key, value)| actual.get(key) == Some(value))
        {
            return Ok(vec![ExactContainerId::parse("d".repeat(64)).unwrap()]);
        }
        Ok(Vec::new())
    }

    fn container_present(&self, _container_id: &ExactContainerId) -> Result<bool, DockerError> {
        Ok(self.present.load(Ordering::SeqCst))
    }

    fn container_name_present(&self, name: &str) -> Result<bool, DockerError> {
        Ok(
            (self.present.load(Ordering::SeqCst) && self.name.lock().unwrap().as_str() == name)
                || self.reused_name.load(Ordering::SeqCst),
        )
    }

    fn inspect(&self, container_id: &ExactContainerId) -> Result<serde_json::Value, DockerError> {
        if !self.present.load(Ordering::SeqCst) {
            return Err(DockerError::Command("No such container".into()));
        }
        let exited = self.exited.load(Ordering::SeqCst);
        let status = if exited { "exited" } else { "running" };
        let exit_code = if exited {
            self.container_exit_code.load(Ordering::SeqCst)
        } else {
            0
        };
        Ok(serde_json::json!({
            "Id": container_id.as_str(), "Name": format!("/{}", self.name.lock().unwrap()),
            "Config": {"Image":"postgres:18", "Labels": self.observed_labels()},
            "State": {"Status":status, "ExitCode":exit_code, "OOMKilled":self.oom_killed.load(Ordering::SeqCst)}
        }))
    }

    fn container_log_capture(
        &self,
        _container_id: &ExactContainerId,
        _tail_lines: u16,
    ) -> Result<ContainerLogCapture, DockerError> {
        self.captured.fetch_add(1, Ordering::SeqCst);
        if self.fail_capture.load(Ordering::SeqCst) {
            return Err(DockerError::Timeout {
                operation: "logs".into(),
            });
        }
        Ok(ContainerLogCapture {
            text: self.diagnostic_logs.lock().unwrap().clone(),
            truncated: false,
        })
    }

    fn remove_container(
        &self,
        _container_id: &ExactContainerId,
        delete_volumes: bool,
    ) -> Result<(), DockerError> {
        assert!(delete_volumes);
        self.removed.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = self.removal_gate.lock().unwrap().clone() {
            let mut state = gate.0.lock().unwrap();
            state.0 = true;
            gate.1.notify_all();
            drop(gate.1.wait_while(state, |state| !state.1).unwrap());
        }
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err(DockerError::Command(
                "permission denied during fixture removal".into(),
            ));
        }
        self.present.store(false, Ordering::SeqCst);
        if self.timeout_after_remove.swap(false, Ordering::SeqCst) {
            return Err(DockerError::Timeout {
                operation: "rm".into(),
            });
        }
        Ok(())
    }
}

struct FixtureProcessState {
    done: bool,
    exit: i32,
    uid: u32,
}

type SharedFixtureProcess = Arc<(Mutex<FixtureProcessState>, Condvar)>;

struct FixtureProcess {
    state: SharedFixtureProcess,
    exit_after_poll: bool,
    stdout: Option<Box<dyn Read + Send>>,
    stderr: Option<Box<dyn Read + Send>>,
}

struct ErrorReader {
    _lifetime: Option<std::sync::mpsc::Sender<()>>,
}

impl Read for ErrorReader {
    fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("fixture capture failure"))
    }
}

impl UnitProcess for FixtureProcess {
    fn id(&self) -> u32 {
        500
    }

    fn take_stdout(&mut self) -> Option<Box<dyn Read + Send>> {
        self.stdout.take()
    }

    fn take_stderr(&mut self) -> Option<Box<dyn Read + Send>> {
        self.stderr.take()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let mut state = self.state.0.lock().unwrap();
        if std::mem::take(&mut self.exit_after_poll) {
            // The very same launcher finishes just after our stale sample.
            state.done = true;
            self.state.1.notify_all();
            return Ok(None);
        }
        Ok(state.done.then(|| ExitStatus::from_raw(state.exit << 8)))
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let state = self.state.0.lock().unwrap();
        let state = self.state.1.wait_while(state, |state| !state.done).unwrap();
        Ok(ExitStatus::from_raw(state.exit << 8))
    }
}

struct FixtureSystemd {
    executor_pid: u32,
    runs: Mutex<HashMap<String, SharedFixtureProcess>>,
    next_exit: AtomicI32,
    starts: AtomicU64,
    stops: AtomicU64,
    fail_spawn: AtomicBool,
    fail_capture: AtomicBool,
    mismatch_uid: AtomicBool,
    probe: launch_observation::Probe,
    memory: Mutex<HashMap<String, String>>,
    fail_stop: AtomicBool,
    timed_out: AtomicBool,
    report_inactive: AtomicBool,
    finalization_gate: Mutex<Option<RemovalGate>>,
    recovery_gate: Mutex<Option<RemovalGate>>,
}

impl FixtureSystemd {
    fn new() -> Self {
        Self {
            executor_pid: 500,
            runs: Mutex::new(HashMap::new()),
            next_exit: AtomicI32::new(0),
            starts: AtomicU64::new(0),
            stops: AtomicU64::new(0),
            fail_spawn: AtomicBool::new(false),
            fail_capture: AtomicBool::new(false),
            mismatch_uid: AtomicBool::new(false),
            probe: Default::default(),
            memory: Mutex::new(HashMap::new()),
            fail_stop: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            report_inactive: AtomicBool::new(false),
            finalization_gate: Mutex::new(None),
            recovery_gate: Mutex::new(None),
        }
    }

    fn finish(&self, unit: &str) {
        let state = self.runs.lock().unwrap().get(unit).cloned().unwrap();
        let mut current = state.0.lock().unwrap();
        current.done = true;
        drop(current);
        state.1.notify_all();
    }

    fn seed_unit(&self, unit: &str, uid: u32) {
        self.runs.lock().unwrap().insert(
            unit.into(),
            Arc::new((
                Mutex::new(FixtureProcessState {
                    done: false,
                    exit: 1,
                    uid,
                }),
                Condvar::new(),
            )),
        );
    }

    fn write_report(specification: &TransientUnitSpec, exit: i32) {
        let plan_path = PathBuf::from(&specification.command[2]);
        let plan = ExecutionPlan::from_json(&std::fs::read(plan_path).unwrap()).unwrap();
        if plan.supervised_input.is_some() {
            // These tests run the real executor and persist its actual report.
            return;
        }
        let passed = exit == 0;
        let leaf = if passed {
            LeafStatus::Passed
        } else {
            LeafStatus::Failed
        };
        let selected_status = if passed { "passed" } else { "failed" };
        let mut counts = BTreeMap::new();
        for name in [
            "pending",
            "running",
            "reused",
            "passed",
            "failed",
            "timed_out",
            "invalidated",
            "not_meaningful",
            "cancelled",
            "unsafe",
        ] {
            counts.insert(
                name.into(),
                if name == selected_status {
                    plan.checks.len() as u32
                } else {
                    0
                },
            );
        }
        let checks = plan
            .checks
            .iter()
            .map(|check| CheckReport {
                phase_durations: Vec::new(),
                resource_waiting: false,
                display_name: check.display_name.clone(),
                execution: None,
                name: check.name.clone(),
                tier: check.tier,
                role: check.role,
                phase: check.phase,
                fingerprint: check.fingerprint.clone(),
                cache_inputs: Vec::new(),
                consumed_artifacts: Vec::new(),
                status: leaf,
                failed_diagnostics: 0,
                started_at: Some("2026-09-04T00:00:00Z".into()),
                finished_at: Some("2026-09-04T00:00:01Z".into()),
                duration_seconds: Some(1.0),
                exit: DiagnosticExit {
                    code: Some(exit),
                    signal: None,
                },
                artifacts: Vec::new(),
                retained_artifacts: Vec::new(),
                streams: Vec::new(),
                case_count: 0,
                cases: Vec::new(),
                cases_truncated: false,
            })
            .collect();
        let current_dir = plan.current_dir.clone();
        let report = ExecutionReport {
            supervised_input: None,
            schema: Schema2,
            run_id: plan.run_id,
            test: plan.test,
            requested_tier: plan.requested_tier,
            readiness_eligible: plan.readiness_eligible,
            proof: plan.proof,
            selection: plan.selection,
            origin_run_id: plan.origin_run_id,
            status: if passed {
                RunStatus::Passed
            } else {
                RunStatus::Failed
            },
            started_at: "2026-09-04T00:00:00Z".into(),
            finished_at: Some("2026-09-04T00:00:01Z".into()),
            duration_seconds: 1.0,
            source_digest: plan.source_digest,
            config_digest: plan.config_digest,
            source_changed: false,
            capacity: CapacityReport::default(),
            counts,
            failed_diagnostics: 0,
            checks,
            phase_durations: Vec::new(),
            failure_index: Vec::new(),
            failure_index_truncated: false,
        };
        std::fs::write(
            Path::new(&current_dir).join(REPORT_FILE),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
    }
}

impl SystemdControl for FixtureSystemd {
    fn spawn_transient(
        &self,
        specification: &TransientUnitSpec,
    ) -> Result<Box<dyn UnitProcess>, SystemdError> {
        if self.fail_spawn.load(Ordering::SeqCst) {
            return Err(SystemdError::Operation("fixture spawn failure".into()));
        }
        let exit = self.next_exit.swap(0, Ordering::SeqCst);
        Self::write_report(specification, exit);
        let state = Arc::new((
            Mutex::new(FixtureProcessState {
                done: false,
                exit,
                uid: specification.uid,
            }),
            Condvar::new(),
        ));
        self.runs
            .lock()
            .unwrap()
            .insert(specification.unit.clone(), Arc::clone(&state));
        self.starts.fetch_add(1, Ordering::SeqCst);
        let mut process = FixtureProcess {
            state,
            exit_after_poll: false,
            stdout: Some(if self.fail_capture.load(Ordering::SeqCst) {
                Box::new(ErrorReader { _lifetime: None }) as Box<dyn Read + Send>
            } else {
                Box::new(Cursor::new(b"wrapper out\n".to_vec())) as Box<dyn Read + Send>
            }),
            stderr: Some(Box::new(Cursor::new(b"wrapper err\n".to_vec()))),
        };
        self.probe.configure(&mut process, specification);
        Ok(Box::new(process))
    }

    fn start_persistent(&self, _specification: &PersistentUnitSpec) -> Result<(), SystemdError> {
        Err(SystemdError::Operation("unexpected persistent unit".into()))
    }

    fn process_state(&self, unit: &str) -> Result<ProcessState, SystemdError> {
        let state = self.runs.lock().unwrap().get(unit).cloned();
        let running = state
            .as_ref()
            .is_some_and(|state| !state.0.lock().unwrap().done);
        Ok(ProcessState {
            state: if running { "running" } else { "stopped" }.into(),
            active_state: if running { "active" } else { "inactive" }.into(),
            sub_state: "fixture".into(),
            result: if running { "" } else { "success" }.into(),
            main_pid: u32::from(running) * self.executor_pid,
            restarts: 0,
            cgroup: "/fixture".into(),
        })
    }

    fn show_unit(
        &self,
        unit: &str,
        properties: &[&str],
    ) -> Result<Vec<(String, String)>, SystemdError> {
        if properties == ["Result", "ExecMainStatus"]
            && let Some(gate) = self.finalization_gate.lock().unwrap().clone()
        {
            let mut state = gate.0.lock().unwrap();
            state.0 = true;
            gate.1.notify_all();
            drop(gate.1.wait_while(state, |state| !state.1).unwrap());
        }
        let state = self.runs.lock().unwrap().get(unit).cloned();
        let (running, exit) = state.as_ref().map_or((false, 0), |state| {
            let state = state.0.lock().unwrap();
            (!state.done, state.exit)
        });
        if let Some(snapshot) = self.delayed_observation(unit, properties, running)? {
            return Ok(snapshot);
        }
        let running = running && !self.report_inactive.load(Ordering::SeqCst);
        Ok(properties
            .iter()
            .map(|name| {
                let value = match *name {
                    "ActiveState" if running => "active".into(),
                    "ActiveState" => "inactive".into(),
                    "MainPID" if running => self.executor_pid.to_string(),
                    "MainPID" => "0".into(),
                    "ExecMainStatus" => exit.to_string(),
                    "Result" if running => String::new(),
                    "Result" if self.timed_out.load(Ordering::SeqCst) => "timeout".into(),
                    "Result" if exit != 0 => "exit-code".into(),
                    "Result" => "success".into(),
                    "MemoryCurrent" => self
                        .memory
                        .lock()
                        .unwrap()
                        .get(unit)
                        .cloned()
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                ((*name).into(), value)
            })
            .collect())
    }

    fn list_matching_units(&self, pattern: &str) -> Result<Vec<String>, SystemdError> {
        let units = self
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(unit, state)| {
                let matches = pattern
                    .split_once('*')
                    .map_or(unit.as_str() == pattern, |(prefix, suffix)| {
                        unit.starts_with(prefix) && unit.ends_with(suffix)
                    });
                matches && !state.0.lock().unwrap().done
            })
            .map(|(unit, _)| unit.clone())
            .collect();
        let recovery_gate = self.recovery_gate.lock().unwrap().take();
        if let Some(gate) = recovery_gate {
            let mut state = gate.0.lock().unwrap();
            state.0 = true;
            gate.1.notify_all();
            assert!(
                !gate
                    .1
                    .wait_timeout_while(state, Duration::from_secs(10), |state| !state.1)
                    .unwrap()
                    .1
                    .timed_out()
            );
        }
        Ok(units)
    }

    fn stop_unit(&self, unit: &str) -> Result<(), SystemdError> {
        if self.fail_stop.load(Ordering::SeqCst) {
            return Err(SystemdError::Operation("fixture stop unavailable".into()));
        }
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.probe.stopped();
        if let Some(state) = self.runs.lock().unwrap().get(unit).cloned() {
            let mut current = state.0.lock().unwrap();
            // Stopping a collected unit cannot change its launcher's
            // already observed exit status.
            if current.done {
                return Ok(());
            }
            current.done = true;
            current.exit = 1;
            drop(current);
            state.1.notify_all();
        }
        Ok(())
    }

    fn reset_failed(&self, _unit: &str) -> Result<(), SystemdError> {
        Ok(())
    }

    fn control_group_path(&self, _unit: &str) -> Result<Option<PathBuf>, SystemdError> {
        Ok(None)
    }

    fn cgroup_memory_current(&self, cgroup: &Path) -> Option<u64> {
        self.memory
            .lock()
            .unwrap()
            .get(cgroup.file_name()?.to_str()?)?
            .parse()
            .ok()
    }

    fn prove_cgroup_empty(&self, _cgroup: Option<&Path>, _deadline: Duration) -> bool {
        true
    }

    fn process_uids(&self, pid: u32) -> Option<[u32; 4]> {
        if self.probe.unreadable_owner() {
            return None;
        }
        self.runs.lock().unwrap().values().find_map(|state| {
            let state = state.0.lock().unwrap();
            (!state.done && pid == self.executor_pid).then_some(
                [if self.mismatch_uid.load(Ordering::SeqCst) {
                    state.uid.saturating_add(1)
                } else {
                    state.uid
                }; 4],
            )
        })
    }
}

struct LifecycleWorld {
    capacity: CapacityBroker,
    config: Config,
    containers: devcoordinator2_control::test_containers::TestContainerService,
    worktree: PathBuf,
    lifecycle: TestLifecycle,
    systemd: Arc<FixtureSystemd>,
    command: Arc<FixtureCommand>,
    events: Arc<Mutex<Vec<TestLifecycleEvent>>>,
    events_changed: Arc<Condvar>,
    caller: Caller,
    monotonic: Arc<FixtureMonotonic>,
    // Fields drop in declaration order. The test owns the last database
    // guard until detached supervisors have released their lifecycle.
    _settlement: FixtureSettlement,
    database: Database,
    _temporary: tempfile::TempDir,
}

struct FixtureSettlement {
    systemd: Arc<FixtureSystemd>,
    released: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Drop for FixtureSettlement {
    fn drop(&mut self) {
        // Only simulated processes are reachable here. A failed assertion
        // may have left one waiting for its fixture completion signal.
        let runs = self
            .systemd
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for process in runs.values() {
            let mut state = process
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.done {
                state.done = true;
                state.exit = 1;
                process.1.notify_all();
            }
        }
        drop(runs);
        // No value is sent. Disconnection means every handle dropped. Keep
        // the original panic and its diagnostic output if teardown times out.
        let release = self
            .released
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recv_timeout(Duration::from_secs(10));
        if !matches!(
            release,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ) {
            if std::thread::panicking() {
                let _ = writeln!(
                    std::io::stderr(),
                    "test supervisor teardown timed out during failure"
                );
            } else {
                panic!("test supervisor did not release its lifecycle fixture");
            }
        }
    }
}

fn execute_admitted_database_setup(
    capacity: &CapacityBroker,
    started: &TestStarted,
    worktree: &Path,
) {
    assert!(with_admitted_database(
        capacity,
        started,
        worktree,
        None,
        |(_, ok)| ok
    ));
}

fn with_admitted_database<T>(
    capacity: &CapacityBroker,
    started: &TestStarted,
    worktree: &Path,
    before_cleanup: Option<&dyn Fn()>,
    inspect: impl FnOnce((String, bool)) -> T,
) -> T {
    use devcoordinator2_executor_core::{PermitProvider, PermitRequest, UnixPermitProvider};
    use devcoordinator2_executor_protocol::CheckPhase;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let plan = ExecutionPlan::from_json(
        &std::fs::read(worktree.join(".devcoordinator/test/current/check-plan.json")).unwrap(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (shutdown, server, result) = runtime.block_on(async {
        let (shutdown, receive) = tokio::sync::watch::channel(false);
        let (ready, ready_wait) = tokio::sync::oneshot::channel();
        let broker = capacity.clone();
        let server =
            tokio::spawn(async move { broker.serve_with_readiness(receive, Some(ready)).await });
        tokio::time::timeout(Duration::from_secs(5), ready_wait)
            .await
            .unwrap()
            .unwrap();
        let provider = UnixPermitProvider::new(capacity.socket_path().to_owned()).unwrap();
        let run = async |phase: CheckPhase| {
            let node = plan
                .checks
                .iter()
                .find(|check| check.phase == phase)
                .unwrap();
            let permit = provider
                .acquire(PermitRequest {
                    run_id: started.run_id.clone(),
                    leaf_id: node.name.clone(),
                })
                .await
                .unwrap();
            let mut stream = tokio::net::UnixStream::connect(capacity.socket_path())
                .await
                .unwrap();
            let mut payload = serde_json::to_vec(&serde_json::json!({
                "schema": 1,
                "action": "fixture",
                "run_id": started.run_id,
                "leaf_id": node.name,
            }))
            .unwrap();
            payload.push(b'\n');
            stream.write_all(&payload).await.unwrap();
            let mut response = String::new();
            BufReader::new(stream)
                .read_line(&mut response)
                .await
                .unwrap();
            let result: serde_json::Value = serde_json::from_str(&response).unwrap();
            drop(permit);
            (node.name.clone(), result["ok"].as_bool().unwrap())
        };
        let mut result = run(CheckPhase::Setup).await;
        if let Some(before_cleanup) = before_cleanup {
            assert!(result.1);
            before_cleanup();
            result = run(CheckPhase::Cleanup).await;
        }
        (shutdown, server, result)
    });
    // Shutdown permanently stops the broker. Keep it serving admission until
    // the test has also exercised any replacement of the original run.
    let result = inspect(result);
    shutdown.send(true).unwrap();
    runtime.block_on(server).unwrap().unwrap();
    result
}

fn private_database_observation(worktree: &Path, cleanup: &str) -> serde_json::Value {
    let path = worktree
        .join(".devcoordinator/test/current/scratch")
        .join(cleanup)
        .join("native.log");
    let log = std::fs::read_to_string(path).unwrap();
    let mut entries = log
        .lines()
        .filter_map(|line| line.strip_prefix("postgres_observation "));
    let entry = serde_json::from_str(entries.next().unwrap()).unwrap();
    assert!(entries.next().is_none());
    entry
}

impl LifecycleWorld {
    fn registration_counts(&self) -> [i64; 4] {
        self.database.read(|connection| {
            Ok(connection.query_row(
                "SELECT (SELECT count(*) FROM repositories),(SELECT count(*) FROM worktrees),(SELECT count(*) FROM repository_native_identities),(SELECT count(*) FROM worktree_native_identities)",
                [],
                |row| Ok([row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?]),
            )?)
        }).unwrap()
    }

    fn new() -> Self {
        Self::with_docker(Arc::new(FixtureDocker))
    }

    fn with_docker(docker: Arc<dyn DockerControl>) -> Self {
        Self::with_docker_clock(docker, Arc::new(FixtureClock))
    }

    fn with_docker_clock(docker: Arc<dyn DockerControl>, clock: Arc<dyn Clock>) -> Self {
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        Self::with_docker_clock_as(docker, clock, uid, gid)
    }

    fn with_docker_clock_as(
        docker: Arc<dyn DockerControl>,
        clock: Arc<dyn Clock>,
        uid: u32,
        gid: u32,
    ) -> Self {
        Self::with_executor(docker, clock, uid, gid, None)
    }

    fn with_executor(
        docker: Arc<dyn DockerControl>,
        clock: Arc<dyn Clock>,
        uid: u32,
        gid: u32,
        executor: Option<PathBuf>,
    ) -> Self {
        use std::os::unix::fs::PermissionsExt;

        assert_ne!(uid, 0, "lifecycle fixture requires non-root caller");
        let temporary = tempdir().unwrap();
        let worktree = temporary.path().join("repository");
        std::fs::create_dir(&worktree).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/git")
                .args(["init", "--quiet"])
                .current_dir(&worktree)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", "/nonexistent")
                .status()
                .unwrap()
                .success()
        );
        if rustix::process::getuid().as_raw() == 0 {
            std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(0o711))
                .unwrap();
            assert!(
                std::process::Command::new("/usr/bin/chown")
                    .args(["-R", &format!("{uid}:{gid}")])
                    .arg(&worktree)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(
            worktree.join(".devcoordinator.toml"),
            r#"
schema=2
[test.all]
[[test.all.check]]
name="unit"
tier="release"
command=["true"]
"#,
        )
        .unwrap();
        let state = temporary.path().join("state");
        let runtime = temporary.path().join("runtime");
        std::fs::create_dir(&state).unwrap();
        std::fs::create_dir(&runtime).unwrap();
        let database = Database::open(state.join("authority.sqlite3")).unwrap();
        let config = Config {
            socket_path: runtime.join("daemon.sock"),
            sandbox_bridge_dir: std::path::PathBuf::from("/tmp/devcoordinator2-bridge"),
            state_dir: state,
            unit_prefix: "devcoordinator2-test".into(),
            slice_name: "devcoordinator2-tests.slice".into(),
            client_group: "clients".into(),
            port_range: (40000, 40100),
            base_domain: "example.test".into(),
            edge_uid: None,
            admin_emails: Vec::new(),
            telegram_token_file: None,
            telegram_api: "https://api.telegram.org".into(),
            bugs_dir: temporary.path().join("bugs"),
            compose_env_allowlist_file: None,
            compose_env_authorizations: HashSet::new(),
            codex_usage_sources_file: None,
            codex_usage_sources: Vec::new(),
        };
        let registry = Registry::new(database.clone());
        let capacity =
            CapacityBroker::new(database.clone(), config.capacity_socket_path()).unwrap();
        let logs = TestLogService::new(database.clone(), registry.clone());
        let mut manager = FixtureSystemd::new();
        if executor.is_some() {
            manager.executor_pid = std::process::id();
        }
        let systemd = Arc::new(manager);
        let (lifetime, released) = std::sync::mpsc::channel();
        let command = Arc::new(FixtureCommand {
            _lifetime: Some(lifetime),
            ..Default::default()
        });
        let monotonic = Arc::new(FixtureMonotonic::new());
        let containers = devcoordinator2_control::test_containers::TestContainerService::new(
            &config,
            database.clone(),
            docker.clone(),
            Arc::new(FixtureClock),
        );
        let lifecycle = TestLifecycle::with_adapters(
            config.clone(),
            database.clone(),
            registry,
            capacity.clone(),
            logs,
            systemd.clone(),
            docker,
            command.clone(),
            TestRunStore,
            clock,
            monotonic.clone(),
            Arc::new(SequenceRandom(AtomicU64::new(0))),
            executor.unwrap_or_else(|| PathBuf::from("/fixture/devcoordinator2-executor")),
        )
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let events_changed = Arc::new(Condvar::new());
        let changed = Arc::clone(&events_changed);
        lifecycle.set_event_sink(Arc::new(move |event| {
            captured.lock().unwrap().push(event);
            changed.notify_all();
        }));
        let caller = Caller {
            via_edge: false,
            pid: 1,
            uid,
            gid,
            client_kind: devcoordinator2_api::ClientKind::Codex,
            model: None,
            effort: None,
            client_session: Some("fixture".into()),
            work: None,
            identity: None,
        };
        Self {
            capacity,
            config,
            database,
            containers,
            _temporary: temporary,
            _settlement: FixtureSettlement {
                systemd: systemd.clone(),
                released: Mutex::new(released),
            },
            worktree,
            lifecycle,
            systemd,
            command,
            events,
            events_changed,
            caller,
            monotonic,
        }
    }

    fn start(&self) -> TestStarted {
        self.try_start().unwrap()
    }

    fn try_start(&self) -> Result<TestStarted, devcoordinator2_api::ProtocolError> {
        self.start_or_replace(None)
    }

    fn replace(&self, active: &TestStarted) -> TestStarted {
        self.start_or_replace(Some(active.run_id.clone())).unwrap()
    }

    fn start_or_replace(
        &self,
        replace_run_id: Option<String>,
    ) -> Result<TestStarted, devcoordinator2_api::ProtocolError> {
        self.lifecycle.start(
            StartTest {
                timed_checks: Vec::new(),
                supervised_check: None,
                targets: Vec::new(),
                cases: Default::default(),
                path: self.worktree.to_string_lossy().into_owned(),
                test: Some("all".into()),
                checks: Vec::new(),
                tier: ApiValidationTier::Release,
                mode: if replace_run_id.is_some() {
                    devcoordinator2_api::params::StartMode::Replace
                } else {
                    devcoordinator2_api::params::StartMode::Attach
                },
                replace_run_id,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
            },
            &self.caller,
        )
    }

    fn start_other(&self) -> (PathBuf, TestStarted) {
        self.start_named("other-repository")
    }

    fn start_named(&self, name: &str) -> (PathBuf, TestStarted) {
        let path = self._temporary.path().join(name);
        std::fs::create_dir(&path).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&path)
                .status()
                .unwrap()
                .success()
        );
        std::fs::copy(
            self.worktree.join(".devcoordinator.toml"),
            path.join(".devcoordinator.toml"),
        )
        .unwrap();
        let started = self
            .lifecycle
            .start(
                StartTest {
                    timed_checks: Vec::new(),
                    supervised_check: None,
                    targets: Vec::new(),
                    cases: Default::default(),
                    path: path.to_string_lossy().into_owned(),
                    test: Some("all".into()),
                    checks: Vec::new(),
                    tier: ApiValidationTier::Release,
                    mode: devcoordinator2_api::params::StartMode::Attach,
                    replace_run_id: None,
                    expected_worktree_id: None,
                    wait_for_slot: true,
                    deadline_at: None,
                },
                &self.caller,
            )
            .unwrap();
        (path, started)
    }

    fn wait_status(&self, expected: TestStatus) -> devcoordinator2_api::results::TestSummary {
        self.wait_status_at(&self.worktree, expected)
    }

    fn wait_status_at(
        &self,
        path: &Path,
        expected: TestStatus,
    ) -> devcoordinator2_api::results::TestSummary {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let observed = self.events.lock().unwrap().len();
            let status = self
                .lifecycle
                .status(path.to_str().unwrap(), &self.caller)
                .unwrap();
            if status.status == expected {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "status did not become {expected:?}"
            );
            let events = self.events.lock().unwrap();
            if events.len() == observed {
                let _ = self
                    .events_changed
                    .wait_timeout(events, deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
            }
        }
    }
}

#[test]
fn composed_targets_preserve_names_case_closure_and_identified_run_ownership() {
    use devcoordinator2_executor_protocol::CheckPhase;
    let world = LifecycleWorld::new();
    let mut config = String::from("schema=2\n");
    for target in ["alpha", "beta"] {
        config.push_str(&format!(
            r#"
[test.{target}]
[[test.{target}.check]]
name="setup"
tier="development"
phase="setup"
command=["true"]
[[test.{target}.check]]
name="cases"
tier="development"
phase="case"
requires=["setup"]
case_command=["true"]
cases=[{{id="first",args=[]}},{{id="second",args=[]}}]
[[test.{target}.check]]
name="cleanup"
tier="release"
phase="cleanup"
after=["cases"]
command=["true"]
"#
        ));
    }
    std::fs::write(world.worktree.join(".devcoordinator.toml"), config).unwrap();
    let request = StartTest {
        timed_checks: Vec::new(),
        supervised_check: None,
        path: world.worktree.to_string_lossy().into_owned(),
        test: None,
        targets: vec!["beta".into(), "alpha".into()],
        checks: Vec::new(),
        cases: BTreeMap::new(),
        tier: ApiValidationTier::Development,
        mode: devcoordinator2_api::params::StartMode::Attach,
        replace_run_id: None,
        expected_worktree_id: None,
        wait_for_slot: true,
        deadline_at: None,
    };
    let first = world
        .lifecycle
        .start(request.clone(), &world.caller)
        .unwrap();
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
    assert_eq!(first.targets, vec!["alpha", "beta"]);
    let mut reversed = request.clone();
    reversed.targets.reverse();
    let same = world.lifecycle.start(reversed, &world.caller).unwrap();
    assert!(same.attached);
    assert_eq!(same.run_id, first.run_id);
    world.assert_held_by(
        world.start_selection(serde_json::json!({"targets":["alpha"],"tier":"development"})),
        &first,
    );
    let read_plan = || {
        ExecutionPlan::from_json(
            &std::fs::read(
                world
                    .worktree
                    .join(".devcoordinator/test/current/check-plan.json"),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let composed = read_plan();
    assert_eq!(composed.checks.len(), 6);
    assert_eq!(
        composed
            .checks
            .iter()
            .map(|check| &check.name)
            .collect::<HashSet<_>>()
            .len(),
        6
    );
    assert!(
        composed
            .checks
            .iter()
            .any(|check| check.display_name.as_deref() == Some("alpha / cases"))
    );

    let mut focused = request.clone();
    focused.mode = devcoordinator2_api::params::StartMode::Replace;
    focused.replace_run_id = Some(first.run_id.clone());
    focused
        .cases
        .insert("alpha/cases".into(), vec!["second".into()]);
    let second = world.lifecycle.start(focused, &world.caller).unwrap();
    assert_eq!(
        second.superseded_run_id.as_deref(),
        Some(first.run_id.as_str())
    );
    let selected = read_plan();
    assert_eq!(selected.checks.len(), 3);
    assert!(selected.checks.iter().all(|check| {
        check
            .display_name
            .as_deref()
            .unwrap()
            .starts_with("alpha / ")
    }));
    assert_eq!(
        selected
            .checks
            .iter()
            .filter(|check| check.phase == CheckPhase::Cleanup)
            .count(),
        1
    );
    assert_eq!(
        selected.case_selection.values().next().unwrap(),
        &vec!["second".to_owned()]
    );
    assert_eq!(second.case_selection, selected.case_selection);
    let case = |id| {
        world.start_selection(serde_json::json!({
            "targets":["alpha","beta"],"tier":"development","cases":{"alpha/cases":[id]}
        }))
    };
    let same = case("second").unwrap();
    assert!(same.attached);
    assert_eq!(same.run_id, second.run_id);
    world.assert_held_by(case("first"), &second);

    let mut invalid = request;
    invalid
        .cases
        .insert("alpha/cases".into(), vec!["missing".into()]);
    assert_eq!(
        world
            .lifecycle
            .start(invalid, &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap()
            .run_id,
        second.run_id
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
    world.systemd.finish(&second.unit);
    let summary = world.wait_status(TestStatus::Passed);
    assert_eq!(summary.targets, vec!["alpha", "beta"]);
    assert_eq!(summary.case_selection, selected.case_selection);
}

#[test]
fn public_run_history_uses_exact_registration_without_edge_git_access() {
    let world = LifecycleWorld::new();
    let (finished, completion) = std::sync::mpsc::channel();
    world
        .lifecycle
        .set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
            if event.kind == "test.finished" {
                let _ = finished.send(());
            }
        }));
    let started = world.start();
    world.systemd.finish(&started.unit);
    completion.recv_timeout(Duration::from_secs(10)).unwrap();
    let current = world.wait_status(TestStatus::Passed);
    let public = Caller {
        via_edge: false,
        uid: 999,
        gid: 999,
        client_kind: devcoordinator2_api::ClientKind::Edge,
        identity: Some("administrator@example.test".into()),
        ..world.caller.clone()
    };
    let query = |path: &Path| devcoordinator2_api::params::TestHistory {
        path: path.to_string_lossy().into_owned(),
        before: None,
        limit: 20,
    };
    std::fs::rename(
        world.worktree.join(".git"),
        world._temporary.path().join("unavailable-git"),
    )
    .unwrap();
    let history = world
        .lifecycle
        .history(query(&world.worktree), &public)
        .expect("registered history must not run Git as the edge account");
    assert_eq!(history.runs.len(), 1);
    assert_eq!(history.runs[0].run_id, current.run_id);
    assert_eq!(history.runs[0].test, current.test);
    assert_eq!(history.runs[0].status, TestStatus::Passed);
    let alias = world._temporary.path().join("repository-alias");
    std::os::unix::fs::symlink(&world.worktree, &alias).unwrap();
    let unregistered = LifecycleWorld::new();
    for path in [
        world.worktree.join("nested"),
        world.worktree.join("."),
        alias,
        unregistered.worktree.clone(),
    ] {
        let error = world
            .lifecycle
            .history(query(&path), &public)
            .expect_err("public history requires an exact registered worktree");
        assert_eq!(error.code, ErrorCode::RepositoryNotFound);
        assert!(!error.message.contains(path.to_str().unwrap()));
        assert!(error.detail.is_empty());
    }
    assert_eq!(
        world
            .lifecycle
            .history(query(Path::new("relative")), &public)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    assert!(
        world
            .lifecycle
            .history(query(&world.worktree), &world.caller)
            .is_err()
    );
}

#[test]
fn current_run_pages_bound_large_reports_and_keep_every_worktree_discoverable() {
    let world = LifecycleWorld::new();
    let schema = devcoordinator2_api::operation_schema("test.list").unwrap();
    let bounds = &schema["inputSchema"]["properties"]["limit"];
    for limit in [1, 50] {
        world
            .lifecycle
            .list_current_page(devcoordinator2_api::params::TestList {
                limit: Some(limit),
                ..Default::default()
            })
            .expect("published page boundary is accepted by the handler");
    }
    for limit in [0, 51, u16::MAX] {
        assert_eq!(
            world
                .lifecycle
                .list_current_page(devcoordinator2_api::params::TestList {
                    limit: Some(limit),
                    ..Default::default()
                })
                .unwrap_err()
                .code,
            ErrorCode::ParamsInvalid
        );
    }
    assert_eq!(bounds["minimum"], 1, "schema must match the handler");
    assert_eq!(bounds["maximum"], 50, "schema must match the handler");
    let first = world.start();
    world.systemd.finish(&first.unit);
    let mut summary = world.wait_status(TestStatus::Passed);
    let mut check = summary.checks.as_ref().unwrap()[0].clone();
    check.cases = (0..32)
        .map(|index| devcoordinator2_api::results::CaseProjection {
            admission: None,
            phases: Vec::new(),
            execution: None,
            id: format!("case-{index}-{}", "x".repeat(96)),
            status: devcoordinator2_api::results::LeafStatus::Passed,
            exit: devcoordinator2_api::results::DiagnosticExit {
                code: Some(0),
                signal: None,
            },
            duration_ms: 1,
            streams: Vec::new(),
        })
        .collect();
    check.case_count = 32;
    summary.checks = Some(
        (0..64)
            .map(|index| {
                let mut check = check.clone();
                check.name = format!("check-{index}");
                check
            })
            .collect(),
    );
    summary
        .check_summary
        .as_mut()
        .unwrap()
        .insert("passed".into(), 64);
    let full = serde_json::to_vec(&summary).unwrap();
    assert!(full.len() > 256 * 1024 && full.len() < 2 * 1024 * 1024);
    std::fs::write(
        world
            .worktree
            .join(".devcoordinator/test/current/summary.json"),
        full,
    )
    .unwrap();
    let (other, second) = world.start_named("other-page");
    world.systemd.finish(&second.unit);
    world.wait_status_at(&other, TestStatus::Passed);
    for name in ["sparse-page-a", "sparse-page-b", "sparse-page-c"] {
        let (path, started) = world.start_named(name);
        world.systemd.finish(&started.unit);
        world.wait_status_at(&path, TestStatus::Passed);
    }
    let complete = world.lifecycle.list_current().unwrap();
    let sparse = complete.runs[1..complete.runs.len() - 1]
        .iter()
        .find(|row| row.worktree_path != world.worktree.to_string_lossy())
        .unwrap();
    std::fs::remove_file(
        Path::new(&sparse.worktree_path).join(".devcoordinator/test/current/summary.json"),
    )
    .unwrap();
    let mut cursor = None;
    let mut seen = std::collections::BTreeSet::new();
    let mut saw_sparse_continuation = false;
    loop {
        let page = world
            .lifecycle
            .list_current_page(devcoordinator2_api::params::TestList {
                repository_id: None,
                after_worktree_id: cursor,
                worktree_id: None,
                limit: Some(1),
            })
            .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() < 200 * 1024);
        if page.runs.is_empty() && page.next_worktree_id.is_some() {
            saw_sparse_continuation = true;
            assert_eq!(page.next_worktree_id.as_ref(), Some(&sparse.worktree_id));
        }
        for row in &page.runs {
            assert!(seen.insert(row.worktree_id.clone()));
            if row.worktree_path == world.worktree.to_str().unwrap() {
                assert_eq!(row.summary.checks.as_ref().unwrap().len(), 8);
                assert_eq!(row.summary.checks_truncated, Some(true));
                assert!(row.summary.checks.as_ref().unwrap()[0].cases.is_empty());
            }
        }
        cursor = page.next_worktree_id;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 4);
    assert!(
        saw_sparse_continuation,
        "empty pages still advance the scanned worktree cursor"
    );
    for expected in &complete.runs {
        let page = world
            .lifecycle
            .list_current_page(devcoordinator2_api::params::TestList {
                repository_id: Some(expected.repository_id.clone()),
                after_worktree_id: None,
                worktree_id: None,
                limit: Some(1),
            })
            .unwrap();
        assert!(page.next_worktree_id.is_none());
        if expected.worktree_id == sparse.worktree_id {
            assert!(page.runs.is_empty());
        } else {
            assert_eq!(page.runs.len(), 1);
            assert_eq!(page.runs[0].worktree_id, expected.worktree_id);
            assert_eq!(page.runs[0].repository_id, expected.repository_id);
        }
    }
    let selected = &complete.runs[0];
    let exact = |repository_id: &str, worktree_id: &str| {
        world
            .lifecycle
            .list_current_page(devcoordinator2_api::params::TestList {
                repository_id: Some(repository_id.to_owned()),
                worktree_id: Some(worktree_id.to_owned()),
                limit: Some(1),
                ..Default::default()
            })
            .unwrap()
    };
    // A selected worktree may follow many registrations without a current run.
    // A normal limit-one page would stop before the selected worktree.
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at)
            SELECT '000-'||i,$1,$2||'/absent-'||i,'t','t' FROM generate_series(1,1000) i",
            devcoordinator2_control::database::params![selected.repository_id,world._temporary.path().to_string_lossy().to_string()])?;
        Ok(())
    }).unwrap();
    let picked = exact(&selected.repository_id, &selected.worktree_id);
    assert_eq!(picked.runs.len(), 1);
    assert_eq!(picked.runs[0].worktree_id, selected.worktree_id);
    assert_eq!(picked.runs[0].summary.run_id, selected.summary.run_id);
    assert!(picked.next_worktree_id.is_none());
    for absent in [
        exact(&selected.repository_id, &sparse.worktree_id),
        exact(&sparse.repository_id, &sparse.worktree_id),
        exact(&selected.repository_id, "000-1"),
        exact(&selected.repository_id, "unknown"),
    ] {
        assert!(absent.runs.is_empty() && absent.next_worktree_id.is_none());
    }
    for (repository, tree, after) in [
        (None, "tree".to_string(), None),
        (Some("repo"), String::new(), None),
        (Some("repo"), "t".repeat(129), None),
        (Some("repo"), "t\0invalid".to_string(), None),
        (Some("repo"), "tree".to_string(), Some("after")),
    ] {
        let invalid = devcoordinator2_api::params::TestList {
            repository_id: repository.map(str::to_string),
            worktree_id: Some(tree),
            after_worktree_id: after.map(str::to_string),
            limit: None,
        };
        assert_eq!(
            world.lifecycle.list_current_page(invalid).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }
    for invalid in [String::new(), "r".repeat(129), "r\0invalid".into()] {
        assert_eq!(
            world
                .lifecycle
                .list_current_page(devcoordinator2_api::params::TestList {
                    repository_id: Some(invalid),
                    ..Default::default()
                })
                .unwrap_err()
                .code,
            ErrorCode::ParamsInvalid
        );
    }
    let details = world
        .lifecycle
        .status(world.worktree.to_str().unwrap(), &world.caller)
        .unwrap();
    assert_eq!(details.checks.as_ref().unwrap().len(), 64);
    assert!(serde_json::to_vec(&details).unwrap().len() < 160 * 1024);
    assert!(
        details
            .checks
            .as_ref()
            .unwrap()
            .iter()
            .all(|check| check.cases_truncated)
    );
}

#[test]
fn current_run_list_skips_worktrees_with_replaced_state_paths() {
    let world = LifecycleWorld::new();
    let first = world.start();
    world.systemd.finish(&first.unit);
    world.wait_status(TestStatus::Passed);
    let (other, second) = world.start_named("other-list-entry");
    world.systemd.finish(&second.unit);
    world.wait_status_at(&other, TestStatus::Passed);

    // The registration can outlive a checkout or one of its state ancestors.
    // A read-only global list must skip that stale record and still return the
    // healthy worktree instead of surfacing test_log_unavailable.
    let state_root = world.worktree.join(".devcoordinator");
    std::fs::remove_dir_all(&state_root).unwrap();
    std::fs::write(&state_root, "stale scratch entry").unwrap();

    let page = world
        .lifecycle
        .list_current_page(devcoordinator2_api::params::TestList {
            repository_id: None,
            after_worktree_id: None,
            worktree_id: None,
            limit: Some(50),
        })
        .expect("one stale worktree must not fail the global list");
    assert!(
        page.runs
            .iter()
            .all(|run| run.worktree_path != world.worktree)
    );
    assert!(page.runs.iter().any(|run| {
        run.worktree_path == other.to_string_lossy() && run.summary.status == TestStatus::Passed
    }));
}

#[test]
fn finished_runs_explain_missing_invalid_mismatched_and_incomplete_reports() {
    use devcoordinator2_api::results::{RunTerminationReason, TestReportIssue};
    use devcoordinator2_executor_protocol::STORAGE_EXHAUSTED_EXIT;
    for (issue, exit) in [
        (TestReportIssue::Missing, 0),
        (TestReportIssue::Invalid, 0),
        (TestReportIssue::IdentityMismatch, 0),
        (TestReportIssue::Incomplete, 0),
        (TestReportIssue::Incomplete, STORAGE_EXHAUSTED_EXIT),
    ] {
        let world = LifecycleWorld::new();
        world.systemd.next_exit.store(exit, Ordering::SeqCst);
        let started = world.start();
        let path = world
            .worktree
            .join(".devcoordinator/test/current")
            .join(REPORT_FILE);
        match issue {
            TestReportIssue::Missing => std::fs::remove_file(&path).unwrap(),
            TestReportIssue::Invalid => std::fs::write(&path, b"{invalid private report}").unwrap(),
            _ => {
                let mut report =
                    ExecutionReport::from_json(&std::fs::read(&path).unwrap()).unwrap();
                if issue == TestReportIssue::IdentityMismatch {
                    report.run_id = "unrelated-run".into();
                } else {
                    report.status = RunStatus::Running;
                    report.finished_at = None;
                    report.checks[0].status = LeafStatus::Running;
                    report.checks[0].finished_at = None;
                    report.checks[0].duration_seconds = None;
                    report.checks[0].exit = DiagnosticExit {
                        code: None,
                        signal: None,
                    };
                    report.counts.insert("passed".into(), 0);
                    report.counts.insert("failed".into(), 0);
                    report.counts.insert("running".into(), 1);
                }
                report.validate().unwrap();
                std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
            }
        }
        let retained = std::fs::read(&path).ok();
        world.systemd.finish(&started.unit);
        let summary = world.wait_status(TestStatus::Failed);
        assert_eq!(summary.report_issue, Some(issue));
        assert_eq!(
            summary.termination_reason,
            (exit == STORAGE_EXHAUSTED_EXIT).then_some(RunTerminationReason::StorageExhausted)
        );
        assert_eq!(std::fs::read(&path).ok(), retained);
        assert!(!summary.readiness_eligible);
        assert!(
            !serde_json::to_string(&summary)
                .unwrap()
                .contains("private report")
        );
        if issue == TestReportIssue::Incomplete {
            if exit == STORAGE_EXHAUSTED_EXIT {
                let history = TestRunStore.read_history(&world.worktree).unwrap();
                assert_eq!(
                    history.last().unwrap().termination_reason,
                    summary.termination_reason
                );
            }
            assert_eq!(
                summary.checks.as_ref().unwrap()[0].status,
                devcoordinator2_api::results::LeafStatus::Cancelled
            );
            assert_eq!(summary.check_summary.as_ref().unwrap()["running"], 0);
        }
    }
}

#[test]
fn interrupted_executor_retains_a_retry_receipt_without_rewriting_its_report() {
    for timed_out in [true, false] {
        let world = LifecycleWorld::new();
        let started = world.start();
        let path = world
            .worktree
            .join(".devcoordinator/test/current")
            .join(REPORT_FILE);
        let mut report = ExecutionReport::from_json(&std::fs::read(&path).unwrap()).unwrap();
        report.status = RunStatus::Running;
        report.finished_at = None;
        report.checks[0].status = LeafStatus::Running;
        report.checks[0].finished_at = None;
        report.checks[0].exit = DiagnosticExit {
            code: None,
            signal: None,
        };
        report.counts.insert("passed".into(), 0);
        report.counts.insert("running".into(), 1);
        report.validate().unwrap();
        let raw = serde_json::to_vec(&report).unwrap();
        std::fs::write(&path, &raw).unwrap();
        if timed_out {
            world.systemd.timed_out.store(true, Ordering::SeqCst);
            world.systemd.finish(&started.unit);
            world.wait_status(TestStatus::TimedOut);
        } else {
            world
                .lifecycle
                .stop(
                    world.worktree.to_str().unwrap(),
                    Some("fixture cancellation".into()),
                    &world.caller,
                )
                .unwrap();
            world.wait_status(TestStatus::Cancelled);
        }
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        world.systemd.timed_out.store(false, Ordering::SeqCst);
        let retry = world
            .lifecycle
            .retry(
                RetryTest {
                    supervised_check: None,
                    mode: devcoordinator2_api::params::StartMode::Attach,
                    replace_run_id: None,
                    expected_worktree_id: None,
                    wait_for_slot: true,
                    deadline_at: None,
                    path: world.worktree.display().to_string(),
                    test: Some("all".into()),
                    run_id: started.run_id,
                    check: "unit".into(),
                },
                &world.caller,
            )
            .expect("a stopped executor retains diagnostic retry evidence");
        assert_eq!(retry.proof, ApiProofKind::Retry);
        world.systemd.finish(&retry.unit);
        let completed = world.wait_status(TestStatus::Passed);
        assert_eq!(completed.proof, ApiProofKind::Retry);
        assert!(!completed.readiness_eligible);
    }
}

#[test]
#[ignore = "requires root process visibility and an explicit non-root PostgreSQL fixture identity"]
fn retire_old_terminal_current_scratch_keeps_source_younger_and_replaced_files() {
    use devcoordinator2_api::params::{
        AgedCurrentScratchFile, RetireAgedCurrentScratch, ScratchDirectoryIdentity,
    };
    use devcoordinator2_api::results::AgedCurrentScratchStatus as Status;
    use devcoordinator2_executor_core::RunLogLease;
    use std::os::unix::fs::MetadataExt;

    assert_eq!(rustix::process::getuid().as_raw(), 0);
    let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
        .unwrap()
        .parse()
        .unwrap();
    let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
        .unwrap()
        .parse()
        .unwrap();
    struct RetentionClock;
    impl Clock for RetentionClock {
        fn now_utc(&self) -> OffsetDateTime {
            datetime!(2026-09-10 00:00 UTC)
        }
    }
    let world = LifecycleWorld::with_docker_clock_as(
        Arc::new(FixtureDocker),
        Arc::new(RetentionClock),
        uid,
        gid,
    );
    let registered = Registry::new(world.database.clone())
        .register(&world.worktree, uid, gid)
        .unwrap();
    let store = TestRunStore;
    let run_id = "t20260904T000000Z-scratch";
    let prepared = store.prepare(&world.worktree, run_id, uid, gid).unwrap();
    let mut summary = initial_summary(
        run_id,
        "all",
        "2026-09-04T00:00:00Z",
        uid,
        "codex",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    devcoordinator2_control::test_state::terminal_status(
        &mut summary,
        TestStatus::Passed,
        "2026-09-04T00:00:05Z".into(),
        5.0,
        Some(0),
        None,
    );
    store
        .write_summary(&prepared.current, &summary, uid, gid)
        .unwrap();
    let summary_path = prepared.current_path.join("summary.json");
    let summary_bytes = std::fs::read(&summary_path).unwrap();
    let scratch = prepared.current_path.join("scratch");
    let check = scratch.join("unit");
    std::fs::create_dir(&check).unwrap();
    std::os::unix::fs::chown(&check, Some(uid), Some(gid)).unwrap();
    let write = |name: &str, month_day: OffsetDateTime| {
        let path = check.join(name);
        let file = std::fs::File::create_new(&path).unwrap();
        (&file).write_all(b"fixture evidence").unwrap();
        std::os::unix::fs::chown(&path, Some(uid), Some(gid)).unwrap();
        let stamp = std::time::UNIX_EPOCH
            + Duration::from_secs(month_day.unix_timestamp().try_into().unwrap());
        file.set_times(std::fs::FileTimes::new().set_modified(stamp))
            .unwrap();
        path
    };
    let old = datetime!(2026-09-04 00:00 UTC);
    let old_output = write("old.log", old);
    let source = write("source.rs", old);
    let hidden = write(".private.log", old);
    let private_dir = check.join(".private");
    std::fs::create_dir(&private_dir).unwrap();
    std::os::unix::fs::chown(&private_dir, Some(uid), Some(gid)).unwrap();
    let hidden_output = write(".private/old.log", old);
    let messages = write("messages.log", old);
    let credential = write("credentials.log", old);
    let unselected = write("unselected.png", old);
    let replaced = write("replaced.log", old);
    let younger = write("younger.log", datetime!(2026-09-05 00:00 UTC));
    let link = check.join("aliased.png");
    std::os::unix::fs::symlink(&unselected, &link).unwrap();
    let directory_identity = |path: &Path| {
        let metadata = std::fs::metadata(path).unwrap();
        ScratchDirectoryIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    };
    let select = |path: &Path| {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        let ns = |sec: i64, ns: i64| u64::try_from(sec * 1_000_000_000 + ns).unwrap();
        AgedCurrentScratchFile {
            relative_path: path
                .strip_prefix(&scratch)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_at_ns: ns(metadata.mtime(), metadata.mtime_nsec()).to_string(),
            changed_at_ns: ns(metadata.ctime(), metadata.ctime_nsec()).to_string(),
        }
    };
    let request = RetireAgedCurrentScratch {
        directory: None,
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: run_id.into(),
        worktree: directory_identity(&world.worktree),
        scratch: directory_identity(&scratch),
        summary_sha256: lower_hex(&Sha256::digest(&summary_bytes)),
        finished_before_ms: u64::try_from(datetime!(2026-09-05 00:00 UTC).unix_timestamp())
            .unwrap()
            * 1000,
        files: [
            &old_output,
            &younger,
            &source,
            &replaced,
            &link,
            &hidden,
            &hidden_output,
            &messages,
            &credential,
        ]
        .map(|path| select(path))
        .to_vec(),
    };
    let copied = check.join("prior.log");
    std::fs::rename(&replaced, &copied).unwrap();
    write("replaced.log", old);
    let run = |selection| {
        world
            .lifecycle
            .retire_aged_current_scratch(selection)
            .unwrap()
    };
    let lease = RunLogLease::acquire(&prepared.log_path, run_id).unwrap();
    assert!(
        run(request.clone())
            .files
            .iter()
            .all(|file| file.status == Status::Active)
    );
    drop(lease);
    store.remove_log_run(&world.worktree, run_id).unwrap();
    let protected = serde_json::json!({"artifact":{"protected":true},"locator":{
        "type":"evidence", "worktree":world.worktree, "run_id":run_id, "leaf":"run",
    }});
    world.database.transaction(|connection| {
        connection.execute(
            "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
             VALUES('sa-pinned-scratch-run',$1,'evidence',1,$2,1)",
            devcoordinator2_control::database::params![registered.repository_id, protected.to_string()],
        )?;
        Ok(())
    }).unwrap();
    assert!(
        run(request.clone())
            .files
            .iter()
            .all(|file| file.status == Status::Protected)
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM storage_artifacts WHERE artifact_id='sa-pinned-scratch-run'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let mut changed_summary = request.clone();
    changed_summary.summary_sha256 = "f".repeat(64);
    assert!(
        run(changed_summary)
            .files
            .iter()
            .all(|file| file.status == Status::Unverified)
    );
    let result = run(request.clone());
    assert_eq!(result.worktree_id, registered.worktree_id);
    assert_eq!(result.recovery_directory, None);
    assert_eq!(
        result
            .files
            .iter()
            .map(|file| file.status)
            .collect::<Vec<_>>(),
        [
            Status::Retired,
            Status::TooRecent,
            Status::Unsupported,
            Status::Unverified,
            Status::Unsupported,
            Status::Unsupported,
            Status::Unsupported,
            Status::Unsupported,
            Status::Unsupported
        ]
    );
    assert_eq!(result.files[0].retired_bytes, 16);
    assert!(!old_output.exists());
    for retained in [
        younger,
        source,
        replaced,
        unselected,
        link,
        copied,
        hidden,
        hidden_output,
        messages,
        credential,
    ] {
        assert_eq!(std::fs::read(retained).unwrap(), b"fixture evidence");
    }
    assert_eq!(std::fs::read(summary_path).unwrap(), summary_bytes);
    assert_eq!(run(request).files[0].status, Status::Missing);
    verify_aged_scratch_after_markerless_relocation(&world, &registered, &summary, old);
}

fn verify_aged_scratch_after_markerless_relocation(
    world: &LifecycleWorld,
    repository: &devcoordinator2_api::results::RegisteredRepository,
    summary: &devcoordinator2_api::results::TestSummary,
    old: OffsetDateTime,
) {
    use devcoordinator2_api::params::{
        AgedCurrentScratchFile, RetireAgedCurrentScratch, ScratchDirectoryIdentity,
    };
    use devcoordinator2_api::project::Checkout;
    use devcoordinator2_api::results::AgedCurrentScratchStatus as Status;
    use devcoordinator2_control::{control_plane::ControlPlane, daemon::OperationExecutor};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt as _;

    let uid = world.caller.uid;
    let gid = world.caller.gid;
    let project = "project-scratch-history";
    let worktree_id = "w-historical-scratch";
    let original = world._temporary.path().join("historical-scratch");
    let destination = world._temporary.path().join("migrated-scratch");
    std::fs::create_dir(&original).unwrap();
    std::os::unix::fs::chown(&original, Some(uid), Some(gid)).unwrap();
    let checkout: Checkout = serde_json::from_value(json!({
        "worktree_id": worktree_id, "repository_id": repository.repository_id,
        "relative_path": "historical-scratch", "root_kind": "source", "absolute_path": original,
        "role": "worktree", "lifecycle": "active", "revision": 1,
        "artifact_ids": [], "protection_reasons": [], "can_remove": false, "locations": [],
        "registration_state": "registered",
    }))
    .unwrap();
    let original_path = original.to_string_lossy().to_string();
    let root_path = world._temporary.path().to_string_lossy().to_string();
    world.database.transaction(|tx| {
        use devcoordinator2_control::database::params;
        tx.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES($1,'Historical scratch','historical-scratch','now','now','fixture')", [project])?;
        tx.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES($1,'source','source','Source',$2)", params![project,root_path])?;
        tx.execute("INSERT INTO project_sources(project_id,repository_id,name,primary_checkout_id) VALUES($1,$2,'Repository',$3)", params![project,repository.repository_id,repository.worktree_id])?;
        tx.execute("INSERT INTO project_repository_memberships VALUES($1,$2,$2)", params![project,repository.repository_id])?;
        tx.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,$2,$3,'now','now')", params![worktree_id,repository.repository_id,original_path])?;
        tx.execute("INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,record_json,updated_at,updated_by) VALUES($1,$2,$3,$3,$4,'worktree',$5,'now','fixture')", params![project,worktree_id,repository.repository_id,original_path,serde_json::to_string(&checkout).unwrap()])?;
        Ok(())
    }).unwrap();

    let store = TestRunStore;
    let prepared = store.prepare(&original, &summary.run_id, uid, gid).unwrap();
    store
        .write_summary(&prepared.current, summary, uid, gid)
        .unwrap();
    let scratch = prepared.current_path.join("scratch");
    let check = scratch.join("unit");
    std::fs::create_dir(&check).unwrap();
    std::os::unix::fs::chown(&check, Some(uid), Some(gid)).unwrap();
    let selected = check.join("historical.log");
    let file = std::fs::File::create_new(&selected).unwrap();
    (&file).write_all(b"historical terminal output").unwrap();
    std::os::unix::fs::chown(&selected, Some(uid), Some(gid)).unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(
        std::time::UNIX_EPOCH + Duration::from_secs(old.unix_timestamp().try_into().unwrap()),
    ))
    .unwrap();
    let unselected = check.join("leave.rs");
    std::fs::write(&unselected, b"related source bytes").unwrap();
    std::os::unix::fs::chown(&unselected, Some(uid), Some(gid)).unwrap();
    let identity = |path: &Path| {
        let metadata = std::fs::metadata(path).unwrap();
        ScratchDirectoryIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    };
    let metadata = file.metadata().unwrap();
    let ns = |sec: i64, ns: i64| (sec * 1_000_000_000 + ns).to_string();
    let saved_summary = std::fs::read(prepared.current_path.join("summary.json")).unwrap();
    let mut request = RetireAgedCurrentScratch {
        directory: None,
        path: original_path,
        run_id: summary.run_id.clone(),
        worktree: identity(&original),
        scratch: identity(&scratch),
        summary_sha256: lower_hex(&Sha256::digest(&saved_summary)),
        finished_before_ms: u64::try_from(old.unix_timestamp() + 86_400).unwrap() * 1000,
        files: vec![AgedCurrentScratchFile {
            relative_path: "unit/historical.log".into(),
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_at_ns: ns(metadata.mtime(), metadata.mtime_nsec()),
            changed_at_ns: ns(metadata.ctime(), metadata.ctime_nsec()),
        }],
    };
    drop(file);
    drop(prepared);
    assert_eq!(
        world
            .lifecycle
            .retire_aged_current_scratch(request.clone())
            .unwrap_err()
            .code,
        ErrorCode::RepositoryNotFound
    );
    assert!(selected.exists());

    let plane = ControlPlane::new(world.config.clone(), world.database.clone()).unwrap();
    let perform = |operation, params| plane.execute(operation, params, &world.caller).unwrap();
    let prepared = perform(
        "project.checkout.relocate.prepare",
        json!({
            "project_id": project, "repository_id": repository.repository_id, "worktree_id": worktree_id,
            "old_path": original, "new_path": destination, "expected_checkout_revision": 1,
            "idempotency_key": "terminal-scratch-historical-move",
            "retained_project_directory": request.worktree,
        }),
    );
    let reference = json!({"relocation_id":prepared["relocation_id"],"expected_fingerprint":prepared["fingerprint"]});
    std::fs::rename(&original, &destination).unwrap();
    assert_eq!(
        perform("project.checkout.relocate.verify", reference.clone())["state"],
        "verified"
    );
    assert_eq!(
        perform("project.checkout.relocate.commit", reference)["state"],
        "committed"
    );
    assert!(!destination.join(".git").exists());
    assert_eq!(
        plane
            .registry()
            .repository_status(&destination, Some((uid, gid)))
            .unwrap_err()
            .code,
        ErrorCode::RepositoryNotFound
    );
    request.path = destination.to_string_lossy().into_owned();
    let report = world
        .lifecycle
        .retire_aged_current_scratch(request.clone())
        .unwrap();
    assert_eq!(report.worktree_id, worktree_id);
    assert_eq!(report.files[0].status, Status::Retired);
    assert!(report.recovery_directory.is_none());
    let current = destination.join(".devcoordinator/test/current");
    assert_eq!(
        std::fs::read(current.join("summary.json")).unwrap(),
        saved_summary
    );
    assert_eq!(
        std::fs::read(current.join("scratch/unit/leave.rs")).unwrap(),
        b"related source bytes"
    );
    assert_eq!(
        world
            .lifecycle
            .retire_aged_current_scratch(request)
            .unwrap()
            .files[0]
            .status,
        Status::Missing
    );
}

#[test]
fn reconcile_finalization_preserves_payload_and_unselected_or_unverified_runs() {
    use TestLogFinalizationStatus as Status;
    use devcoordinator2_api::params::{AgedTestLogRun, RetireAgedTestLogPayloads};
    use devcoordinator2_api::results::AgedTestLogPayloadStatus as PayloadStatus;
    use devcoordinator2_executor_core::log_query::{
        LogPruneRequest, prune_retention_containers_step, retention_runs,
    };
    use devcoordinator2_executor_core::{
        LeafLogMetadata, LeafSelector, RunLogLease, RunLogMetadata,
    };
    use devcoordinator2_executor_protocol::{LogPhase, LogStream};
    use std::os::unix::fs::MetadataExt;

    struct RetentionClock;
    impl Clock for RetentionClock {
        fn now_utc(&self) -> OffsetDateTime {
            datetime!(2026-09-10 00:00 UTC)
        }
    }
    let world =
        LifecycleWorld::with_docker_clock(Arc::new(FixtureDocker), Arc::new(RetentionClock));
    let registration = Registry::new(world.database.clone())
        .register(&world.worktree, world.caller.uid, world.caller.gid)
        .unwrap();
    let store = TestRunStore;
    let ids = (1..=8)
        .map(|number| format!("t20260904T000000Z-{number:06x}"))
        .collect::<Vec<_>>();
    let stream_selector =
        LeafSelector::new(Some("unit".into()), LogPhase::Case, Some("old-case".into())).unwrap();
    let mut held = None;
    for (index, id) in ids.iter().enumerate() {
        let prepared = store
            .prepare(&world.worktree, id, world.caller.uid, world.caller.gid)
            .unwrap();
        let mut summary = initial_summary(
            id,
            "all",
            "2026-09-04T00:00:00Z",
            world.caller.uid,
            "codex",
            ProofKind::Complete,
            Vec::new(),
            None,
            ValidationTier::Release,
        );
        devcoordinator2_control::test_state::terminal_status(
            &mut summary,
            TestStatus::Passed,
            "2026-09-04T00:00:05Z".into(),
            5.0,
            Some(0),
            None,
        );
        if index != 2 {
            store
                .record_history(
                    &world.worktree,
                    &summary,
                    world.caller.uid,
                    world.caller.gid,
                )
                .unwrap();
        }
        let lease = RunLogLease::acquire(&prepared.log_path, id).unwrap();
        let started_at_epoch_ms = (datetime!(2026-09-04 00:00 UTC).unix_timestamp() as u64) * 1000;
        lease
            .publish_run_metadata(&RunLogMetadata {
                schema: 2,
                run_id: id.clone(),
                test: "all".into(),
                started_at_epoch_ms,
                finished_at_epoch_ms: Some(started_at_epoch_ms + 4000),
                status: RunStatus::Passed,
                complete: index != 3,
            })
            .unwrap();
        let mut stdout = lease
            .create_stream(stream_selector.clone(), LogStream::Stdout)
            .unwrap();
        stdout.write_all(b"retained fixture payload\n").unwrap();
        stdout.seal().unwrap();
        lease
            .create_stream(stream_selector.clone(), LogStream::Stderr)
            .unwrap()
            .seal()
            .unwrap();
        lease
            .publish_leaf_metadata(&LeafLogMetadata {
                schema: 2,
                selector: stream_selector.clone(),
                status: LeafStatus::Passed,
                exit: DiagnosticExit {
                    code: Some(0),
                    signal: None,
                },
                started_at_epoch_ms,
                finished_at_epoch_ms: Some(started_at_epoch_ms + 3000),
                process_started: true,
                complete: true,
                structured_evidence_formats: Vec::new(),
                structured_evidence_count: 0,
            })
            .unwrap();
        if index == 1 {
            held = Some(lease);
        }
    }
    let active_unit = devcoordinator2_control::ids::unit_name(
        "devcoordinator2-test",
        &registration.worktree_id,
        ids[4].trim_start_matches('t'),
    );
    world.systemd.seed_unit(&active_unit, world.caller.uid);
    let run_root = world.worktree.join(".devcoordinator/test/logs/runs");
    let retention = LogPruneRequest {
        schema: 2,
        repository_id: registration.repository_id.clone(),
        max_age_seconds: 24 * 3600,
        case_depth: 3,
        active_run_id: None,
    };
    let inventory = || retention_runs(&world.worktree, &retention).unwrap();
    assert!(inventory().iter().all(|run| run.active));
    let reconcile = |run_ids| {
        world
            .lifecycle
            .reconcile_log_finalization(ReconcileTestLogFinalization {
                path: world.worktree.to_string_lossy().into_owned(),
                run_ids,
            })
            .unwrap()
    };
    let result = reconcile(ids[..5].to_vec());
    assert_eq!(result.worktree_id, registration.worktree_id);
    assert_eq!(
        result.runs.iter().map(|run| run.status).collect::<Vec<_>>(),
        [
            Status::Reconciled,
            Status::Active,
            Status::TerminalHistoryMissing,
            Status::Unverified,
            Status::Active,
        ]
    );
    assert!(
        inventory()
            .iter()
            .any(|run| run.run_id == ids[0] && !run.active && run.eligible)
    );
    assert!(!run_root.join(&ids[0]).join("finalization.pending").exists());
    for id in &ids[1..] {
        assert!(
            run_root.join(id).join("finalization.pending").exists(),
            "{id}"
        );
    }
    for id in &ids {
        assert_eq!(
            std::fs::read(
                run_root
                    .join(id)
                    .join("checks/unit/cases/old-case/stdout.log")
            )
            .unwrap(),
            b"retained fixture payload\n"
        );
    }
    assert_eq!(
        reconcile(vec![ids[0].clone()]).runs[0].status,
        Status::AlreadyFinalized
    );

    let targets = ids
        .iter()
        .map(|id| {
            let native = std::fs::metadata(run_root.join(id)).unwrap();
            AgedTestLogRun {
                run_id: id.clone(),
                device: native.dev(),
                inode: native.ino(),
            }
        })
        .collect::<Vec<_>>();
    let retire = |runs, finished_before_ms| {
        world
            .lifecycle
            .retire_aged_log_payloads(RetireAgedTestLogPayloads {
                path: world.worktree.to_string_lossy().into_owned(),
                finished_before_ms,
                runs,
            })
            .unwrap()
    };
    let cutoff = (datetime!(2026-09-05 00:00 UTC).unix_timestamp() as u64) * 1000;
    let too_early_cutoff = (datetime!(2026-09-03 00:00 UTC).unix_timestamp() as u64) * 1000;
    let terminal_manifests = ids
        .iter()
        .map(|id| std::fs::read(run_root.join(id).join("run.json")).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        retire(vec![targets[0].clone()], too_early_cutoff).runs[0].status,
        PayloadStatus::Unverified
    );
    let mut replaced = targets[5].clone();
    replaced.inode += 1;
    let protected = serde_json::json!({"artifact":{"protected":true},"locator":{
        "type":"evidence", "worktree":world.worktree, "run_id":ids[6], "leaf":"run",
    }});
    world.database.transaction(|connection| {
        connection.execute(
            "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
             VALUES('sa-pinned-old-run',$1,'evidence',1,$2,1)",
            devcoordinator2_control::database::params![registration.repository_id, protected.to_string()],
        )?;
        Ok(())
    }).unwrap();
    let retired = retire(
        targets[..5]
            .iter()
            .cloned()
            .chain([replaced, targets[6].clone()])
            .collect(),
        cutoff,
    );
    assert_eq!(
        retired
            .runs
            .iter()
            .map(|run| run.status)
            .collect::<Vec<_>>(),
        [
            PayloadStatus::Retired,
            PayloadStatus::Active,
            PayloadStatus::Retired,
            PayloadStatus::Unverified,
            PayloadStatus::Active,
            PayloadStatus::Unverified,
            PayloadStatus::Protected,
        ]
    );
    assert!(retired.runs[0].removed_leaf_folders > 0);
    assert!(retired.runs[2].removed_leaf_folders > 0);
    assert!(!run_root.join(&ids[0]).join("finalization.pending").exists());
    assert!(run_root.join(&ids[2]).join("finalization.pending").exists());
    for (index, id) in ids.iter().enumerate() {
        let payload = run_root
            .join(id)
            .join("checks/unit/cases/old-case/stdout.log");
        if matches!(index, 0 | 2) {
            assert!(!payload.exists());
        } else {
            assert_eq!(
                std::fs::read(payload).unwrap(),
                b"retained fixture payload\n"
            );
        }
    }
    let mut cursor = None;
    loop {
        let step = prune_retention_containers_step(
            &world.worktree,
            &retention,
            cursor.as_deref(),
            64,
            Duration::from_secs(1),
            |_| Ok(false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(step.removed_runs, 0);
        cursor = step.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    for (id, original) in ids.iter().zip(terminal_manifests) {
        assert_eq!(
            std::fs::read(run_root.join(id).join("run.json")).unwrap(),
            original
        );
    }
    assert_eq!(
        retire(vec![targets[2].clone()], cutoff).runs[0].status,
        PayloadStatus::AlreadyEmpty
    );
    let receipts = world
        .database
        .read(|connection| {
            Ok(connection.query_row(
                "SELECT count(*) FROM storage_jobs WHERE kind='retention' AND state='completed'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(receipts, 2);

    // Interrupted historical runs can have a terminal history row and the original
    // running manifest after an earlier pass retired every output stream.
    let id = "t20260730T000000Z-abcdef";
    let prepared = store
        .prepare(&world.worktree, id, world.caller.uid, world.caller.gid)
        .unwrap();
    let mut interrupted = initial_summary(
        id,
        "all",
        "2026-07-30T00:00:00Z",
        world.caller.uid,
        "codex",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    store
        .prepare_log_metadata(
            &world.worktree,
            &interrupted,
            world.caller.uid,
            world.caller.gid,
        )
        .unwrap();
    devcoordinator2_control::test_state::terminal_status(
        &mut interrupted,
        TestStatus::Cancelled,
        "2026-07-30T00:00:05Z".into(),
        5.0,
        None,
        None,
    );
    store
        .record_history(
            &world.worktree,
            &interrupted,
            world.caller.uid,
            world.caller.gid,
        )
        .unwrap();
    let empty_run = prepared.log_path.clone();
    drop(prepared);
    std::fs::remove_dir_all(empty_run.join("executor")).unwrap();
    store.finish_log_finalization(&world.worktree, id).unwrap();
    std::fs::create_dir_all(empty_run.join("checks/unit")).unwrap();
    let native = empty_run.metadata().unwrap();
    let selection = AgedTestLogRun {
        run_id: id.into(),
        device: native.dev(),
        inode: native.ino(),
    };
    assert_eq!(
        reconcile(vec![id.into()]).runs[0].status,
        Status::AlreadyFinalized
    );
    let try_retire = || retire(vec![selection.clone()], cutoff).runs[0].status;
    let manifest = std::fs::read(empty_run.join("run.json")).unwrap();
    // The branch without a historical check receipt has no authority over a named subdirectory.
    assert_eq!(try_retire(), PayloadStatus::Unverified);
    let retry = serde_json::json!({"schema": 2, "runs": [{
        "run_id": id, "test": "all", "proof":"complete","status":"failed",
        "source_digest":"0".repeat(64),"config_digest":"1".repeat(64),
        "requested_tier":"release","readiness_eligible":true,"selection":["unit"],
        "checks":[{"name":"unit","status":"cancelled","duration_seconds":null,"exit":{"code":null,"signal":null},
        "artifacts":[],"streams":[]}]
    }]});
    std::fs::write(
        world.worktree.join(".devcoordinator/test/evidence.json"),
        serde_json::to_vec(&retry).unwrap(),
    )
    .unwrap();
    let lease = RunLogLease::acquire(&empty_run, id).unwrap();
    assert_eq!(try_retire(), PayloadStatus::Active);
    drop(lease);
    assert_eq!(
        retire(vec![selection.clone()], 1).runs[0].status,
        PayloadStatus::Unverified
    );

    let opaque = empty_run.join("checks/unit/old-result");
    std::fs::write(&opaque, b"meaningful historical evidence").unwrap();
    assert_eq!(try_retire(), PayloadStatus::Unverified);
    assert_eq!(
        std::fs::read(&opaque).unwrap(),
        b"meaningful historical evidence"
    );
    std::fs::remove_file(opaque).unwrap();
    let unknown = empty_run.join("checks/unrecorded");
    std::fs::create_dir(&unknown).unwrap();
    assert_eq!(try_retire(), PayloadStatus::Unverified);
    assert!(unknown.is_dir());
    std::fs::remove_dir(unknown).unwrap();
    let other = world.worktree.join("old-manifest-link");
    std::fs::hard_link(empty_run.join("run.json"), &other).unwrap();
    assert_eq!(try_retire(), PayloadStatus::Unverified);
    std::fs::remove_file(other).unwrap();
    let changed = String::from_utf8(manifest.clone())
        .unwrap()
        .replace(r#""all""#, r#""other""#);
    std::fs::write(empty_run.join("run.json"), changed).unwrap();
    assert_eq!(try_retire(), PayloadStatus::Unverified);
    std::fs::write(empty_run.join("run.json"), &manifest).unwrap();
    let pin = serde_json::json!({"artifact":{"protected":true},"locator":{"type":"evidence","worktree":world.worktree,"run_id":id,"leaf":"run"}});
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES('sa-interrupted-pin',$1,'evidence',1,$2,1)",
            devcoordinator2_control::database::params![registration.repository_id,pin.to_string()])?;
        Ok(())
    }).unwrap();
    assert_eq!(try_retire(), PayloadStatus::Protected);
    assert_eq!(std::fs::read(empty_run.join("run.json")).unwrap(), manifest);
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM storage_artifacts WHERE artifact_id='sa-interrupted-pin'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(try_retire(), PayloadStatus::Retired);
    let archived = world.database.read(|connection| Ok(connection.query_row(
        "SELECT request_json FROM storage_jobs WHERE kind='interrupted_log_custody' AND request_json#>>'{interrupted_history,run_id}'=$1",[id],|row| row.get::<_,String>(0))?)).unwrap();
    let archived: serde_json::Value = serde_json::from_str(&archived).unwrap();
    assert_eq!(
        archived["original_log_manifest_json"]
            .as_str()
            .unwrap()
            .as_bytes(),
        manifest
    );
    assert_eq!(archived["interrupted_history"]["status"], "cancelled");
    assert_eq!(try_retire(), PayloadStatus::Missing);
    assert!(!empty_run.exists());
    assert_eq!(
        store
            .find_history(&world.worktree, id)
            .unwrap()
            .unwrap()
            .status,
        TestStatus::Cancelled
    );
    drop(held);
}

#[test]
fn legacy_terminal_snapshot_is_reconciled_and_can_recover_its_missing_retry_receipt() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let current = world.worktree.join(".devcoordinator/test/current");
    let mut report =
        ExecutionReport::from_json(&std::fs::read(current.join(REPORT_FILE)).unwrap()).unwrap();
    report.status = RunStatus::Running;
    report.finished_at = None;
    report.checks[0].status = LeafStatus::Running;
    report.checks[0].finished_at = None;
    report.checks[0].exit = DiagnosticExit {
        code: None,
        signal: None,
    };
    report.counts.insert("passed".into(), 0);
    report.counts.insert("running".into(), 1);
    std::fs::write(
        current.join(REPORT_FILE),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    world.systemd.timed_out.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    let mut old = world.wait_status(TestStatus::TimedOut);
    old.report_issue = None;
    old.readiness_eligible = true;
    old.checks.as_mut().unwrap()[0].status = devcoordinator2_api::results::LeafStatus::Running;
    old.check_summary
        .as_mut()
        .unwrap()
        .insert("timed_out".into(), 0);
    old.check_summary
        .as_mut()
        .unwrap()
        .insert("running".into(), 1);
    std::fs::write(
        current.join("summary.json"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(world.worktree.join(".devcoordinator/test/evidence.json")).unwrap();
    let status = world
        .lifecycle
        .status(world.worktree.to_str().unwrap(), &world.caller)
        .unwrap();
    assert_eq!(
        status.checks.as_ref().unwrap()[0].status,
        devcoordinator2_api::results::LeafStatus::TimedOut
    );
    assert_eq!(
        world.lifecycle.list_current().unwrap().runs[0]
            .summary
            .checks
            .as_ref()
            .unwrap()[0]
            .status,
        devcoordinator2_api::results::LeafStatus::TimedOut
    );
    world.systemd.timed_out.store(false, Ordering::SeqCst);
    let mut other = report.clone();
    other.run_id = "t20260904T000000Z-ffffff".into();
    for check in &mut other.checks {
        for stream in &mut check.streams {
            stream.log_ref.run_id.clone_from(&other.run_id);
        }
    }
    other.validate().unwrap();
    std::fs::write(
        current.join(REPORT_FILE),
        serde_json::to_vec(&other).unwrap(),
    )
    .unwrap();
    assert!(
        world
            .lifecycle
            .retry(
                RetryTest {
                    supervised_check: None,
                    mode: devcoordinator2_api::params::StartMode::Attach,
                    replace_run_id: None,
                    expected_worktree_id: None,
                    wait_for_slot: true,
                    deadline_at: None,
                    path: world.worktree.display().to_string(),
                    test: Some("all".into()),
                    run_id: started.run_id.clone(),
                    check: "unit".into()
                },
                &world.caller
            )
            .is_err()
    );
    assert!(
        !world
            .worktree
            .join(".devcoordinator/test/evidence.json")
            .exists()
    );
    std::fs::write(
        current.join(REPORT_FILE),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    let retry = world
        .lifecycle
        .retry(
            RetryTest {
                supervised_check: None,
                mode: devcoordinator2_api::params::StartMode::Attach,
                replace_run_id: None,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
                path: world.worktree.display().to_string(),
                test: Some("all".into()),
                run_id: started.run_id,
                check: "unit".into(),
            },
            &world.caller,
        )
        .expect("matching retained legacy report can restore diagnostic retry evidence");
    world.systemd.finish(&retry.unit);
    assert!(!world.wait_status(TestStatus::Passed).readiness_eligible);
}

#[test]
fn passing_checks_do_not_become_retry_targets() {
    let world = LifecycleWorld::new();
    let started = world.start();
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    let result = world.lifecycle.retry(
        RetryTest {
            supervised_check: None,
            mode: devcoordinator2_api::params::StartMode::Attach,
            replace_run_id: None,
            expected_worktree_id: None,
            wait_for_slot: true,
            deadline_at: None,
            path: world.worktree.display().to_string(),
            test: Some("all".into()),
            run_id: started.run_id,
            check: "unit".into(),
        },
        &world.caller,
    );
    assert!(result.is_err());
}

#[test]
fn run_timeout_terminates_live_children_and_preserves_completed_checks() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let path = world
        .worktree
        .join(".devcoordinator/test/current")
        .join(REPORT_FILE);
    let mut report = ExecutionReport::from_json(&std::fs::read(&path).unwrap()).unwrap();
    let mut active = report.checks[0].clone();
    active.name = "still-running".into();
    active.status = LeafStatus::Running;
    active.finished_at = None;
    active.duration_seconds = None;
    active.exit = DiagnosticExit {
        code: None,
        signal: None,
    };
    report.checks.push(active);
    report.counts.insert("running".into(), 1);
    report.status = RunStatus::Running;
    report.finished_at = None;
    report.validate().unwrap();
    std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
    world.systemd.timed_out.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    let summary = world.wait_status(TestStatus::TimedOut);
    assert_eq!(
        summary.checks.as_ref().unwrap()[0].status,
        devcoordinator2_api::results::LeafStatus::Passed
    );
    assert_eq!(
        summary.checks.as_ref().unwrap()[1].status,
        devcoordinator2_api::results::LeafStatus::TimedOut
    );
    assert_eq!(summary.check_summary.as_ref().unwrap()["running"], 0);
    assert_eq!(summary.check_summary.as_ref().unwrap()["timed_out"], 1);
}

#[test]
fn postgres_18_tag_uses_explicit_disposable_data_directory() {
    let docker = Arc::new(PostgresDocker::new());
    let world = LifecycleWorld::with_docker(docker.clone());
    let path = world.worktree.join(".devcoordinator.toml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    config.push_str(
        "\n[test.all.postgres]\nimage=\"postgres:18\"\nuser=\"app\"\ndatabase=\"app_test\"\n",
    );
    std::fs::write(path, config).unwrap();
    let started = world.start();
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 0);
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 1);
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
}

#[test]
fn shared_postgres_readiness_timeout_keeps_setup_logs_private() {
    let docker = Arc::new(PostgresDocker {
        readiness_timeout: true,
        ..PostgresDocker::new()
    });
    let world = shared_postgres_world(docker.clone());
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let started = world.start();
    let (setup, ok) = with_admitted_database(
        &world.capacity,
        &started,
        &world.worktree,
        None,
        std::convert::identity,
    );
    assert!(!ok);
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    let path = world
        .worktree
        .join(".devcoordinator/test/current/scratch")
        .join(setup)
        .join("native.log");
    let private = std::fs::read_to_string(path).unwrap();
    world.systemd.finish(&started.unit);
    let summary = world.wait_status(TestStatus::Failed);
    let marker = format!("logs {}", "d".repeat(64));
    assert!(private.contains(&marker));
    assert!(!serde_json::to_string(&summary).unwrap().contains(&marker));
}

#[test]
fn shared_postgres_capacity_reports_first_error_peak_and_downstream_failures() {
    for (mode, settings, first, class, unavailable) in [
        (
            "memory",
            "max_connections=512",
            "could not extend file \"base/42/private\": No space left on device",
            "data_full",
            false,
        ),
        (
            "disk",
            "max_connections=512",
            "could not resize shared memory segment \"/PostgreSQL.123\" to 33554432 bytes: No space left on device",
            "shared_memory_full",
            false,
        ),
        (
            "disk",
            "max_connections=100",
            "permission denied to create database",
            "permission_denied",
            true,
        ),
    ] {
        let docker = Arc::new(PostgresDocker {
            disk: mode == "disk",
            usage_unavailable: unavailable,
            ..PostgresDocker::new()
        });
        let world = LifecycleWorld::with_docker(docker.clone());
        let path = world.worktree.join(".devcoordinator.toml");
        let mut config = std::fs::read_to_string(&path).unwrap();
        config.push_str(&format!(
            "\n[test.all.postgres]\nimage='postgres:18'\nuser='app'\ndatabase='app_test'\nstorage='{mode}'\n{settings}\n"
        ));
        config.push_str(
            "[[test.all.check]]\nname='dependent'\ntier='release'\nrequires=['unit']\ncommand=['true']\n"
        );
        std::fs::write(path, config).unwrap();
        world.systemd.next_exit.store(1, Ordering::SeqCst);
        let started = world.start();
        execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
        let prefix = "2026-12-22 12:01:02.321 UTC [81]";
        *docker.diagnostic_logs.lock().unwrap() = format!(
            "{prefix} STATEMENT:  SELECT 'ERROR: permission denied to create database'\n\
             {prefix} ERROR:  {first}\n\
             {prefix} DETAIL:  never-forward\n\
             {prefix} ERROR:  {first}\n\
             {prefix} FATAL:  the database system is in recovery mode\n"
        );
        // The supervisor finishes cleanup directly if the executor never
        // reaches its cleanup node. Retain the same observation either way.
        let report_path = world
            .worktree
            .join(".devcoordinator/test/current")
            .join(REPORT_FILE);
        let mut report = ExecutionReport::from_json(&std::fs::read(&report_path).unwrap()).unwrap();
        let cleanup = report
            .checks
            .iter()
            .find(|c| c.phase == devcoordinator2_executor_protocol::CheckPhase::Cleanup)
            .unwrap()
            .name
            .clone();
        let blocked = report
            .checks
            .iter_mut()
            .find(|c| c.name == "dependent")
            .unwrap();
        blocked.status = LeafStatus::NotMeaningful;
        blocked.exit = DiagnosticExit::default();
        *report.counts.get_mut("failed").unwrap() -= 1;
        report.counts.insert("not_meaningful".into(), 1);
        let consumer = report.checks.iter_mut().find(|c| c.name == "unit").unwrap();
        consumer.case_count = 3;
        consumer.cases_truncated = true;
        consumer
            .cases
            .push(devcoordinator2_executor_protocol::CaseReport {
                id: "case-only-label".into(),
                phases: Vec::new(),
                execution: None,
                status: LeafStatus::Failed,
                exit: DiagnosticExit {
                    code: Some(1),
                    signal: None,
                },
                duration_ms: 1,
                streams: Vec::new(),
            });
        report.validate().unwrap();
        std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
        world.systemd.finish(&started.unit);
        let summary = world.wait_status(TestStatus::Failed);
        assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
        let observation = private_database_observation(&world.worktree, &cleanup);
        assert_eq!(observation["first_error"], class);
        assert!(!observation.to_string().contains("never-forward"));
        assert!(
            !serde_json::to_string(&summary)
                .unwrap()
                .contains("never-forward")
        );
        let events = world
            .events_changed
            .wait_timeout_while(
                world.events.lock().unwrap(),
                Duration::from_secs(3),
                |events| !events.iter().any(|e| e.kind == "test.finished"),
            )
            .unwrap()
            .0;
        let event = events.iter().find(|e| e.kind == "test.finished").unwrap();
        let facts = devcoordinator2_control::telegram::TelegramEvent::from(event.clone());
        let entries = serde_json::to_value(&event.database_incidents).unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(facts.fields["run_id"], started.run_id);
        let incident = &entries[0];
        assert_eq!(incident["storage"], mode);
        assert_eq!(incident["first_error"], class);
        assert_eq!(incident["errors"][class], 2);
        assert_eq!(incident["errors"]["connection_unavailable"], 1);
        assert_eq!(incident["failed_checks"], 1);
        assert_eq!(incident["blocked_checks"], 1);
        assert_eq!(incident["failed_cases_observed"], 1);
        assert_eq!(incident["cases_truncated"], true);
        assert_eq!(incident["peak_data_bytes"], observation["peak_data_bytes"]);
        if unavailable {
            assert!(incident["capacity_bytes"].is_null());
            assert!(incident["peak_data_bytes"].is_null());
        } else {
            assert_eq!(
                incident["capacity_bytes"],
                if mode == "disk" {
                    4_u64 << 30
                } else {
                    1_u64 << 30
                }
            );
            assert_eq!(incident["peak_data_bytes"], 384 * 1024);
            assert_eq!(incident["shm_capacity_bytes"], 64 * 1024 * 1024);
            assert!(docker.samples.load(Ordering::SeqCst) >= 3);
        }
        for value in [
            "private",
            "never-forward",
            "PostgreSQL.123",
            "app_test",
            "case-only-label",
        ] {
            assert!(!entries.to_string().contains(value));
        }
    }
}

#[test]
fn memory_emergency_preserves_evidence_and_does_not_claim_operator_cancellation() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let report_path = world
        .worktree
        .join(".devcoordinator/test/current")
        .join(REPORT_FILE);
    let mut report = ExecutionReport::from_json(&std::fs::read(&report_path).unwrap()).unwrap();
    report.status = RunStatus::Running;
    report.finished_at = None;
    report.checks[0].status = LeafStatus::Running;
    report.checks[0].finished_at = None;
    report.checks[0].duration_seconds = None;
    report.checks[0].exit = DiagnosticExit {
        code: None,
        signal: None,
    };
    report.counts.insert("passed".into(), 0);
    report.counts.insert("running".into(), 1);
    report.validate().unwrap();
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    let gib = 1024_u64.pow(3);
    world
        .systemd
        .memory
        .lock()
        .unwrap()
        .insert(started.unit.clone(), (55 * gib).to_string());
    // The same large run is allowed while available memory is healthy.
    assert!(
        world
            .lifecycle
            .relieve_memory_pressure(|| Some(HostMemory {
                total: 100 * gib,
                available: 11 * gib
            }))
            .unwrap()
            .is_empty()
    );
    assert!(
        world
            .lifecycle
            .relieve_memory_pressure(|| None)
            .unwrap()
            .is_empty()
    );
    assert!(
        world
            .lifecycle
            .relieve_memory_pressure(|| Some(HostMemory {
                total: 0,
                available: 0
            }))
            .unwrap()
            .is_empty()
    );
    let stopped = world
        .lifecycle
        .relieve_memory_pressure(|| {
            Some(HostMemory {
                total: 100 * gib,
                available: 10 * gib,
            })
        })
        .unwrap();
    assert_eq!(stopped, vec![started.run_id.clone()]);
    let summary = world.wait_status(TestStatus::Failed);
    assert_eq!(
        summary.termination_reason,
        Some(devcoordinator2_api::results::RunTerminationReason::MemoryPressure)
    );
    assert!(!summary.readiness_eligible);
    assert_eq!(
        summary.checks.as_ref().unwrap()[0].status,
        devcoordinator2_api::results::LeafStatus::Cancelled
    );
    assert_eq!(summary.check_summary.as_ref().unwrap()["running"], 0);
    assert_eq!(summary.check_summary.as_ref().unwrap()["cancelled"], 1);
    let history = world
        .lifecycle
        .history(
            devcoordinator2_api::params::TestHistory {
                path: world.worktree.to_string_lossy().into_owned(),
                before: None,
                limit: 5,
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(history.runs[0].run_id, started.run_id);
    assert_eq!(history.runs[0].status, TestStatus::Failed);
    assert_eq!(
        history.runs[0].termination_reason,
        Some(devcoordinator2_api::results::RunTerminationReason::MemoryPressure)
    );
    let successor = world.start();
    world.systemd.finish(&successor.unit);
    world.wait_status(TestStatus::Passed);
    let history = world
        .lifecycle
        .history(
            devcoordinator2_api::params::TestHistory {
                path: world.worktree.to_string_lossy().into_owned(),
                before: None,
                limit: 5,
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(
        history
            .runs
            .iter()
            .find(|run| run.run_id == started.run_id)
            .unwrap()
            .termination_reason,
        Some(devcoordinator2_api::results::RunTerminationReason::MemoryPressure)
    );
    assert!(
        world
            .lifecycle
            .relieve_memory_pressure(|| Some(HostMemory {
                total: 100 * gib,
                available: 0
            }))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn memory_emergency_does_not_blame_missing_small_or_foreign_measurements() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let gib = 1024_u64.pow(3);
    let pressure = || {
        Some(HostMemory {
            total: 100 * gib,
            available: gib,
        })
    };
    world.systemd.seed_unit("foreign.service", world.caller.uid);
    world
        .systemd
        .memory
        .lock()
        .unwrap()
        .insert("foreign.service".into(), (90 * gib).to_string());
    for value in ["", "[not set]", "18446744073709551616", "1024"] {
        world
            .systemd
            .memory
            .lock()
            .unwrap()
            .insert(started.unit.clone(), value.into());
        assert!(
            world
                .lifecycle
                .relieve_memory_pressure(pressure)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            world
                .systemd
                .process_state(&started.unit)
                .unwrap()
                .active_state,
            "active"
        );
        assert_eq!(
            world
                .systemd
                .process_state("foreign.service")
                .unwrap()
                .active_state,
            "active"
        );
    }
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    world.systemd.finish("foreign.service");
}

#[test]
fn memory_emergency_retries_the_exact_run_after_a_failed_stop() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let gib = 1024_u64.pow(3);
    let pressure = || {
        Some(HostMemory {
            total: 100 * gib,
            available: 5 * gib,
        })
    };
    world
        .systemd
        .memory
        .lock()
        .unwrap()
        .insert(started.unit.clone(), (50 * gib).to_string());
    world.systemd.fail_stop.store(true, Ordering::SeqCst);
    assert!(world.lifecycle.relieve_memory_pressure(pressure).is_err());
    assert_eq!(
        world
            .systemd
            .process_state(&started.unit)
            .unwrap()
            .active_state,
        "active"
    );
    world.systemd.fail_stop.store(false, Ordering::SeqCst);
    assert_eq!(
        world.lifecycle.relieve_memory_pressure(pressure).unwrap(),
        vec![started.run_id]
    );
    world.wait_status(TestStatus::Failed);
}

#[test]
fn memory_emergency_selects_largest_then_stops_when_host_recovers() {
    let world = LifecycleWorld::new();
    let smaller = world.start();
    let (other_path, larger) = world.start_other();
    let gib = 1024_u64.pow(3);
    world.systemd.memory.lock().unwrap().extend([
        (smaller.unit.clone(), (10 * gib).to_string()),
        (larger.unit.clone(), (60 * gib).to_string()),
    ]);
    let stopped = world
        .lifecycle
        .relieve_memory_pressure(|| {
            let large_active = world
                .systemd
                .process_state(&larger.unit)
                .unwrap()
                .active_state
                == "active";
            Some(HostMemory {
                total: 100 * gib,
                available: if large_active { 5 * gib } else { 65 * gib },
            })
        })
        .unwrap();
    assert_eq!(stopped, vec![larger.run_id]);
    assert_eq!(
        world
            .lifecycle
            .status(other_path.to_str().unwrap(), &world.caller)
            .unwrap()
            .status,
        TestStatus::Failed
    );
    assert_eq!(
        world
            .systemd
            .process_state(&smaller.unit)
            .unwrap()
            .active_state,
        "active"
    );
    world.systemd.finish(&smaller.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn memory_emergency_does_not_stop_a_replacement_run_from_an_old_snapshot() {
    let world = LifecycleWorld::new();
    let original = world.start();
    let gib = 1024_u64.pow(3);
    world
        .systemd
        .memory
        .lock()
        .unwrap()
        .insert(original.unit.clone(), (60 * gib).to_string());
    let mut samples = 0;
    let mut replacement = None;
    let stopped = world
        .lifecycle
        .relieve_memory_pressure(|| {
            samples += 1;
            if samples == 2 {
                replacement = Some(world.replace(&original));
            }
            Some(HostMemory {
                total: 100 * gib,
                available: 5 * gib,
            })
        })
        .unwrap();
    assert!(stopped.is_empty());
    let replacement = replacement.unwrap();
    assert_eq!(
        world
            .systemd
            .process_state(&replacement.unit)
            .unwrap()
            .active_state,
        "active"
    );
    world.systemd.finish(&replacement.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn memory_emergency_counts_and_cleans_up_owned_database_containers() {
    let docker = Arc::new(PostgresDocker::new());
    let world = LifecycleWorld::with_docker(docker.clone());
    let configuration = world.worktree.join(".devcoordinator.toml");
    let mut text = std::fs::read_to_string(&configuration).unwrap();
    text.push_str(&format!("\n[test.all.postgres]\nimage=\"postgres@sha256:{}\"\nuser=\"app\"\ndatabase=\"app_test\"\n", "a".repeat(64)));
    std::fs::write(configuration, text).unwrap();
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let gib = 1024_u64.pow(3);
    world.systemd.memory.lock().unwrap().extend([
        (started.unit.clone(), "1024".into()),
        (
            format!("docker-{}.scope", "d".repeat(64)),
            (60 * gib).to_string(),
        ),
        (
            format!("docker-{}.scope", "f".repeat(64)),
            (90 * gib).to_string(),
        ),
    ]);
    assert_eq!(
        world
            .lifecycle
            .relieve_memory_pressure(|| Some(HostMemory {
                total: 100 * gib,
                available: 5 * gib
            }))
            .unwrap(),
        vec![started.run_id]
    );
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 1);
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    world.wait_status(TestStatus::Failed);
}

#[test]
fn memory_emergency_reports_unretained_evidence_without_leaving_the_process_running() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let gib = 1024_u64.pow(3);
    world
        .systemd
        .memory
        .lock()
        .unwrap()
        .insert(started.unit.clone(), (60 * gib).to_string());
    let outside = world._temporary.path().join("preserved-history.json");
    std::fs::write(&outside, "preserve").unwrap();
    std::os::unix::fs::symlink(
        &outside,
        world.worktree.join(".devcoordinator/test/history.json"),
    )
    .unwrap();
    let error = world
        .lifecycle
        .relieve_memory_pressure(|| {
            Some(HostMemory {
                total: 100 * gib,
                available: 5 * gib,
            })
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::UnitStopFailed);
    assert!(error.message.contains("evidence could not be retained"));
    assert_eq!(
        world
            .systemd
            .process_state(&started.unit)
            .unwrap()
            .active_state,
        "inactive"
    );
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "preserve");
    world.wait_status(TestStatus::Failed);
}

#[test]
fn work_context_survives_governed_run_completion_and_retained_evidence() {
    use devcoordinator2_api::work_context::{WorkContext, WorkSource};
    let mut world = LifecycleWorld::new();
    let context = devcoordinator2_api::ClientContext {
        session: Some("fixture".into()),
        work: Some(WorkContext::parse(r#"{"version":1,"native_project_id":"native-clock-not-coordinator-id","thread_id":"fixture","turn_id":"turn-1","operation_id":"operation-1","workstream_id":"implementation","outcome_id":"outcome-1","experiment_ref":"review-1@2"}"#).unwrap()),
        work_source: Some(WorkSource::Environment),
        ..Default::default()
    };
    world.caller.work = context.work_attribution();
    let expected = world.caller.work.clone();
    let (finished, completion) = std::sync::mpsc::channel();
    world
        .lifecycle
        .set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
            if event.kind == "test.finished" {
                let _ = finished.send(());
            }
        }));
    let started = world.start();
    assert_ne!(started.repository_id, "native-clock-not-coordinator-id");
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap()
            .work,
        expected
    );
    world.systemd.finish(&started.unit);
    completion.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(world.wait_status(TestStatus::Passed).work, expected);
    let history = world
        .lifecycle
        .history(
            devcoordinator2_api::params::TestHistory {
                path: world.worktree.to_string_lossy().into_owned(),
                before: None,
                limit: 1,
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(history.runs[0].work, expected);
    assert_eq!(
        TestRunStore.read_history(&world.worktree).unwrap()[0].work,
        expected
    );
    assert_eq!(
        TestRunStore.read_evidence(&world.worktree).unwrap()[0].work,
        expected
    );
}

#[test]
fn work_context_history_pages_preserve_whole_contexts_and_advance() {
    use devcoordinator2_api::work_context::{WorkAttribution, WorkContext, WorkSource};
    let world = LifecycleWorld::new();
    assert_eq!(world.registration_counts(), [0, 0, 0, 0]);
    let context = WorkContext {
        alarm: None,
        version: 1,
        native_project_id: "n".repeat(256),
        thread_id: "t".repeat(256),
        turn_id: Some("u".repeat(256)),
        operation_id: Some("o".repeat(256)),
        workstream_id: Some("w".repeat(256)),
        outcome_id: Some("d".repeat(256)),
        experiment_ref: Some("e".repeat(256)),
    };
    context.validate().unwrap();
    let work = WorkAttribution {
        context: Some(context),
        source: WorkSource::Environment,
        diagnostic: None,
    };
    let directory = world.worktree.join(".devcoordinator/test");
    std::fs::create_dir_all(&directory).unwrap();
    let rows = (0..60).map(|index| serde_json::json!({"work":work,"run_id":format!("t20260904T000000Z-{index:06x}"),"test":"all","status":"passed","started_at":"2026-09-04T00:00:00Z","finished_at":"2026-09-04T00:00:01Z","duration_seconds":1.0,"exit_code":0})).collect::<Vec<_>>();
    std::fs::write(
        directory.join("history.json"),
        serde_json::to_vec(&serde_json::json!({"schema":2,"runs":rows})).unwrap(),
    )
    .unwrap();
    let query = |before| devcoordinator2_api::params::TestHistory {
        path: world.worktree.to_string_lossy().into_owned(),
        before,
        limit: 50,
    };
    let first = world.lifecycle.history(query(None), &world.caller).unwrap();
    assert!(first.runs.len() < 50);
    assert!(first.next_before.is_some());
    assert!(serde_json::to_vec(&first.runs).unwrap().len() < 12_288);
    assert_eq!(first.runs[0].work.as_ref(), Some(&work));
    let next = world
        .lifecycle
        .history(query(first.next_before), &world.caller)
        .unwrap();
    assert_ne!(first.runs[0].run_id, next.runs[0].run_id);
    assert_eq!(next.runs[0].work.as_ref(), Some(&work));
    assert_eq!(
        world.registration_counts(),
        [0, 0, 0, 0],
        "reading retained local history does not create registry or native identity rows"
    );
}

#[test]
fn run_history_is_bounded_scoped_and_keeps_earlier_identity() {
    let world = LifecycleWorld::new();
    assert_eq!(world.registration_counts(), [0, 0, 0, 0]);
    let query = |before: Option<String>, limit| devcoordinator2_api::params::TestHistory {
        path: world.worktree.to_string_lossy().into_owned(),
        before,
        limit,
    };
    assert!(
        world
            .lifecycle
            .history(query(None, 20), &world.caller)
            .unwrap()
            .runs
            .is_empty()
    );
    assert_eq!(
        world.registration_counts(),
        [0, 0, 0, 0],
        "empty local history remains read-only"
    );
    assert_eq!(
        world
            .lifecycle
            .history(query(None, 0), &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    assert_eq!(
        world
            .lifecycle
            .history(query(None, 51), &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    let (finished, completion) = std::sync::mpsc::channel();
    world
        .lifecycle
        .set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
            if event.kind == "test.finished" {
                let _ = finished.send(());
            }
        }));
    let started = world.start();
    assert_eq!(
        world.registration_counts(),
        [1, 1, 1, 1],
        "execution still registers and binds the actual Git source"
    );
    let running = world
        .lifecycle
        .history(query(None, 1), &world.caller)
        .unwrap();
    assert_eq!(running.runs[0].run_id, started.run_id);
    assert_eq!(running.runs[0].status, TestStatus::Running);
    world.systemd.finish(&started.unit);
    completion.recv_timeout(Duration::from_secs(10)).unwrap();
    let current = world.wait_status(TestStatus::Passed);
    for (run_id, timestamp, name) in [
        (
            "t20260101T000000Z-abc123",
            "2026-01-01T00:00:00Z",
            "native-editor",
        ),
        (
            "t20251231T000000Z-abc122",
            "2025-12-31T00:00:00Z",
            "managed-planner",
        ),
    ] {
        let mut earlier = current.clone();
        earlier.run_id = run_id.to_owned();
        earlier.started_at = timestamp.to_owned();
        earlier.test = name.to_owned();
        devcoordinator2_control::test_state::TestRunStore
            .record_history(
                &world.worktree,
                &earlier,
                world.caller.uid,
                world.caller.gid,
            )
            .unwrap();
    }
    let first = world
        .lifecycle
        .history(query(None, 1), &world.caller)
        .unwrap();
    assert_eq!(first.runs.len(), 1);
    assert_eq!(first.runs[0].run_id, current.run_id);
    let second = world
        .lifecycle
        .history(query(first.next_before, 1), &world.caller)
        .unwrap();
    assert_eq!(second.runs[0].test, "native-editor");
    assert_eq!(second.runs[0].started_at, "2026-01-01T00:00:00Z");
    let third = world
        .lifecycle
        .history(query(second.next_before, 1), &world.caller)
        .unwrap();
    assert_eq!(third.runs[0].test, "managed-planner");
    assert!(third.next_before.is_none());
    let all = world
        .lifecycle
        .history(query(None, 50), &world.caller)
        .unwrap();
    assert_eq!(all.runs.len(), 3);
    let serialized = serde_json::to_string(&all).unwrap();
    assert!(!serialized.contains(world.worktree.to_str().unwrap()));
    assert!(!serialized.contains("stdout"));
    assert!(!serialized.contains("checks"));
    assert_eq!(
        world
            .lifecycle
            .history(
                query(Some("t20250101T000000Z-ffff00".into()), 1),
                &world.caller
            )
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    let other = LifecycleWorld::new();
    assert!(
        other
            .lifecycle
            .history(
                devcoordinator2_api::params::TestHistory {
                    path: other.worktree.to_string_lossy().into_owned(),
                    before: None,
                    limit: 20,
                },
                &other.caller
            )
            .unwrap()
            .runs
            .is_empty()
    );
}

#[test]
fn equivalent_start_attaches_to_the_active_run_by_default() {
    let world = LifecycleWorld::new();
    let first = world.start();
    let starts = world.systemd.starts.load(Ordering::SeqCst);
    let request = StartTest {
        timed_checks: Vec::new(),
        supervised_check: None,
        targets: Vec::new(),
        cases: Default::default(),
        path: world.worktree.to_string_lossy().into_owned(),
        test: Some("all".into()),
        checks: Vec::new(),
        tier: ApiValidationTier::Release,
        mode: devcoordinator2_api::params::StartMode::Attach,
        replace_run_id: None,
        expected_worktree_id: None,
        wait_for_slot: true,
        deadline_at: None,
    };
    let attached = world
        .lifecycle
        .start(request.clone(), &world.caller)
        .unwrap();
    assert_eq!(attached.run_id, first.run_id);
    assert!(attached.attached);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), starts);

    // Hold retirement after the terminal summary is published. A terminal
    // status alone does not mean that the worktree's run slot is released.
    let (finalizing, terminal_published) = std::sync::mpsc::channel();
    let (release, retirement) = std::sync::mpsc::channel::<()>();
    let retirement = Mutex::new(retirement);
    world
        .lifecycle
        .set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
            if event.kind == "test.finished" {
                let _ = finalizing.send(event.run_id);
                let _ = retirement.lock().unwrap().recv();
            }
        }));
    world.systemd.finish(&first.unit);
    assert_eq!(
        terminal_published
            .recv_timeout(Duration::from_secs(3))
            .unwrap(),
        first.run_id
    );
    let terminal = world.wait_status(TestStatus::Passed);
    assert_eq!(terminal.run_id, first.run_id);
    let attached = world.lifecycle.start(request, &world.caller).unwrap();
    assert_eq!(attached.run_id, terminal.run_id);
    assert!(attached.attached);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), starts);
    // Dropping the sender also releases the supervisor if an assertion panics.
    drop(release);
}

#[test]
fn repeated_registration_start_and_retry_explain_a_held_relocation_fence() {
    use devcoordinator2_control::persistence::Lane;
    let world = LifecycleWorld::new();
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let failed = world.start();
    world.systemd.finish(&failed.unit);
    world.wait_status(TestStatus::Failed);
    let registry = Registry::new(world.database.clone());
    let register = || registry.register(&world.worktree, world.caller.uid, world.caller.gid);
    let candidate = register().unwrap();
    let retry = || {
        world.lifecycle.retry(
            RetryTest {
                supervised_check: None,
                mode: devcoordinator2_api::params::StartMode::Attach,
                replace_run_id: None,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
                path: candidate.worktree_path.clone(),
                test: Some("all".into()),
                run_id: failed.run_id.clone(),
                check: "unit".into(),
            },
            &world.caller,
        )
    };
    let owner = world.database.persistence().acquire(Lane::Write).unwrap();
    let held = owner.unchecked_transaction().unwrap();
    held.query_row(
        "SELECT pg_advisory_xact_lock(29162844963183719)",
        [],
        |_| Ok(()),
    )
    .unwrap();
    let refusals = [
        register().unwrap_err(),
        world.try_start().unwrap_err(),
        retry().unwrap_err(),
    ];
    held.rollback().unwrap();
    for error in refusals {
        assert_eq!(error.code, ErrorCode::Busy, "{error:?}");
        assert!(error.detail.is_empty());
        let guidance = error.recovery.unwrap();
        assert_eq!(
            guidance.state.as_deref(),
            Some("repository_registration_busy")
        );
        assert_eq!(
            guidance.repository_id.as_ref(),
            Some(&candidate.repository_id)
        );
        assert!(guidance.retryable && guidance.safe_to_continue && guidance.run_id.is_none());
    }
    assert_eq!(world.lifecycle.admission_status().unwrap().active_count, 0);
    assert_eq!(world.wait_status(TestStatus::Failed).run_id, failed.run_id);
    // Another admission is a reader of the relocation fence. Bound
    // registrations can proceed beside it, while identity allocation still
    // requires an exclusive transaction and replacement checkouts fail.
    let fresh = world._temporary.path().join("unregistered");
    std::fs::create_dir(&fresh).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "--quiet"])
            .current_dir(&fresh)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .status()
            .unwrap()
            .success()
    );
    let first_bind = || registry.register(&fresh, world.caller.uid, world.caller.gid);
    let prior = world.registration_counts();
    let shared = owner.unchecked_transaction().unwrap();
    shared
        .query_row(
            "SELECT pg_advisory_xact_lock_shared(29162844963183719)",
            [],
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(first_bind().unwrap_err().code, ErrorCode::Busy);
    assert_eq!(world.registration_counts(), prior);
    assert_eq!(register().unwrap(), candidate);
    let retried = retry().unwrap();
    assert_eq!(retried.origin_run_id.as_ref(), Some(&failed.run_id));
    world.systemd.finish(&retried.unit);
    world.wait_status(TestStatus::Passed);
    let next = world.start();
    world.systemd.finish(&next.unit);
    world.wait_status(TestStatus::Passed);
    let marker = world.worktree.join(".git");
    let saved = world._temporary.path().join("registered-git");
    std::fs::rename(&marker, &saved).unwrap();
    std::fs::rename(fresh.join(".git"), &marker).unwrap();
    assert_eq!(
        register().unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    std::fs::rename(&marker, fresh.join(".git")).unwrap();
    std::fs::rename(saved, &marker).unwrap();
    assert_eq!(world.registration_counts(), prior);
    shared.rollback().unwrap();
    assert!(first_bind().unwrap().registered);
    assert_eq!(register().unwrap(), candidate);
}

#[test]
fn lifecycle_completes_cancels_supersedes_lists_and_retries() {
    let world = LifecycleWorld::new();
    let first = world.start();
    let running = world
        .lifecycle
        .status(world.worktree.to_str().unwrap(), &world.caller)
        .unwrap();
    assert_eq!(running.status, TestStatus::Running);
    assert_eq!(running.check_summary.as_ref().unwrap()["passed"], 1);
    assert!(running.capacity.is_some());
    world.systemd.finish(&first.unit);
    let passed = world.wait_status(TestStatus::Passed);
    assert_eq!(passed.stdout_bytes_observed, 0);
    assert_eq!(
        passed.checks.as_ref().unwrap()[0].status,
        devcoordinator2_api::results::LeafStatus::Passed
    );
    assert_eq!(world.lifecycle.list_current().unwrap().runs.len(), 1);

    let cancelled = world.start();
    let stopped = world
        .lifecycle
        .stop(
            world.worktree.to_str().unwrap(),
            Some("owner requested stop".into()),
            &world.caller,
        )
        .unwrap();
    assert!(matches!(
        stopped,
        StopTest::Cancelled {
            status: TestStatus::Cancelled,
            ..
        }
    ));
    assert_eq!(
        world.wait_status(TestStatus::Cancelled).run_id,
        cancelled.run_id
    );

    let superseded = world.start();
    let successor = world.replace(&superseded);
    assert_eq!(superseded.superseded_run_id, None);
    assert_ne!(superseded.run_id, successor.run_id);
    assert_eq!(
        successor.superseded_run_id.as_deref(),
        Some(superseded.run_id.as_str())
    );
    assert!(world.systemd.stops.load(Ordering::SeqCst) >= 2);
    world.systemd.finish(&successor.unit);
    world.wait_status(TestStatus::Passed);

    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let failed = world.start();
    world.systemd.finish(&failed.unit);
    world.wait_status(TestStatus::Failed);
    let retry = world
        .lifecycle
        .retry(
            RetryTest {
                supervised_check: None,
                mode: devcoordinator2_api::params::StartMode::Attach,
                replace_run_id: None,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
                path: world.worktree.to_string_lossy().into_owned(),
                test: Some("all".into()),
                run_id: failed.run_id.clone(),
                check: "unit".into(),
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(retry.proof, ApiProofKind::Retry);
    assert_eq!(retry.origin_run_id.as_deref(), Some(failed.run_id.as_str()));
    world.systemd.finish(&retry.unit);
    world.wait_status(TestStatus::Passed);
    assert!(TestRunStore.read_history(&world.worktree).unwrap().len() >= 5);
    let events = world.events.lock().unwrap();
    assert!(events.iter().any(|event| event.kind == "test.started"));
    assert!(events.iter().any(|event| {
        event.kind == "test.finished" && event.status == Some(TestStatus::Cancelled)
    }));
    drop(events);

    world.systemd.fail_spawn.store(true, Ordering::SeqCst);
    let failed_launch = world.lifecycle.start(
        StartTest {
            timed_checks: Vec::new(),
            supervised_check: None,
            targets: Vec::new(),
            cases: Default::default(),
            path: world.worktree.to_string_lossy().into_owned(),
            test: Some("all".into()),
            checks: Vec::new(),
            tier: ApiValidationTier::Release,
            mode: devcoordinator2_api::params::StartMode::Attach,
            replace_run_id: None,
            expected_worktree_id: None,
            wait_for_slot: true,
            deadline_at: None,
        },
        &world.caller,
    );
    assert_eq!(
        failed_launch.unwrap_err().code,
        devcoordinator2_api::ErrorCode::TestStartFailed
    );
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap_err()
            .code,
        devcoordinator2_api::ErrorCode::TestNotFound
    );

    world.systemd.fail_spawn.store(false, Ordering::SeqCst);
    world.systemd.fail_capture.store(true, Ordering::SeqCst);
    let stops_before = world.systemd.stops.load(Ordering::SeqCst);
    let capture_start = world.lifecycle.start(
        StartTest {
            timed_checks: Vec::new(),
            supervised_check: None,
            targets: Vec::new(),
            cases: Default::default(),
            path: world.worktree.to_string_lossy().into_owned(),
            test: Some("all".into()),
            checks: Vec::new(),
            tier: ApiValidationTier::Release,
            mode: devcoordinator2_api::params::StartMode::Attach,
            replace_run_id: None,
            expected_worktree_id: None,
            wait_for_slot: true,
            deadline_at: None,
        },
        &world.caller,
    );
    match capture_start {
        Ok(started) => {
            let failed = world.wait_status(TestStatus::Failed);
            assert_eq!(failed.run_id, started.run_id);
        }
        Err(error) => {
            assert_eq!(error.code, devcoordinator2_api::ErrorCode::TestStartFailed);
            world.wait_status(TestStatus::Failed);
        }
    }
    assert!(world.systemd.stops.load(Ordering::SeqCst) > stops_before);

    world.systemd.fail_capture.store(false, Ordering::SeqCst);
    world.systemd.mismatch_uid.store(true, Ordering::SeqCst);
    let mismatch = world.lifecycle.start(
        StartTest {
            timed_checks: Vec::new(),
            supervised_check: None,
            targets: Vec::new(),
            cases: Default::default(),
            path: world.worktree.to_string_lossy().into_owned(),
            test: Some("all".into()),
            checks: Vec::new(),
            tier: ApiValidationTier::Release,
            mode: devcoordinator2_api::params::StartMode::Attach,
            replace_run_id: None,
            expected_worktree_id: None,
            wait_for_slot: true,
            deadline_at: None,
        },
        &world.caller,
    );
    assert_eq!(
        mismatch.unwrap_err().code,
        devcoordinator2_api::ErrorCode::TestStartFailed
    );
    world.wait_status(TestStatus::Failed);
}

#[test]
fn lifecycle_provisions_private_ephemeral_postgres_and_removes_it_on_finish() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempdir().unwrap();
    let worktree = temporary.path().join("repository");
    std::fs::create_dir(&worktree).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&worktree)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        worktree.join(".devcoordinator.toml"),
        format!(
            r#"
schema=2
[test.database]
[[test.database.check]]
name="unit"
tier="release"
command=["true"]
[test.database.postgres]
image="postgres@sha256:{}"
user="app"
database="app_test"
"#,
            "a".repeat(64)
        ),
    )
    .unwrap();
    let state = temporary.path().join("state");
    let runtime = temporary.path().join("runtime");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&runtime).unwrap();
    let database = Database::open(state.join("authority.sqlite3")).unwrap();
    let config = Config {
        socket_path: runtime.join("daemon.sock"),
        sandbox_bridge_dir: std::path::PathBuf::from("/tmp/devcoordinator2-bridge"),
        state_dir: state,
        unit_prefix: "devcoordinator2-test".into(),
        slice_name: "devcoordinator2-tests.slice".into(),
        client_group: "clients".into(),
        port_range: (40000, 40100),
        base_domain: "example.test".into(),
        edge_uid: None,
        admin_emails: Vec::new(),
        telegram_token_file: None,
        telegram_api: "https://api.telegram.org".into(),
        bugs_dir: temporary.path().join("bugs"),
        compose_env_allowlist_file: None,
        compose_env_authorizations: HashSet::new(),
        codex_usage_sources_file: None,
        codex_usage_sources: Vec::new(),
    };
    let registry = Registry::new(database.clone());
    let capacity = CapacityBroker::new(database.clone(), config.capacity_socket_path()).unwrap();
    let logs = TestLogService::new(database.clone(), registry.clone());
    let systemd = Arc::new(FixtureSystemd::new());
    let docker = Arc::new(PostgresDocker::new());
    let containers = devcoordinator2_control::test_containers::TestContainerService::new(
        &config,
        database.clone(),
        docker.clone(),
        Arc::new(FixtureClock),
    );
    let lifecycle = TestLifecycle::with_adapters(
        config,
        database,
        registry,
        capacity.clone(),
        logs,
        systemd.clone(),
        docker.clone(),
        Arc::new(FixtureCommand::default()),
        TestRunStore,
        Arc::new(FixtureClock),
        Arc::new(FixtureMonotonic::new()),
        Arc::new(SequenceRandom(AtomicU64::new(0))),
        PathBuf::from("/fixture/devcoordinator2-executor"),
    )
    .unwrap();
    let caller = Caller {
        via_edge: false,
        pid: 1,
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        client_kind: devcoordinator2_api::ClientKind::Codex,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    };
    assert_ne!(caller.uid, 0, "PostgreSQL lifecycle fixture needs non-root");
    let (finished, completion) = std::sync::mpsc::channel();
    lifecycle.set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
        if event.kind == "test.finished" {
            finished.send(event.status).unwrap();
        }
    }));
    let started = lifecycle
        .start(
            StartTest {
                timed_checks: Vec::new(),
                supervised_check: None,
                targets: Vec::new(),
                cases: Default::default(),
                path: worktree.to_string_lossy().into_owned(),
                test: Some("database".into()),
                checks: Vec::new(),
                tier: ApiValidationTier::Release,
                mode: devcoordinator2_api::params::StartMode::Attach,
                replace_run_id: None,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
            },
            &caller,
        )
        .unwrap();
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 0);
    execute_admitted_database_setup(&capacity, &started, &worktree);
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 1);
    let plan = ExecutionPlan::from_json(
        &std::fs::read(worktree.join(".devcoordinator/test/current/check-plan.json")).unwrap(),
    )
    .unwrap();
    assert!(
        plan.checks
            .iter()
            .any(|check| check.phase == devcoordinator2_executor_protocol::CheckPhase::Cleanup)
    );
    let environment = worktree
        .join(".devcoordinator/test/current")
        .join(&plan.environment_files["unit"]);
    assert_eq!(
        std::fs::metadata(&environment)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let private_environment = std::fs::read_to_string(&environment).unwrap();
    assert!(private_environment.contains("PGPASSWORD"));
    assert!(
        !std::fs::read_to_string(worktree.join(".devcoordinator/test/current/env"))
            .unwrap()
            .contains("PGPASSWORD")
    );
    let summary = lifecycle
        .status(worktree.to_str().unwrap(), &caller)
        .unwrap();
    let public = serde_json::to_string(&summary).unwrap();
    assert!(!public.contains("PGPASSWORD"));
    assert!(!public.contains("postgresql://"));

    systemd.finish(&started.unit);
    assert_eq!(
        completion.recv_timeout(Duration::from_secs(3)).unwrap(),
        Some(TestStatus::Passed)
    );
    assert_eq!(
        lifecycle
            .status(worktree.to_str().unwrap(), &caller)
            .unwrap()
            .status,
        TestStatus::Passed
    );
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    let result = containers
        .inspect(
            devcoordinator2_api::test_containers::ContainerReference {
                path: worktree.to_string_lossy().into_owned(),
                run_id: started.run_id.clone(),
                check: docker.labels.lock().unwrap()["devcoordinator2.check"].clone(),
                container_id: "d".repeat(64),
            },
            &caller,
        )
        .expect(
            "shared fixture ownership must remain inspectable through the supported container API",
        );
    assert_eq!(
        result.record.cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete,
    );
}

fn shared_postgres_world(docker: Arc<PostgresDocker>) -> LifecycleWorld {
    shared_postgres_world_with_clock(docker, Arc::new(FixtureClock))
}

fn shared_postgres_world_with_clock(
    docker: Arc<PostgresDocker>,
    clock: Arc<dyn Clock>,
) -> LifecycleWorld {
    let world = LifecycleWorld::with_docker_clock(docker, clock);
    let path = world.worktree.join(".devcoordinator.toml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    config.push_str(
        "\n[test.all.postgres]\nimage=\"postgres:18\"\nuser=\"app\"\ndatabase=\"app_test\"\n",
    );
    std::fs::write(path, config).unwrap();
    world
}

fn shared_postgres_reference(
    world: &LifecycleWorld,
    docker: &PostgresDocker,
    run: &TestStarted,
) -> devcoordinator2_api::test_containers::ContainerReference {
    devcoordinator2_api::test_containers::ContainerReference {
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: run.run_id.clone(),
        check: docker.labels.lock().unwrap()["devcoordinator2.check"].clone(),
        container_id: "d".repeat(64),
    }
}

#[test]
fn shared_postgres_image_metadata_does_not_change_ownership_or_escape_inspection() {
    let docker = Arc::new(PostgresDocker::new());
    *docker.image_labels.lock().unwrap() = BTreeMap::from([
        ("maintainer".into(), "unpublished-image-metadata".into()),
        (
            "org.opencontainers.image.description".into(),
            "fixture image description".into(),
        ),
    ]);
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let inspected = world.containers.inspect(reference.clone(), &world.caller);
    if inspected.is_err() {
        docker.image_labels.lock().unwrap().clear();
    }
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    let inspected =
        inspected.expect("unmanaged image metadata must not invalidate daemon ownership");
    assert_eq!(
        inspected.inspection.as_ref().unwrap().labels,
        inspected.record.labels
    );
    assert!(
        !serde_json::to_string(&inspected)
            .unwrap()
            .contains("unpublished-image-metadata")
    );
    assert!(!docker.present.load(Ordering::SeqCst));
    assert_eq!(
        world
            .containers
            .inspect(reference, &world.caller)
            .unwrap()
            .record
            .cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete
    );
    let normal = world
        .containers
        .inspect(
            shared_postgres_reference(&world, &docker, &started),
            &world.caller,
        )
        .unwrap();
    assert!(
        normal.record.diagnostic.is_none(),
        "a running fixture cleaned up normally must not create a failure diagnostic"
    );
    assert_eq!(docker.captured.load(Ordering::SeqCst), 0);
}

#[test]
fn native_container_image_metadata_keeps_create_inspect_and_cleanup_owned() {
    let docker = Arc::new(PostgresDocker::new());
    docker
        .image_labels
        .lock()
        .unwrap()
        .insert("maintainer".into(), "unpublished-image-metadata".into());
    let world = LifecycleWorld::with_docker(docker.clone());
    let started = world.start();
    let created = world.containers.create(
        devcoordinator2_api::test_containers::ContainerCreate {
            path: world.worktree.to_string_lossy().into_owned(),
            run_id: started.run_id.clone(),
            check: "unit".into(),
            image: "postgres:18".into(),
            command: vec!["true".into()],
        },
        &world.caller,
    );
    let reference = devcoordinator2_api::test_containers::ContainerReference {
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: started.run_id.clone(),
        check: "unit".into(),
        container_id: "d".repeat(64),
    };
    if created.is_err() {
        docker.image_labels.lock().unwrap().clear();
    }
    // Publish a coherent successful exit before the lifecycle observer sees it.
    *docker.diagnostic_logs.lock().unwrap() = "expected successful finite output".into();
    docker.oom_killed.store(false, Ordering::SeqCst);
    docker.container_exit_code.store(0, Ordering::SeqCst);
    docker.exited.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    world.wait_status(if created.is_ok() {
        TestStatus::Passed
    } else {
        TestStatus::Failed
    });
    // The terminal summary follows owned cleanup and release of its operation
    // lease. Exercise idempotent retry without racing that valid cleanup.
    let cleaned = world.containers.retry(reference, &world.caller).unwrap();
    let created = created.expect("native container creation must accept unrelated image metadata");
    assert_eq!(
        created.inspection.as_ref().unwrap().labels,
        created.record.labels
    );
    assert!(
        !serde_json::to_string(&created)
            .unwrap()
            .contains("unpublished-image-metadata")
    );
    assert_eq!(
        cleaned.record.cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete
    );
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    assert!(cleaned.record.diagnostic.is_none());
    assert_eq!(docker.captured.load(Ordering::SeqCst), 0);
}

#[test]
fn container_image_metadata_never_relaxes_authority_labels_or_diagnostic_projection() {
    for drift in ["extra", "changed", "missing"] {
        let docker = Arc::new(PostgresDocker::new());
        let world = LifecycleWorld::with_docker(docker.clone());
        let started = world.start();
        let created = world
            .containers
            .create(
                devcoordinator2_api::test_containers::ContainerCreate {
                    path: world.worktree.to_string_lossy().into_owned(),
                    run_id: started.run_id.clone(),
                    check: "unit".into(),
                    image: "postgres:18".into(),
                    command: vec!["true".into()],
                },
                &world.caller,
            )
            .unwrap();
        let reference = devcoordinator2_api::test_containers::ContainerReference {
            path: world.worktree.to_string_lossy().into_owned(),
            run_id: started.run_id.clone(),
            check: "unit".into(),
            container_id: created.record.container_id,
        };
        match drift {
            "extra" => {
                docker.image_labels.lock().unwrap().insert(
                    "devcoordinator2.unexpected".into(),
                    "unpublished-authority-metadata".into(),
                );
            }
            "changed" => {
                docker.labels.lock().unwrap().insert(
                    "devcoordinator2.owner".into(),
                    "unpublished-authority-metadata".into(),
                );
            }
            "missing" => {
                docker
                    .labels
                    .lock()
                    .unwrap()
                    .remove("devcoordinator2.owner");
            }
            _ => unreachable!(),
        }
        let inspected = world.containers.inspect(reference.clone(), &world.caller);
        let rejected = world
            .containers
            .remove(reference.clone(), &world.caller)
            .unwrap();
        let untouched = docker.present.load(Ordering::SeqCst);
        *docker.labels.lock().unwrap() = created.record.labels;
        docker.image_labels.lock().unwrap().clear();
        world.containers.retry(reference, &world.caller).unwrap();
        world.systemd.finish(&started.unit);
        world.wait_status(TestStatus::Passed);
        assert!(
            inspected.is_err(),
            "authority drift {drift} must refuse owned inspection"
        );
        assert_eq!(
            rejected.record.cleanup_status,
            devcoordinator2_api::test_containers::ContainerCleanupStatus::Failed
        );
        assert!(
            untouched,
            "authority drift {drift} must not authorize removal"
        );
        assert!(
            rejected.inspection.is_none(),
            "unverified authority must not appear as an owned diagnostic inspection"
        );
        assert!(
            !serde_json::to_string(&rejected)
                .unwrap()
                .contains("unpublished-authority-metadata")
        );
    }
}

#[test]
fn shared_postgres_timeout_after_delete_proves_absence_and_keeps_an_idempotent_receipt() {
    use devcoordinator2_api::test_containers::ContainerCleanupStatus;
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    assert!(
        world
            .containers
            .inspect(reference.clone(), &world.caller)
            .unwrap()
            .inspection
            .is_some()
    );
    let protected = world
        .containers
        .retry(reference.clone(), &world.caller)
        .expect_err("a live fixture lease must protect its container");
    assert!(protected.message.contains("active fixture lease"));
    assert!(
        protected
            .recovery
            .is_none_or(|recovery| !recovery.retryable),
        "active fixture use must not be confused with a concurrent cleanup operation"
    );
    assert_eq!(docker.removed.load(Ordering::SeqCst), 0);
    docker.timeout_after_remove.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    let summary = world.wait_status(TestStatus::Passed);
    assert_eq!(
        summary.container_cleanup_status,
        Some(ContainerCleanupStatus::Complete)
    );
    let receipt = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap()
        .record;
    assert_eq!(receipt.cleanup_status, ContainerCleanupStatus::Complete);
    assert_eq!(receipt.cleanup_attempts.len(), 1);
    assert!(
        receipt.cleanup_attempts[0]
            .stderr
            .as_ref()
            .unwrap()
            .contains("TimedOut")
    );
    assert!(
        !serde_json::to_string(&receipt)
            .unwrap()
            .contains("POSTGRES_PASSWORD")
    );
    let repeated = world
        .containers
        .retry(reference, &world.caller)
        .unwrap()
        .record;
    assert_eq!(repeated, receipt);
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
}

#[test]
fn shared_postgres_unexpected_exit_retains_private_bounded_diagnostics() {
    use devcoordinator2_api::test_containers::ContainerCleanupStatus;

    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let logs = "postgres runtime failure\nsecret=must-stay-private\n€ diagnostic\n";
    docker.exit_unexpectedly(true, logs);
    world.systemd.finish(&started.unit);
    let summary = world.wait_status(TestStatus::Passed);
    assert_eq!(
        summary.container_cleanup_status,
        Some(ContainerCleanupStatus::Complete)
    );

    let observed = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(
        observed.record.cleanup_status,
        ContainerCleanupStatus::Complete
    );
    assert_eq!(observed.record.solver_exit_code, Some(1));
    assert_eq!(observed.record.oom_killed, Some(true));
    let diagnostic = observed
        .record
        .diagnostic
        .as_ref()
        .expect("unexpected fixture exit must retain bounded diagnostics");
    assert_eq!(diagnostic.bytes, logs.len() as u64);
    assert!(!diagnostic.truncated);
    assert_eq!(
        diagnostic.sha256,
        lower_hex(&Sha256::digest(logs.as_bytes()))
    );
    assert_eq!(
        diagnostic.reference,
        format!("diagnostics/{}.log", observed.record.owner_token)
    );
    assert!(
        !serde_json::to_string(&observed)
            .unwrap()
            .contains("must-stay-private"),
        "raw container logs must not cross the exact-owner metadata response"
    );

    let request = devcoordinator2_api::test_containers::ContainerDiagnosticRequest {
        path: reference.path.clone(),
        run_id: reference.run_id.clone(),
        check: reference.check.clone(),
        container_id: reference.container_id.clone(),
        byte_offset: 0,
        max_bytes: 19,
    };
    let mut cursor = request.clone();
    let mut retrieved = String::new();
    loop {
        let content = world
            .containers
            .diagnostic(cursor.clone(), &world.caller)
            .unwrap();
        assert!(content.text.len() <= request.max_bytes as usize);
        assert_eq!(content.diagnostic, *diagnostic);
        retrieved.push_str(&content.text);
        match content.next_byte_offset {
            Some(offset) => cursor.byte_offset = offset,
            None => break,
        }
    }
    assert_eq!(retrieved, logs);
    let mut invalid = request.clone();
    invalid.byte_offset = logs.find('€').unwrap() as u32 + 1;
    assert_eq!(
        world
            .containers
            .diagnostic(invalid, &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    let mut invalid = request.clone();
    invalid.max_bytes = 49_153;
    assert_eq!(
        world
            .containers
            .diagnostic(invalid, &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::ParamsInvalid
    );
    let repeated = world
        .containers
        .retry(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(repeated.record, observed.record);
    assert_eq!(docker.captured.load(Ordering::SeqCst), 1);

    let artifact = world
        .worktree
        .join(".devcoordinator/test/containers/receipts")
        .join(&started.run_id)
        .join(&diagnostic.reference);
    std::fs::write(&artifact, logs.replace("runtime", "changed")).unwrap();
    assert_eq!(
        world
            .containers
            .diagnostic(request.clone(), &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::TestLogUnavailable,
        "changed evidence must fail its recorded hash"
    );
    std::fs::remove_file(&artifact).unwrap();
    std::os::unix::fs::symlink(world.worktree.join(".devcoordinator.toml"), &artifact).unwrap();
    assert_eq!(
        world
            .containers
            .diagnostic(request.clone(), &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::TestLogUnavailable,
        "retained diagnostic reads must refuse symlinks"
    );
    let mut foreign_read = request;
    foreign_read.check = "shared-foreign".into();
    assert!(
        world
            .containers
            .diagnostic(foreign_read, &world.caller)
            .is_err(),
        "a different check cannot read another fixture's retained bytes"
    );

    let mut foreign = reference;
    foreign.check = "shared-foreign".into();
    assert!(
        world.containers.inspect(foreign, &world.caller).is_err(),
        "a different check cannot read another fixture's retained diagnostics"
    );
}

#[test]
fn shared_postgres_capture_failure_keeps_the_exact_fixture_for_retry() {
    use devcoordinator2_api::test_containers::{
        ContainerCleanupStatus, ContainerDiagnosticRequest,
    };
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    docker.exit_unexpectedly(false, "postgres failure retained after retry\n");
    docker.container_exit_code.store(0, Ordering::SeqCst);
    docker.fail_capture.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Failed);
    let pending = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(
        pending.record.cleanup_status,
        ContainerCleanupStatus::Pending
    );
    assert!(pending.record.diagnostic.is_none());
    assert!(pending.record.cleanup_attempts.last().unwrap().retryable);
    assert!(
        pending
            .record
            .cleanup_attempts
            .last()
            .unwrap()
            .stderr
            .as_deref()
            .unwrap()
            .contains("diagnostic capture")
    );
    assert!(docker.present.load(Ordering::SeqCst));
    assert_eq!(docker.removed.load(Ordering::SeqCst), 0);

    docker.fail_capture.store(false, Ordering::SeqCst);
    let complete = world
        .containers
        .retry(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(
        complete.record.cleanup_status,
        ContainerCleanupStatus::Complete
    );
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    let read = world
        .containers
        .diagnostic(
            ContainerDiagnosticRequest {
                path: reference.path,
                run_id: reference.run_id,
                check: reference.check,
                container_id: reference.container_id,
                byte_offset: 0,
                max_bytes: 1024,
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(read.text, "postgres failure retained after retry\n");
    assert_eq!(complete.record.oom_killed, Some(false));
    assert_eq!(complete.record.solver_exit_code, Some(0));
}

#[test]
fn shared_postgres_failed_cleanup_survives_replacement_and_refuses_a_reused_name() {
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    with_admitted_database(
        &world.capacity,
        &started,
        &world.worktree,
        Some(&|| {
            docker.fail_remove.store(true, Ordering::SeqCst);
            *docker.diagnostic_logs.lock().unwrap() =
                "2026-12-22 12:01:02.321 UTC [81] FATAL:  sorry, too many clients already\n".into();
        }),
        |(cleanup, ok)| {
            assert!(!ok);
            verify_failed_cleanup_after_replacement(&world, &docker, &started, &cleanup);
        },
    );
}

fn verify_failed_cleanup_after_replacement(
    world: &LifecycleWorld,
    docker: &PostgresDocker,
    started: &TestStarted,
    cleanup: &str,
) {
    use devcoordinator2_api::test_containers::ContainerCleanupStatus;
    let reference = shared_postgres_reference(world, docker, started);
    let observation = private_database_observation(&world.worktree, cleanup);
    assert_eq!(observation["first_error"], "connections_full");
    world.systemd.finish(&started.unit);
    let summary = world.wait_status(TestStatus::Failed);
    assert_eq!(
        private_database_observation(&world.worktree, cleanup),
        observation
    );
    assert_eq!(
        summary.container_cleanup_status,
        Some(ContainerCleanupStatus::Failed)
    );
    let failed = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert!(failed.inspection.is_some());
    assert_eq!(failed.record.cleanup_status, ContainerCleanupStatus::Failed);

    let replacement = world.start();
    assert_ne!(replacement.run_id, started.run_id);
    assert_eq!(
        world
            .containers
            .inspect(reference.clone(), &world.caller)
            .unwrap()
            .record,
        failed.record,
        "replacing current must not erase ownership or its failed receipt"
    );
    docker.fail_remove.store(false, Ordering::SeqCst);
    docker.reused_name.store(true, Ordering::SeqCst);
    let reused = world
        .containers
        .retry(reference.clone(), &world.caller)
        .unwrap();
    assert_ne!(
        reused.record.cleanup_status,
        ContainerCleanupStatus::Complete
    );
    assert!(
        reused.inspection.is_none(),
        "the exact ID is absent even though its old name was reused"
    );
    docker.reused_name.store(false, Ordering::SeqCst);
    let cleaned = world
        .containers
        .retry(reference.clone(), &world.caller)
        .unwrap()
        .record;
    assert_eq!(cleaned.cleanup_status, ContainerCleanupStatus::Complete);
    assert!(cleaned.cleanup_attempts.len() > failed.record.cleanup_attempts.len());
    let attempts = docker.removed.load(Ordering::SeqCst);
    assert_eq!(
        world
            .containers
            .retry(reference, &world.caller)
            .unwrap()
            .record,
        cleaned
    );
    assert_eq!(docker.removed.load(Ordering::SeqCst), attempts);
    world.systemd.finish(&replacement.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn shared_postgres_restart_recovers_failed_cleanup_without_pool_memory() {
    use devcoordinator2_api::test_containers::ContainerCleanupStatus;
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    docker.fail_remove.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Failed);
    docker.fail_remove.store(false, Ordering::SeqCst);
    world.lifecycle.recover().unwrap();
    let record = world
        .containers
        .inspect(reference, &world.caller)
        .unwrap()
        .record;
    assert_eq!(record.cleanup_status, ContainerCleanupStatus::Complete);
    assert!(!docker.present.load(Ordering::SeqCst));
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap()
            .status,
        TestStatus::Failed,
        "cleanup recovery must preserve the original failed run result"
    );
}

#[test]
fn shared_postgres_inspection_stays_available_while_docker_cleanup_is_stalled() {
    use devcoordinator2_control::persistence::Lane;
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    *docker.removal_gate.lock().unwrap() = Some(gate.clone());
    world.systemd.finish(&started.unit);
    let state = gate.0.lock().unwrap();
    let (state, timeout) = gate
        .1
        .wait_timeout_while(state, Duration::from_secs(3), |state| !state.0)
        .unwrap();
    assert!(
        !timeout.timed_out(),
        "cleanup did not reach the Docker boundary"
    );
    drop(state);
    world
        .database
        .transaction(|connection| {
            connection.execute("DELETE FROM worktree_native_identities", [])?;
            connection.execute("DELETE FROM repository_native_identities", [])?;
            Ok(())
        })
        .unwrap();
    let held_writes = (0..world.database.persistence().pool(Lane::Write).max_size())
        .map(|_| world.database.persistence().acquire(Lane::Write).unwrap())
        .collect::<Vec<_>>();
    let retry_service = world.containers.clone();
    let retry_caller = world.caller.clone();
    let retry_reference = reference.clone();
    let (retry_sent, retry_received) = std::sync::mpsc::channel();
    let retrying = std::thread::spawn(move || {
        let _ = retry_sent.send(retry_service.retry(retry_reference, &retry_caller));
    });
    let service = world.containers.clone();
    let caller = world.caller.clone();
    let (sent, received) = std::sync::mpsc::channel();
    let inspection = std::thread::spawn(move || {
        let _ = sent.send(service.inspect(reference, &caller));
    });
    let result = received.recv_timeout(Duration::from_secs(2));
    let retry = retry_received.recv_timeout(Duration::from_secs(2));
    drop(held_writes);
    // Always release the disposable Docker fixture, including a failed check.
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    inspection.join().unwrap();
    retrying.join().unwrap();
    let result = result
        .expect("a stalled Docker removal must not hold the metadata lock")
        .unwrap();
    assert!(result.inspection.is_some());
    assert_eq!(
        world.registration_counts(),
        [1, 1, 0, 0],
        "inspection and cleanup observation never pin an upgraded source"
    );
    world.wait_status(TestStatus::Passed);
    let error = retry
        .expect("concurrent cleanup observation must remain bounded")
        .expect_err("active cleanup must be reported as transient progress");
    let recovery = error
        .recovery
        .expect("cleanup progress needs structured recovery");
    assert!(
        recovery.retryable && !recovery.waitable,
        "an exclusive cleanup operation is not a terminal fixture lease"
    );
    assert_eq!(
        recovery.state.as_deref(),
        Some("container_operation_in_progress")
    );
}

// Other tests fork subprocesses. Wait for any descriptor inherited before
// exec to close while establishing the fixture, before releasing the gate.
#[cfg(target_os = "linux")]
fn acquire_cleanup_fixture_lock(file: &std::fs::File) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return,
            Err(rustix::io::Errno::WOULDBLOCK) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1))
            }
            value => panic!("cleanup fixture could not acquire its lock: {value:?}"),
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn shared_postgres_owned_cleanup_observes_complete_without_repeating_an_admitted_operation() {
    use std::os::unix::fs::OpenOptionsExt;
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let record = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap()
        .record;
    let path = world
        .worktree
        .join(".devcoordinator/test/containers/pending")
        .join(&started.run_id);
    let operation = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.join(format!("{}.operation", record.owner_token)))
        .unwrap();
    rustix::fs::flock(
        &operation,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )
    .unwrap();
    let mut activity = FixtureFileEvents::watch_closes(
        &path.join(format!("{}.operation", record.owner_token)),
        false,
    );
    world.systemd.finish(&started.unit);
    let active_use =
        std::fs::File::open(path.join(format!("{}.lease", record.owner_token))).unwrap();
    acquire_cleanup_fixture_lock(&active_use);
    // An already-admitted peer owns both leases, performs the real adapter
    // cleanup, and publishes its receipt before releasing its operation lease.
    // Observe the rejected mutation attempt and then the owned caller's
    // coalescing probe before publishing the peer's settled outcome.
    activity.wait_for_closes(2);
    docker
        .remove_container_verified_named(
            &ExactContainerId::parse(reference.container_id.clone()).unwrap(),
            &record.name,
            true,
        )
        .unwrap();
    let directory = std::fs::File::open(&path).unwrap();
    rustix::fs::flock(&directory, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let mut records = TestRunStore.read_container_records(&directory).unwrap();
    records[0].cleanup_status =
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete;
    records[0].cleanup_attempts.push(
        devcoordinator2_api::test_containers::ContainerCleanupAttempt {
            attempt: 1,
            attempted_at: "2026-09-04T00:00:00Z".into(),
            status: devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete,
            stderr: None,
            stderr_bytes: 0,
            exit_code: None,
            signal: None,
            retryable: false,
        },
    );
    TestRunStore
        .write_container_records(&directory, &records, world.caller.uid, world.caller.gid)
        .unwrap();
    rustix::fs::flock(&directory, rustix::fs::FlockOperation::Unlock).unwrap();
    world.wait_status(TestStatus::Passed);
    assert_eq!(
        docker.removed.load(Ordering::SeqCst),
        1,
        "coalescing must not issue a second removal"
    );
    assert!(!docker.present.load(Ordering::SeqCst));
    drop(active_use);
    drop(operation);
}

#[cfg(target_os = "linux")]
fn exercise_owned_cleanup_metadata_contention(after_mutation: bool) {
    let docker = Arc::new(PostgresDocker::new());
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let clock = Arc::new(FinalizationClock {
        armed: AtomicBool::new(false),
        gate: gate.clone(),
    });
    let world = shared_postgres_world_with_clock(docker.clone(), clock.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    if after_mutation {
        clock.armed.store(true, Ordering::SeqCst);
    } else {
        *world.systemd.finalization_gate.lock().unwrap() = Some(gate.clone());
    }
    world.systemd.finish(&started.unit);
    let state = gate.0.lock().unwrap();
    let (state, timeout) = gate
        .1
        .wait_timeout_while(state, Duration::from_secs(3), |state| !state.0)
        .unwrap();
    assert!(
        !timeout.timed_out(),
        "owned cleanup did not reach its metadata barrier"
    );
    drop(state);
    assert_eq!(
        docker.removed.load(Ordering::SeqCst),
        u64::from(after_mutation)
    );
    let directory_path = world
        .worktree
        .join(".devcoordinator/test/containers/pending")
        .join(&started.run_id);
    let directory = std::fs::File::open(&directory_path).unwrap();
    acquire_cleanup_fixture_lock(&directory);
    let mut activity = FixtureFileEvents::watch_closes(&directory_path, true);
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    // A closed directory descriptor proves the contending metadata attempt
    // returned before the injected transaction is made available.
    activity.wait_for_closes(1);
    assert_eq!(
        docker.removed.load(Ordering::SeqCst),
        u64::from(after_mutation)
    );
    rustix::fs::flock(&directory, rustix::fs::FlockOperation::Unlock).unwrap();
    world.wait_status(TestStatus::Passed);
    assert_eq!(
        docker.removed.load(Ordering::SeqCst),
        1,
        "metadata contention must never repeat a settled Docker mutation"
    );
    assert!(!docker.present.load(Ordering::SeqCst));
}

#[cfg(target_os = "linux")]
#[test]
fn shared_postgres_owned_cleanup_waits_for_metadata_before_mutation() {
    exercise_owned_cleanup_metadata_contention(false);
}

#[cfg(target_os = "linux")]
#[test]
fn shared_postgres_owned_cleanup_retains_the_observed_result_after_metadata_contention() {
    exercise_owned_cleanup_metadata_contention(true);
}

#[test]
fn shared_postgres_legacy_recovery_requires_the_retained_id_and_exact_fixture_binding() {
    let docker = Arc::new(PostgresDocker::new());
    docker
        .image_labels
        .lock()
        .unwrap()
        .insert("maintainer".into(), "unpublished-image-metadata".into());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let path = world
        .worktree
        .join(".devcoordinator/test/containers/pending")
        .join(&started.run_id)
        .join("container-lifecycle.json");
    std::fs::remove_file(path).unwrap();
    let mut foreign = reference.clone();
    foreign.check = "shared-foreign".into();
    assert!(world.containers.inspect(foreign, &world.caller).is_err());
    let recovered = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(
        recovered.inspection.as_ref().unwrap().labels,
        recovered.record.labels
    );
    assert!(
        !serde_json::to_string(&recovered)
            .unwrap()
            .contains("unpublished-image-metadata")
    );
    assert_eq!(recovered.record.container_id, reference.container_id);
    assert!(recovered.inspection.is_some());
    assert_eq!(docker.removed.load(Ordering::SeqCst), 0);
    assert!(
        world
            .containers
            .retry(reference.clone(), &world.caller)
            .is_err()
    );
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    let complete = world.containers.inspect(reference, &world.caller).unwrap();
    assert_eq!(
        complete.record.cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete
    );
}

#[test]
fn shared_postgres_typed_migration_and_expiry_never_restore_legacy_copies() {
    struct RetentionClock;
    impl Clock for RetentionClock {
        fn now_utc(&self) -> OffsetDateTime {
            datetime!(2026-11-14 00:00 UTC)
        }
    }
    let docker = Arc::new(PostgresDocker::new());
    let world = shared_postgres_world(docker.clone());
    let started = world.start();
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    let reference = shared_postgres_reference(&world, &docker, &started);
    let root = world.worktree.join(".devcoordinator/test/containers");
    let receipt = root
        .join("pending")
        .join(&started.run_id)
        .join("container-lifecycle.json");
    let legacy = serde_json::from_slice::<
        Vec<devcoordinator2_api::test_containers::TestContainerRecord>,
    >(&std::fs::read(&receipt).unwrap())
    .unwrap();
    let current = TestRunStore.open_current(&world.worktree).unwrap().unwrap();
    let retained_ids = vec![reference.container_id.clone(), "e".repeat(64)];
    TestRunStore
        .write_container_records(&current, &legacy, world.caller.uid, world.caller.gid)
        .unwrap();
    TestRunStore
        .write_containers(&current, &retained_ids, world.caller.uid, world.caller.gid)
        .unwrap();
    std::fs::remove_file(&receipt).unwrap();
    world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert!(
        TestRunStore
            .read_container_records(&current)
            .unwrap()
            .is_empty()
    );
    // A crash after durable copy and before retiring the old copy is safe to
    // resume even though the new canonical receipt already exists.
    TestRunStore
        .write_container_records(&current, &legacy, world.caller.uid, world.caller.gid)
        .unwrap();
    world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    assert!(
        TestRunStore
            .read_container_records(&current)
            .unwrap()
            .is_empty()
    );
    let legacy_ids: Vec<String> = serde_json::from_slice(
        &std::fs::read(
            world
                .worktree
                .join(".devcoordinator/test/current/containers.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        legacy_ids,
        vec!["e".repeat(64)],
        "only IDs with durable typed ownership may be retired"
    );
    docker.exit_unexpectedly(false, "owned diagnostic expires with its run\n");
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    let completed = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap();
    let diagnostic = completed.record.diagnostic.as_ref().unwrap();
    let path = root
        .join("receipts")
        .join(&started.run_id)
        .join(&diagnostic.reference);
    assert!(path.exists());
    let logs = TestLogService::with_clock(
        world.database.clone(),
        Registry::new(world.database.clone()),
        Arc::new(RetentionClock),
    );
    let mut cursor = None;
    for page in 0..200 {
        let step = logs
            .run_maintenance_step(cursor, 1, Duration::from_millis(100))
            .unwrap();
        assert!(step.report.errors.is_empty(), "{:?}", step.report.errors);
        if step.complete {
            break;
        }
        assert!(page < 199, "run retention did not finish");
        cursor = step.next_worktree_id;
    }
    assert!(
        world
            .containers
            .inspect(reference.clone(), &world.caller)
            .is_err(),
        "expired typed ownership must not be restored from current"
    );
    assert!(world.containers.retry(reference, &world.caller).is_err());
    assert!(
        !root.join("pending").join(&started.run_id).exists(),
        "an expired unrelated-ID request must not create empty ownership state"
    );
    assert!(!root.join("receipts").join(&started.run_id).exists());
}

#[test]
fn container_review_completed_receipt_survives_a_refused_start() {
    let docker = Arc::new(PostgresDocker::new());
    let world = LifecycleWorld::with_docker(docker.clone());
    let started = world.start();
    let created = world
        .containers
        .create(
            devcoordinator2_api::test_containers::ContainerCreate {
                path: world.worktree.to_string_lossy().into_owned(),
                run_id: started.run_id.clone(),
                check: "unit".into(),
                image: "postgres:18".into(),
                command: vec!["true".into()],
            },
            &world.caller,
        )
        .unwrap();
    let reference = devcoordinator2_api::test_containers::ContainerReference {
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: started.run_id.clone(),
        check: "unit".into(),
        container_id: created.record.container_id,
    };
    world
        .containers
        .remove(reference.clone(), &world.caller)
        .unwrap();
    let before = world
        .containers
        .inspect(reference.clone(), &world.caller)
        .unwrap()
        .record;
    assert_eq!(
        before.cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete
    );
    let operation = std::fs::File::open(
        world
            .worktree
            .join(".devcoordinator/test/containers/pending")
            .join(&started.run_id)
            .join(format!("{}.operation", before.owner_token)),
    )
    .unwrap();
    rustix::fs::flock(
        &operation,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )
    .unwrap();
    assert_eq!(
        world
            .containers
            .retry(reference.clone(), &world.caller)
            .unwrap()
            .record,
        before,
        "a completed receipt must be reusable without acquiring a redundant operation lease"
    );
    let refused = world
        .containers
        .start(reference.clone(), &world.caller)
        .is_err();
    let after = world
        .containers
        .inspect(reference, &world.caller)
        .unwrap()
        .record;
    drop(operation);
    world.systemd.finish(&started.unit);
    world.wait_status(if after.operation_failed {
        TestStatus::Failed
    } else {
        TestStatus::Passed
    });
    assert!(refused);
    assert_eq!(
        after, before,
        "a refused start must never rewrite completed cleanup evidence"
    );
}

#[test]
fn container_review_renamed_pending_intent_cannot_complete_while_its_container_exists() {
    let docker = Arc::new(PostgresDocker::new());
    let world = LifecycleWorld::with_docker(docker.clone());
    let started = world.start();
    let created = world
        .containers
        .create(
            devcoordinator2_api::test_containers::ContainerCreate {
                path: world.worktree.to_string_lossy().into_owned(),
                run_id: started.run_id.clone(),
                check: "unit".into(),
                image: "postgres:18".into(),
                command: vec!["true".into()],
            },
            &world.caller,
        )
        .unwrap();
    let mut reference = devcoordinator2_api::test_containers::ContainerReference {
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: started.run_id.clone(),
        check: "unit".into(),
        container_id: created.record.container_id,
    };
    world
        .containers
        .remove(reference.clone(), &world.caller)
        .unwrap();
    let directory = std::fs::File::open(
        world
            .worktree
            .join(".devcoordinator/test/containers/pending")
            .join(&started.run_id),
    )
    .unwrap();
    let mut records = TestRunStore.read_container_records(&directory).unwrap();
    records[0].container_id = "0".repeat(64);
    records[0].cleanup_status =
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Pending;
    records[0].cleanup_attempts.clear();
    TestRunStore
        .write_container_records(&directory, &records, world.caller.uid, world.caller.gid)
        .unwrap();
    docker.name.lock().unwrap().push_str("-renamed");
    docker
        .image_labels
        .lock()
        .unwrap()
        .insert("maintainer".into(), "unpublished-image-metadata".into());
    docker.present.store(true, Ordering::SeqCst);
    reference.container_id = "0".repeat(64);
    let attempted = world
        .containers
        .retry(reference, &world.caller)
        .unwrap()
        .record;
    let replacement = world.replace(&started);
    let leaked = docker.present.load(Ordering::SeqCst);
    docker.present.store(false, Ordering::SeqCst);
    world.systemd.finish(&replacement.unit);
    world.wait_status(TestStatus::Passed);
    assert!(
        leaked,
        "the mismatched owned candidate must remain untouched"
    );
    assert_ne!(
        attempted.cleanup_status,
        devcoordinator2_api::test_containers::ContainerCleanupStatus::Complete,
        "a matching-label candidate with a changed name is an unresolved obligation"
    );
}

#[test]
fn container_zero_intent_authority_drift_cannot_fall_through_legacy_cleanup() {
    let mut failures = Vec::new();
    for field in ["owner", "run", "worktree"] {
        for missing in [false, true] {
            let docker = Arc::new(PostgresDocker::new());
            let world = LifecycleWorld::with_docker(docker.clone());
            let started = world.start();
            let created = world
                .containers
                .create(
                    devcoordinator2_api::test_containers::ContainerCreate {
                        path: world.worktree.to_string_lossy().into_owned(),
                        run_id: started.run_id.clone(),
                        check: "unit".into(),
                        image: "postgres:18".into(),
                        command: vec!["true".into()],
                    },
                    &world.caller,
                )
                .unwrap();
            let reference = devcoordinator2_api::test_containers::ContainerReference {
                path: world.worktree.to_string_lossy().into_owned(),
                run_id: started.run_id.clone(),
                check: "unit".into(),
                container_id: created.record.container_id,
            };
            world.containers.remove(reference, &world.caller).unwrap();
            let directory = std::fs::File::open(
                world
                    .worktree
                    .join(".devcoordinator/test/containers/pending")
                    .join(&started.run_id),
            )
            .unwrap();
            let mut records = TestRunStore.read_container_records(&directory).unwrap();
            records[0].container_id = "0".repeat(64);
            records[0].cleanup_status =
                devcoordinator2_api::test_containers::ContainerCleanupStatus::Pending;
            records[0].cleanup_attempts.clear();
            TestRunStore
                .write_container_records(&directory, &records, world.caller.uid, world.caller.gid)
                .unwrap();
            let key = format!("devcoordinator2.{field}");
            if missing {
                docker.labels.lock().unwrap().remove(&key);
            } else {
                docker
                    .labels
                    .lock()
                    .unwrap()
                    .insert(key, "unrecognized-ownership-value".into());
            }
            docker.present.store(true, Ordering::SeqCst);
            if field == "worktree" {
                world.lifecycle.recover().unwrap();
            } else {
                world.replace(&started);
            }
            let protected = docker.present.load(Ordering::SeqCst);
            // Contain only this disposable simulated container, then stop the
            // fixture's current run before reporting every safe matrix result.
            docker.present.store(false, Ordering::SeqCst);
            world
                .lifecycle
                .stop(world.worktree.to_str().unwrap(), None, &world.caller)
                .unwrap();
            if !protected {
                failures.push(format!(
                    "{field}:{}",
                    if missing { "missing" } else { "changed" }
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "typed creation intents entered raw legacy removal: {failures:?}"
    );
}

#[test]
fn valid_unrecorded_legacy_containers_still_cleanup_in_their_canonical_scope() {
    for startup in [false, true] {
        let docker = Arc::new(PostgresDocker::new());
        let world = LifecycleWorld::with_docker(docker.clone());
        let started = world.start();
        world
            .containers
            .create(
                devcoordinator2_api::test_containers::ContainerCreate {
                    path: world.worktree.to_string_lossy().into_owned(),
                    run_id: started.run_id.clone(),
                    check: "unit".into(),
                    image: "postgres:18".into(),
                    command: vec!["true".into()],
                },
                &world.caller,
            )
            .unwrap();
        // Recreate the retained pre-typed contract only inside this isolated
        // fixture. No unresolved canonical ownership remains for its scope.
        std::fs::remove_dir_all(
            world
                .worktree
                .join(".devcoordinator/test/containers/pending")
                .join(&started.run_id),
        )
        .unwrap();
        if startup {
            world.lifecycle.recover().unwrap();
        } else {
            world.replace(&started);
        }
        let removed = !docker.present.load(Ordering::SeqCst);
        world
            .lifecycle
            .stop(world.worktree.to_str().unwrap(), None, &world.caller)
            .unwrap();
        assert!(
            removed,
            "valid unrecorded legacy cleanup was suppressed (startup={startup})"
        );
        assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn container_review_finalization_seals_new_creations_before_its_cleanup_snapshot() {
    let docker = Arc::new(PostgresDocker::new());
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let clock = Arc::new(FinalizationClock {
        armed: AtomicBool::new(false),
        gate: gate.clone(),
    });
    let world = LifecycleWorld::with_docker_clock(docker.clone(), clock.clone());
    let started = world.start();
    clock.armed.store(true, Ordering::SeqCst);
    world.systemd.finish(&started.unit);
    let state = gate.0.lock().unwrap();
    let (state, timeout) = gate
        .1
        .wait_timeout_while(state, Duration::from_secs(3), |state| !state.0)
        .unwrap();
    assert!(
        !timeout.timed_out(),
        "finalization did not reach the publication barrier"
    );
    drop(state);
    let created = world.containers.create(
        devcoordinator2_api::test_containers::ContainerCreate {
            path: world.worktree.to_string_lossy().into_owned(),
            run_id: started.run_id.clone(),
            check: "unit".into(),
            image: "postgres:18".into(),
            command: vec!["true".into()],
        },
        &world.caller,
    );
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    let terminal = world.wait_status(TestStatus::Passed);
    let stranded = docker.present.load(Ordering::SeqCst);
    if let Ok(created) = &created {
        world
            .containers
            .retry(
                devcoordinator2_api::test_containers::ContainerReference {
                    path: world.worktree.to_string_lossy().into_owned(),
                    run_id: started.run_id.clone(),
                    check: "unit".into(),
                    container_id: created.record.container_id.clone(),
                },
                &world.caller,
            )
            .unwrap();
    }
    assert!(
        !stranded || terminal.status != TestStatus::Passed,
        "a Passed run cannot miss a container created after its cleanup snapshot"
    );
    assert!(
        created.is_err(),
        "terminal finalization must close new creation admission"
    );
    assert!(
        !world
            .worktree
            .join(".devcoordinator/test/containers/pending")
            .join(&started.run_id)
            .exists(),
        "sealing a run with no containers must not allocate an ownership directory"
    );
}

#[test]
fn container_review_admitted_creation_remains_a_pending_obligation_during_finalization() {
    let docker = Arc::new(PostgresDocker::new());
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    *docker.creation_gate.lock().unwrap() = Some(gate.clone());
    let world = LifecycleWorld::with_docker(docker.clone());
    let started = world.start();
    let service = world.containers.clone();
    let caller = world.caller.clone();
    let params = devcoordinator2_api::test_containers::ContainerCreate {
        path: world.worktree.to_string_lossy().into_owned(),
        run_id: started.run_id.clone(),
        check: "unit".into(),
        image: "postgres:18".into(),
        command: vec!["true".into()],
    };
    let creation = std::thread::spawn(move || service.create(params, &caller));
    let state = gate.0.lock().unwrap();
    let (state, timeout) = gate
        .1
        .wait_timeout_while(state, Duration::from_secs(3), |state| !state.0)
        .unwrap();
    assert!(!timeout.timed_out());
    drop(state);
    world.systemd.finish(&started.unit);
    let terminal = world.wait_status(TestStatus::Failed);
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    let created = creation.join().unwrap().unwrap();
    assert_eq!(
        terminal.container_cleanup_status,
        Some(devcoordinator2_api::test_containers::ContainerCleanupStatus::Pending)
    );
    world
        .containers
        .retry(
            devcoordinator2_api::test_containers::ContainerReference {
                path: world.worktree.to_string_lossy().into_owned(),
                run_id: started.run_id.clone(),
                check: "unit".into(),
                container_id: created.record.container_id,
            },
            &world.caller,
        )
        .unwrap();
    assert!(!docker.present.load(Ordering::SeqCst));
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap()
            .status,
        TestStatus::Failed
    );
}

#[test]
fn work_context_recovery_skips_unavailable_worktree_and_records_interrupted_summary() {
    let temporary = tempdir().unwrap();
    let worktree = temporary.path().join("repository");
    std::fs::create_dir(&worktree).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&worktree)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .status()
            .unwrap()
            .success()
    );
    let state = temporary.path().join("state");
    let runtime = temporary.path().join("runtime");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&runtime).unwrap();
    let database = Database::open(state.join("authority.sqlite3")).unwrap();
    let config = Config {
        socket_path: runtime.join("daemon.sock"),
        sandbox_bridge_dir: std::path::PathBuf::from("/tmp/devcoordinator2-bridge"),
        state_dir: state,
        unit_prefix: "devcoordinator2-test".into(),
        slice_name: "devcoordinator2-tests.slice".into(),
        client_group: "clients".into(),
        port_range: (40000, 40100),
        base_domain: "example.test".into(),
        edge_uid: None,
        admin_emails: Vec::new(),
        telegram_token_file: None,
        telegram_api: "https://api.telegram.org".into(),
        bugs_dir: temporary.path().join("bugs"),
        compose_env_allowlist_file: None,
        compose_env_authorizations: HashSet::new(),
        codex_usage_sources_file: None,
        codex_usage_sources: Vec::new(),
    };
    let caller = Caller {
        via_edge: false,
        pid: 1,
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        client_kind: devcoordinator2_api::ClientKind::Other,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    };
    let registry = Registry::new(database.clone());
    let registered = registry
        .register(&worktree, caller.uid, caller.gid)
        .unwrap();
    let unavailable = temporary.path().join("unavailable-repository");
    std::fs::create_dir(&unavailable).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&unavailable)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .status()
            .unwrap()
            .success()
    );
    registry
        .register(&unavailable, caller.uid, caller.gid)
        .unwrap();
    std::fs::remove_dir_all(&unavailable).unwrap();
    let run_id = "t20260904T000000Z-aabbcc";
    let store = TestRunStore;
    let prepared = store
        .prepare(
            &worktree.canonicalize().unwrap(),
            run_id,
            caller.uid,
            caller.gid,
        )
        .unwrap();
    let mut summary = initial_summary(
        run_id,
        "all",
        "2026-09-04T00:00:00Z",
        caller.uid,
        "other",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    summary.work = devcoordinator2_api::ClientContext {
        work: Some(devcoordinator2_api::work_context::WorkContext::parse(r#"{"version":1,"native_project_id":"native-clock","thread_id":"thread-restore","outcome_id":"outcome-restore"}"#).unwrap()),
        ..Default::default()
    }.work_attribution();
    let expected_work = summary.work.clone();
    store
        .write_summary(&prepared.current, &summary, caller.uid, caller.gid)
        .unwrap();
    let systemd = Arc::new(FixtureSystemd::new());
    let unit = devcoordinator2_control::ids::unit_name(
        &config.unit_prefix,
        &registered.worktree_id,
        "stale",
    );
    systemd.seed_unit(&unit, caller.uid);
    let capacity = CapacityBroker::new(database.clone(), config.capacity_socket_path()).unwrap();
    let logs = TestLogService::new(database.clone(), registry.clone());
    let lifecycle = TestLifecycle::with_adapters(
        config,
        database,
        registry,
        capacity,
        logs,
        systemd.clone(),
        Arc::new(FixtureDocker),
        Arc::new(FixtureCommand::default()),
        store,
        Arc::new(FixtureClock),
        Arc::new(FixtureMonotonic::new()),
        Arc::new(SequenceRandom(AtomicU64::new(0))),
        PathBuf::from("/fixture/devcoordinator2-executor"),
    )
    .unwrap();
    lifecycle.recover().unwrap();
    let interrupted = lifecycle
        .status(worktree.to_str().unwrap(), &caller)
        .unwrap();
    assert_eq!(interrupted.status, TestStatus::Interrupted);
    assert_eq!(interrupted.work, expected_work);
    assert_eq!(
        interrupted.termination_reason,
        Some(devcoordinator2_api::results::RunTerminationReason::Interrupted)
    );
    assert_eq!(store.read_history(&worktree).unwrap().len(), 1);
    assert_eq!(
        store.read_history(&worktree).unwrap()[0].work,
        expected_work
    );
    assert!(systemd.stops.load(Ordering::SeqCst) >= 1);
}

#[test]
fn collected_unit_allows_its_live_reaper_to_finish_successfully() {
    let world = LifecycleWorld::new();
    let run = world.start();
    // Model systemd collecting the unit before systemd-run's wait completes.
    world.systemd.report_inactive.store(true, Ordering::SeqCst);
    world.lifecycle.reconcile_orphans().unwrap();
    world.lifecycle.reconcile_orphans().unwrap();
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    world.systemd.finish(&run.unit);
    let summary = world.wait_status(TestStatus::Passed);
    assert_eq!(summary.exit_code, Some(0));
    assert_eq!(summary.termination_reason, None);
}

#[test]
fn stalled_reaper_is_interrupted_after_the_completion_window() {
    let world = LifecycleWorld::new();
    let run = world.start();
    world.systemd.report_inactive.store(true, Ordering::SeqCst);
    world.lifecycle.reconcile_orphans().unwrap();
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    world.monotonic.advance.fetch_add(11, Ordering::SeqCst);
    world.lifecycle.reconcile_orphans().unwrap();
    world.wait_status(TestStatus::Interrupted);
    world.lifecycle.reconcile_orphans().unwrap();
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 1);
    assert_eq!(TestRunStore.read_history(&world.worktree).unwrap().len(), 1);
    world.systemd.report_inactive.store(false, Ordering::SeqCst);
    let next = world.start();
    assert!(next.superseded_run_id.is_none());
    assert_ne!(next.run_id, run.run_id);
    world.systemd.finish(&next.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn deferred_recovery_cannot_erase_newly_admitted_release_runs() {
    let world = LifecycleWorld::new();
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    *world.systemd.recovery_gate.lock().unwrap() = Some(gate.clone());
    let lifecycle = world.lifecycle.clone();
    let recovery = std::thread::spawn(move || lifecycle.recover());
    let (state, timeout) = gate
        .1
        .wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(5), |state| {
            !state.0
        })
        .unwrap();
    drop(state);
    let during = world.lifecycle.admission_status().unwrap();
    let attempt = world.lifecycle.start(
        StartTest {
            timed_checks: Vec::new(),
            supervised_check: None,
            targets: Vec::new(),
            cases: Default::default(),
            path: world.worktree.to_string_lossy().into_owned(),
            test: Some("all".into()),
            checks: Vec::new(),
            tier: ApiValidationTier::Release,
            mode: devcoordinator2_api::params::StartMode::Attach,
            replace_run_id: None,
            expected_worktree_id: None,
            wait_for_slot: true,
            deadline_at: None,
        },
        &world.caller,
    );
    gate.0.lock().unwrap().1 = true;
    gate.1.notify_all();
    recovery.join().unwrap().unwrap();
    assert!(!timeout.timed_out());
    if let Ok(started) = &attempt {
        let active = world.lifecycle.admission_status().unwrap().active_runs;
        world.systemd.finish(&started.unit);
        world.wait_status(TestStatus::Passed);
        panic!(
            "start {} admitted during recovery, activity after recovery {active:?}",
            started.run_id
        );
    }
    let refused = attempt.unwrap_err();
    assert_eq!(refused.code, devcoordinator2_api::ErrorCode::TestsDraining);
    assert!(refused.recovery.unwrap().waitable);
    assert_eq!(during.state, "draining");
    assert!(during.reason.unwrap().contains("recovery"));
    let one = world.start();
    let (other, two) = world.start_other();
    let after = world.lifecycle.admission_status().unwrap();
    assert_eq!(after.state, "open");
    assert_eq!(after.active_count, 2);
    assert!(after.active_runs.contains(&one.run_id));
    assert!(after.active_runs.contains(&two.run_id));
    world.systemd.finish(&one.unit);
    world.systemd.finish(&two.unit);
    world.wait_status(TestStatus::Passed);
    world.wait_status_at(&other, TestStatus::Passed);
}

#[test]
fn reconciler_preserves_a_live_supervised_test() {
    let world = LifecycleWorld::new();
    let run = world.start();
    world.lifecycle.reconcile_orphans().unwrap();
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    assert_eq!(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap()
            .status,
        TestStatus::Running
    );
    world.systemd.finish(&run.unit);
}

#[test]
fn reconciler_interrupts_unsupervised_state_once_and_preserves_history() {
    let world = LifecycleWorld::new();
    let (finished, completion) = std::sync::mpsc::channel();
    world
        .lifecycle
        .set_event_sink(Arc::new(move |event: TestLifecycleEvent| {
            if event.kind == "test.finished" {
                let _ = finished.send(());
            }
        }));
    let run = world.start();
    world.systemd.finish(&run.unit);
    // Wait for the actual fixture completion, then simulate a lost durable
    // terminal write. Reconciliation must not resurrect or repeat the run.
    completion.recv_timeout(Duration::from_secs(10)).unwrap();
    let store = TestRunStore;
    let current = store.open_current(&world.worktree).unwrap().unwrap();
    let mut summary = store
        .read_current_summary(&world.worktree)
        .unwrap()
        .unwrap();
    summary.status = TestStatus::Running;
    summary.finished_at = None;
    store
        .write_summary(&current, &summary, world.caller.uid, world.caller.gid)
        .unwrap();
    // Reaper map removal follows event delivery; its stale handle must also be
    // treated as terminal, without rewriting a passing run to running.
    world.lifecycle.reconcile_orphans().unwrap();
    world.lifecycle.reconcile_orphans().unwrap();
    let status = world
        .lifecycle
        .status(world.worktree.to_str().unwrap(), &world.caller)
        .unwrap();
    assert_ne!(status.status, TestStatus::Running);
    assert_eq!(store.read_history(&world.worktree).unwrap().len(), 1);
}
include!("test_lifecycle/producer_scratch_retention.rs");
#[path = "test_lifecycle/focused_validation.rs"]
mod focused_validation;
#[path = "test_lifecycle/launch_observation.rs"]
mod launch_observation;
#[cfg(target_os = "linux")]
#[path = "test_lifecycle/local_project.rs"]
mod local_project;
#[path = "test_lifecycle/remote_capacity.rs"]
mod remote_capacity;
#[path = "test_lifecycle/run_selection.rs"]
mod run_selection;
#[path = "test_lifecycle/start_continuation.rs"]
mod start_continuation;

#[test]
fn failed_diagnostics_can_be_held_until_release_or_expiry_only_on_the_original_run() {
    let world = LifecycleWorld::new();
    let started = world.start();
    let now = || {
        u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000).unwrap()
    };
    let hold = |id: &str, until_ms| {
        world
            .lifecycle
            .hold_scratch(devcoordinator2_api::params::HoldTestScratch {
                path: world.worktree.to_string_lossy().to_string(),
                run_id: id.to_string(),
                until_ms,
            })
    };
    let deadline = now() + 60_000;
    assert!(hold(&started.run_id, deadline).is_err());
    let current = world.worktree.join(".devcoordinator/test/current");
    let file = current.join("scratch/failed-open");
    std::fs::write(&file, b"important").unwrap();
    std::fs::remove_file(current.join(REPORT_FILE)).unwrap();
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Failed);
    // Observe retirement explicitly. The terminal summary can arrive before
    // the supervisor lets the caller hold its diagnostic files.
    let retired_by = Instant::now() + Duration::from_secs(3);
    loop {
        let reply = world
            .lifecycle
            .reconcile_log_finalization(ReconcileTestLogFinalization {
                path: world.worktree.to_string_lossy().into_owned(),
                run_ids: vec![started.run_id.clone()],
            })
            .unwrap();
        assert_eq!(reply.worktree_id, started.worktree_id);
        assert_eq!(reply.runs.len(), 1);
        assert_eq!(reply.runs[0].run_id, started.run_id);
        match reply.runs[0].status {
            TestLogFinalizationStatus::AlreadyFinalized => break,
            TestLogFinalizationStatus::Active if Instant::now() < retired_by => {
                std::thread::sleep(Duration::from_millis(10))
            }
            status => panic!("failed run did not finalize its logs: {status:?}"),
        }
    }
    assert!(hold("wrong-run", deadline).is_err());
    assert!(hold(&started.run_id, now() + 86_401_000).is_err());
    let receipt = hold(&started.run_id, deadline).unwrap();
    assert!(receipt.held);
    assert_eq!(hold(&started.run_id, deadline).unwrap(), receipt);
    assert!(
        world
            .try_start()
            .unwrap_err()
            .message
            .contains("test.scratch.hold")
    );
    assert!(hold("wrong-run", 0).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"important");
    assert!(!hold(&started.run_id, 0).unwrap().held);
    assert_eq!(std::fs::read(&file).unwrap(), b"important");
    // Simulate time passing without a timing-dependent sleep.
    hold(&started.run_id, deadline).unwrap();
    let path = current.join("diagnostic-hold.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record["issued_at_ms"] = serde_json::json!(now() - 90_000);
    record["until_ms"] = serde_json::json!(now() - 30_000);
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let second = world.start();
    assert!(!file.exists());
    assert!(hold(&started.run_id, 0).is_err());
    world.systemd.finish(&second.unit);
    world.wait_status(TestStatus::Passed);
    assert!(hold(&second.run_id, deadline).is_err());
}
