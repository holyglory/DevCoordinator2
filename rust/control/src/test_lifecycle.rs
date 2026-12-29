//! Governed-test lifecycle orchestration around the non-root Rust executor.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
use tokio::sync::Notify;

use crate::database::OptionalExtension;
use devcoordinator2_api::ClientKind;
use devcoordinator2_api::params::{
    ReconcileTestLogFinalization, RetireAgedCurrentScratch, RetireAgedTestLogPayloads, RetryTest,
    StartTest,
};
use devcoordinator2_api::results::{
    AgedCurrentScratch, AgedCurrentScratchStatus, AgedTestLogPayload, AgedTestLogPayloadStatus,
    AgedTestLogPayloads, ArtifactReceipt as ApiArtifactReceipt, CaseProjection, CheckProjection,
    DiagnosticExit as ApiDiagnosticExit, ExecutionCapacity, ExecutionLogStreamSummary,
    ProofKind as ApiProofKind, RunTerminationReason, StopTest, TestList, TestListRow,
    TestLogFinalization, TestLogFinalizationRun, TestLogFinalizationStatus, TestStarted,
    TestStatus, TestSummary,
};
use devcoordinator2_api::{ErrorCode, ProtocolError, recovery};
use devcoordinator2_executor_protocol::{
    CheckPlan, CheckReport, ExecutionPlan, ExecutionReport, LeafStatus, ProofKind, RunStatus,
    STORAGE_EXHAUSTED_EXIT, Schema2, ValidationTier,
};
use time::{format_description::FormatItem, macros::format_description};

use crate::access::Caller;
use crate::capacity::{CapacityBroker, HostMemory};
use crate::config::Config;
use crate::database::{Database, DatabaseError};
use crate::docker::{DockerCli, DockerControl, ExactContainerId, ManagedLabelContext};
use crate::metrics_source::{HostMetricSource, MetricSource};
use crate::platform::{Clock, HostMonotonicClock, HostRandom, MonotonicClock, RandomSource};
use crate::repository::{Registry, resolve_worktree};
use crate::repository_config::TestSpec;
use crate::systemd::{
    SystemdCli, SystemdControl, TransientUnitRole, TransientUnitSpec, UnitProcess,
};
use crate::test_admission::{AdmissionError, TestAdmission, WorktreeStartPermit};
use crate::test_command::{HostTestCommand, TestCommand};
use crate::test_containers::{ContainerProtection, TestContainerService};
use crate::test_databases::{DatabasePool, FixtureRun, add_shared_phases};
use crate::test_logs::TestLogService;
use crate::test_state::{
    ENV_FILE, PLAN_FILE, RetryEvidence, TestRunStore, api_tier, executor_tier, initial_summary,
    terminal_status,
};
use launch::RunCoverage;
pub(crate) use launch::changed_worktree;

mod launch;
mod remote_capacity;
mod supervised;

struct PreparedSelection {
    specification: TestSpec,
    config_diagnostics: Vec<devcoordinator2_api::results::TestConfigDiagnostic>,
    selected: Vec<CheckPlan>,
    coverage: RunCoverage,
}

fn command_path<'a>(check: &'a CheckPlan, environment: &'a BTreeMap<String, String>) -> &'a str {
    check
        .env
        .get("PATH")
        .or_else(|| environment.get("PATH"))
        .map_or(CHECK_PATH, String::as_str)
}

// Keep preview, start and grant on the same execution-account probe. A
// command may be selected by the effective PATH, not the daemon's PATH.
fn resolve_program(
    probe: &dyn TestCommand,
    (uid, gid): (u32, u32),
    worktree: &Path,
    cwd: &str,
    executable: &str,
    path: &str,
) -> Option<PathBuf> {
    if executable.contains('/') {
        let candidate = worktree.join(cwd).join(executable);
        return probe.executable(&candidate, uid, gid).then_some(candidate);
    }
    path.split(':')
        .filter(|part| !part.is_empty())
        .map(|part| Path::new(part).join(executable))
        .find(|candidate| probe.executable(candidate, uid, gid))
}

const CHECK_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const LAUNCH_VERIFY: Duration = Duration::from_secs(10);
const LAUNCH_CONFIRMATION: Duration = Duration::from_secs(1);
const STOP_WAIT: Duration = Duration::from_secs(10);
const LOOP_WAKE: Duration = Duration::from_millis(50);
const TIMESTAMP_FORMAT: &[FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
const RUN_FORMAT: &[FormatItem<'static>] =
    format_description!("[year][month][day]T[hour][minute][second]Z");

#[derive(Clone)]
pub struct TestLifecycle {
    inner: Arc<Inner>,
    supervised: Option<Arc<devcoordinator2_executor_core::supervised::Handoff>>,
}

struct LogMaintenanceScope<'a> {
    registration: devcoordinator2_api::results::RegisteredRepository,
    uid: u32,
    active_runs: HashSet<String>,
    units: Vec<String>,
    _guard: WorktreeStartPermit<'a>,
}

#[derive(Clone, Debug)]
pub struct TestLifecycleEvent {
    pub(crate) reply_origin: Option<(u32, String)>,
    pub database_incidents: Vec<crate::test_databases::DatabaseIncident>,
    pub requester: serde_json::Value,
    pub remote_checks: Vec<(String, u8, devcoordinator2_api::results::RemoteRole)>,
    pub kind: &'static str,
    pub run_id: String,
    pub test: String,
    pub status: Option<TestStatus>,
    pub exit_code: Option<i32>,
    pub repository_id: String,
    pub worktree_id: String,
    pub duration_seconds: Option<f64>,
    pub caller_uid: u32,
    pub client: String,
    pub requested_tier: Option<devcoordinator2_api::params::ValidationTier>,
    pub proof: Option<ApiProofKind>,
    pub cleanup_failed: bool,
    pub termination_reason: Option<devcoordinator2_api::results::RunTerminationReason>,
}

// Report only routes that the capacity broker actually granted. A
// configured destination alone is no evidence that a worker was used.
fn remote_checks(
    summary: &TestSummary,
) -> Vec<(String, u8, devcoordinator2_api::results::RemoteRole)> {
    summary
        .checks
        .iter()
        .flatten()
        .filter_map(|check| {
            let admission = check.admission.as_ref()?;
            Some((check.name.clone(), admission.host?, admission.role?))
        })
        .take(24)
        .collect()
}

pub trait TestEventSink: Send + Sync + 'static {
    fn publish(&self, event: TestLifecycleEvent);
}

impl<F> TestEventSink for F
where
    F: Fn(TestLifecycleEvent) + Send + Sync + 'static,
{
    fn publish(&self, event: TestLifecycleEvent) {
        self(event);
    }
}

struct Inner {
    databases: Arc<DatabasePool>,
    config: Arc<Config>,
    database: Database,
    registry: Registry,
    admission: TestAdmission,
    recovering: tokio::sync::watch::Sender<bool>,
    capacity: CapacityBroker,
    logs: TestLogService,
    systemd: Arc<dyn SystemdControl>,
    docker: Arc<dyn DockerControl>,
    container_service: TestContainerService,
    command: Arc<dyn TestCommand>,
    store: TestRunStore,
    clock: Arc<dyn Clock>,
    monotonic: Arc<dyn MonotonicClock>,
    random: Arc<dyn RandomSource>,
    executor: PathBuf,
    events: Mutex<Option<Arc<dyn TestEventSink>>>,
    runs: Mutex<HashMap<String, Arc<RunHandle>>>,
    reconcile_wake: Arc<Notify>,
}

struct RunHandle {
    reply_origin: Option<(u32, String)>,
    requester: serde_json::Value,
    requester_uid: u32,
    fixtures: Arc<FixtureRun>,
    work: Option<devcoordinator2_api::work_context::WorkAttribution>,
    run_id: String,
    coverage: RunCoverage,
    unit: String,
    worktree_id: String,
    worktree: PathBuf,
    repository_id: String,
    caller_uid: u32,
    caller_gid: u32,
    client: String,
    started_at: String,
    started_mono: f64,
    current: File,
    stdout_bytes: Arc<AtomicU64>,
    stderr_bytes: Arc<AtomicU64>,
    containers: Mutex<Vec<ExactContainerId>>,
    state: Mutex<RunState>,
    finalized: Condvar,
    finalizing: AtomicBool,
    supervisor_alive: Arc<AtomicBool>,
}

#[derive(Default)]
struct RunState {
    stop: Option<RequestedStop>,
    final_status: Option<TestStatus>,
    cleanup_complete: bool,
    evidence_complete: bool,
    terminal_summary: Option<TestSummary>,
    missing_unit_since: Option<f64>,
}

struct RequestedStop {
    status: TestStatus,
    detail: Option<String>,
    termination: Option<devcoordinator2_api::results::RunTerminationReason>,
}

struct Drain {
    join: Option<thread::JoinHandle<io::Result<()>>>,
    failed: Arc<AtomicBool>,
}

impl Drain {
    fn start(
        source: Option<Box<dyn Read + Send>>,
        destination: File,
        count: Arc<AtomicU64>,
    ) -> Self {
        let failed = Arc::new(AtomicBool::new(false));
        let failed_reader = Arc::clone(&failed);
        let join = source.map(|mut source| {
            thread::spawn(move || {
                let mut destination = destination;
                let mut buffer = [0_u8; 16 * 1024];
                loop {
                    let read = match source.read(&mut buffer) {
                        Ok(read) => read,
                        Err(error) => {
                            failed_reader.store(true, Ordering::SeqCst);
                            return Err(error);
                        }
                    };
                    if read == 0 {
                        destination.sync_all()?;
                        return Ok(());
                    }
                    count.fetch_add(u64::try_from(read).unwrap_or(u64::MAX), Ordering::SeqCst);
                    if let Err(error) = destination.write_all(&buffer[..read]) {
                        failed_reader.store(true, Ordering::SeqCst);
                        return Err(error);
                    }
                }
            })
        });
        Self { join, failed }
    }

    fn finish(mut self) -> bool {
        let joined = self
            .join
            .take()
            .is_none_or(|join| join.join().is_ok_and(|result| result.is_ok()));
        joined && !self.failed.load(Ordering::SeqCst)
    }

    fn finish_both(stdout: Self, stderr: Self) -> bool {
        // A failure in one stream must not detach the other writer while
        // its run is being finalized or the worktree is being released.
        let out_complete = stdout.finish();
        let err_complete = stderr.finish();
        out_complete && err_complete
    }

    fn failure_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.failed)
    }
}

enum LaunchState {
    Active,
    Exited,
}

impl TestLifecycle {
    /// Share the daemon-owned Docker boundary with other governed-test
    /// services. Callers never receive this trait object over the protocol.
    pub fn docker_control(&self) -> Arc<dyn DockerControl> {
        Arc::clone(&self.inner.docker)
    }

    pub fn new(
        config: Config,
        database: Database,
        registry: Registry,
        capacity: CapacityBroker,
        logs: TestLogService,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ProtocolError> {
        let systemd = Arc::new(SystemdCli::for_tests(&config));
        Self::with_adapters(
            config,
            database,
            registry,
            capacity,
            logs,
            systemd,
            Arc::new(DockerCli::default()),
            Arc::new(HostTestCommand),
            TestRunStore,
            clock,
            Arc::new(HostMonotonicClock::default()),
            Arc::new(HostRandom),
            default_executor_path(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_adapters(
        config: Config,
        database: Database,
        registry: Registry,
        capacity: CapacityBroker,
        logs: TestLogService,
        systemd: Arc<dyn SystemdControl>,
        docker: Arc<dyn DockerControl>,
        command: Arc<dyn TestCommand>,
        store: TestRunStore,
        clock: Arc<dyn Clock>,
        monotonic: Arc<dyn MonotonicClock>,
        random: Arc<dyn RandomSource>,
        executor: PathBuf,
    ) -> Result<Self, ProtocolError> {
        let runtime = config.socket_path.parent().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::InternalError,
                "daemon socket has no runtime directory",
            )
        })?;
        let admission = TestAdmission::new(runtime).map_err(admission_error)?;
        let config = Arc::new(config);
        let container_service = TestContainerService::new(
            config.as_ref(),
            database.clone(),
            docker.clone(),
            clock.clone(),
        );
        let lifecycle = Self {
            supervised: None,
            inner: Arc::new(Inner {
                databases: Arc::new(DatabasePool::new(
                    docker.clone(),
                    random.clone(),
                    container_service.clone(),
                )),
                config,
                database,
                registry,
                admission,
                recovering: tokio::sync::watch::Sender::new(false),
                capacity,
                logs,
                systemd,
                docker,
                container_service,
                command,
                store,
                clock,
                monotonic,
                random,
                executor,
                events: Mutex::new(None),
                runs: Mutex::new(HashMap::new()),
                reconcile_wake: Arc::new(Notify::new()),
            }),
        };
        let weak = Arc::downgrade(&lifecycle.inner);
        lifecycle.inner.capacity.set_memory_pressure_handler(Arc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let lifecycle = Self { inner, supervised:None };
                if let Err(error) = lifecycle.relieve_memory_pressure(|| HostMemory::read(Path::new("/proc"))) {
                    tracing::error!(code = ?error.code, "governed memory emergency cleanup failed");
                }
            }
        }));
        Ok(lifecycle)
    }

    pub fn set_event_sink(&self, sink: Arc<dyn TestEventSink>) {
        *self
            .inner
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
    }

    pub fn reconciliation_signal(&self) -> Arc<Notify> {
        self.inner.reconcile_wake.clone()
    }

    /// Reconcile one registered worktree; continue from its stable identity.
    pub fn reconcile_orphans_step(
        &self,
        after_worktree_id: Option<String>,
    ) -> Result<(Option<String>, Option<ProtocolError>), ProtocolError> {
        if after_worktree_id.is_none() {
            self.inner.databases.prune_idle(false);
        }
        let worktrees=self.inner.database.read(|connection| {
            let mut statement=connection.prepare("SELECT w.worktree_id,w.worktree_path,w.repository_id FROM worktrees w JOIN repositories r ON r.repository_id=w.repository_id WHERE r.archived_at IS NULL AND w.worktree_id>$1 ORDER BY w.worktree_id LIMIT 2")?;
            Ok(statement.query_map([after_worktree_id.as_deref().unwrap_or("")],|row|Ok((row.get::<_,String>(0)?,PathBuf::from(row.get::<_,String>(1)?),row.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?)
        }).map_err(database_error)?;
        let has_more = worktrees.len() > 1;
        let Some((worktree_id, worktree, repository_id)) = worktrees.into_iter().next() else {
            return Ok((None, None));
        };
        let error = self
            .reconcile_worktree(&worktree_id, &worktree, &repository_id)
            .err();
        if let Some(error) = &error {
            tracing::warn!(code=%error.code,worktree_id,"test reconciliation failed");
        }
        Ok((has_more.then_some(worktree_id), error))
    }

    pub fn reconcile_orphans(&self) -> Result<(), ProtocolError> {
        let mut cursor = None;
        let mut first_error = None;
        loop {
            let (next, error) = self.reconcile_orphans_step(cursor)?;
            if first_error.is_none() {
                first_error = error;
            }
            if next.is_none() {
                break;
            }
            cursor = next;
        }
        first_error.map_or(Ok(()), Err)
    }

    fn reconcile_worktree(
        &self,
        worktree_id: &str,
        worktree: &Path,
        repository_id: &str,
    ) -> Result<(), ProtocolError> {
        let Some(_guard) = self
            .inner
            .admission
            .try_worktree_guard(worktree_id)
            .map_err(admission_error)?
        else {
            return Ok(());
        };
        if !worktree.exists() {
            return Ok(());
        }
        let handle = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(worktree_id)
            .cloned();
        if let Some(handle) = handle {
            if handle.finalizing.load(Ordering::Acquire) {
                return Ok(());
            }
            let properties = self
                .inner
                .systemd
                .show_unit(&handle.unit, &["ActiveState", "MainPID"]);
            let valid = properties.as_ref().is_ok_and(|p| {
                property(p, "ActiveState") == Some("active")
                    && property(p, "MainPID")
                        .and_then(|id| id.parse::<u32>().ok())
                        .is_some_and(|id| id > 0)
            });
            if handle.supervisor_alive.load(Ordering::Acquire) {
                let mut state = handle
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if valid {
                    state.missing_unit_since = None;
                    return Ok(());
                }
                // systemd can collect a fast unit before its live reaper has
                // joined output and published the terminal receipt. Allow the
                // existing stop-completion window, then interrupt a stalled
                // handoff. Emergency memory containment remains immediate.
                let now = self.inner.monotonic.seconds();
                let since = *state.missing_unit_since.get_or_insert(now);
                if now - since < STOP_WAIT.as_secs_f64() {
                    return Ok(());
                }
            }
            // Never call this from a client read, or while another start owns
            // this worktree. The exact run, not its age, determines cleanup.
            {
                let mut state = handle
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.stop.is_none() {
                    state.stop = Some(RequestedStop {
                        status: TestStatus::Interrupted,
                        detail: None,
                        termination: Some(
                            devcoordinator2_api::results::RunTerminationReason::Interrupted,
                        ),
                    });
                }
            }
            self.stop_unit(&handle.unit)?;
            self.finalize(&handle, None, false);
            return Ok(());
        }
        let Some(mut summary) = self
            .inner
            .store
            .read_current_summary(worktree)
            .map_err(state_error)?
        else {
            return Ok(());
        };
        if summary.status != TestStatus::Running {
            if !self
                .inner
                .container_service
                .has_pending_run(worktree, &summary.run_id)
            {
                return Ok(());
            }
            if let Ok(Some(current)) = self.inner.store.open_current(worktree)
                && let Ok((uid, gid)) = self.inner.store.owner(&current)
            {
                let caller = Caller {
                    via_edge: false,
                    pid: 0,
                    uid,
                    gid,
                    client_kind: ClientKind::Other,
                    model: None,
                    effort: None,
                    client_session: None,
                    work: summary.work.clone(),
                    identity: None,
                };
                if let Ok(cleanup) = self.inner.container_service.cleanup_run(
                    &worktree.to_string_lossy(),
                    &summary.run_id,
                    &caller,
                ) && !cleanup.records.is_empty()
                {
                    summary.native_execution_started = Some(cleanup.native_execution_started);
                    summary.container_cleanup_status = Some(cleanup.cleanup_status);
                    summary.container_lifecycle_ref =
                        Some(crate::test_state::CONTAINER_LIFECYCLE_FILE.into());
                    let _ = self.inner.store.write_summary(&current, &summary, uid, gid);
                }
            }
            return Ok(());
        }
        let unit = crate::ids::unit_name(
            &self.inner.config.unit_prefix,
            worktree_id,
            summary.run_id.trim_start_matches('t'),
        );
        let units = self
            .inner
            .systemd
            .list_matching_units(&unit)
            .map_err(systemd_error)?;
        if units.iter().any(|existing| existing == &unit) {
            self.stop_unit(&unit)?;
        }
        let Some(current) = self
            .inner
            .store
            .open_current(worktree)
            .map_err(state_error)?
        else {
            return Ok(());
        };
        let (uid, gid) = self.inner.store.owner(&current).map_err(state_error)?;
        self.inner
            .store
            .seal_container_creation(worktree, &current, &summary.run_id, uid, gid)
            .map_err(state_error)?;
        let cleanup_caller = Caller {
            via_edge: false,
            pid: 0,
            uid,
            gid,
            client_kind: ClientKind::Other,
            model: None,
            effort: None,
            client_session: None,
            work: summary.work.clone(),
            identity: None,
        };
        if let Ok(cleanup) = self.inner.container_service.cleanup_run(
            &worktree.to_string_lossy(),
            &summary.run_id,
            &cleanup_caller,
        ) && !cleanup.records.is_empty()
        {
            summary.native_execution_started = Some(cleanup.native_execution_started);
            summary.container_cleanup_status = Some(cleanup.cleanup_status);
            summary.container_lifecycle_ref =
                Some(crate::test_state::CONTAINER_LIFECYCLE_FILE.into());
        }
        if let Ok(Some(report)) = self.inner.store.read_report(&current)
            && report.run_id == summary.run_id
            && report
                .supervised_input
                .as_ref()
                .map(|input| &input.binding_id)
                == summary.supervised_input_id.as_ref()
            && report.test == summary.test
        {
            apply_report(&mut summary, &report).map_err(state_error)?;
            self.inner
                .store
                .record_evidence(
                    worktree,
                    &report,
                    &TestStatus::Interrupted,
                    summary.work.as_ref(),
                    uid,
                    gid,
                )
                .map_err(state_error)?;
        }
        let labels = BTreeMap::from([
            (
                "devcoordinator2.instance".into(),
                self.inner.config.unit_prefix.clone(),
            ),
            ("devcoordinator2.purpose".into(), "test".into()),
            ("devcoordinator2.run".into(), summary.run_id.clone()),
        ]);
        if let Ok(containers) = self.inner.docker.list_ids_by_labels(&labels) {
            self.remove_containers_scoped(&containers, worktree, Some(&summary.run_id));
        }
        let now = self.timestamp()?;
        let elapsed = time::PrimitiveDateTime::parse(&summary.started_at, TIMESTAMP_FORMAT)
            .ok()
            .map(|at| {
                (self.inner.clock.now_utc() - at.assume_utc())
                    .as_seconds_f64()
                    .max(0.0)
            })
            .unwrap_or(0.0);
        terminal_status(
            &mut summary,
            TestStatus::Interrupted,
            now,
            elapsed,
            None,
            Some(devcoordinator2_api::results::RunTerminationReason::Interrupted),
        );
        reconcile_terminal_checks(&mut summary);
        self.inner
            .store
            .write_summary(&current, &summary, uid, gid)
            .map_err(state_error)?;
        self.inner
            .store
            .record_history(worktree, &summary, uid, gid)
            .map_err(state_error)?;
        self.inner
            .store
            .finish_log_finalization(worktree, &summary.run_id)
            .map_err(state_error)?;
        self.inner.capacity.unregister_run(&summary.run_id)?;
        self.inner
            .admission
            .finished(&summary.run_id)
            .map_err(admission_error)?;
        self.inner
            .logs
            .notify_run_finished(worktree, &summary.run_id);
        self.publish_event(TestLifecycleEvent {
            remote_checks: remote_checks(&summary),
            reply_origin: None,
            database_incidents: Vec::new(),
            requester: crate::telegram::context::attribution(
                &summary.client,
                summary.work.as_ref(),
                None,
            ),
            kind: "test.finished",
            run_id: summary.run_id,
            test: summary.test,
            status: Some(TestStatus::Interrupted),
            exit_code: None,
            repository_id: repository_id.to_owned(),
            worktree_id: worktree_id.to_owned(),
            duration_seconds: summary.duration_seconds,
            caller_uid: summary.caller_uid,
            client: summary.client,
            requested_tier: Some(summary.requested_tier),
            proof: Some(summary.proof),
            cleanup_failed: summary.container_cleanup_status
                == Some(devcoordinator2_api::test_containers::ContainerCleanupStatus::Failed),
            termination_reason: summary.termination_reason,
        });
        Ok(())
    }

    #[doc(hidden)]
    pub fn with_supervised_input(
        &self,
        input: devcoordinator2_executor_core::supervised::Handoff,
    ) -> Self {
        Self {
            inner: self.inner.clone(),
            supervised: Some(Arc::new(input)),
        }
    }

    pub fn start(&self, params: StartTest, caller: &Caller) -> Result<TestStarted, ProtocolError> {
        if params.test.is_some() && !params.targets.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "test and target composition are separate modes",
            ));
        }
        self.start_inner(params, None, caller)
    }

    pub fn retry(&self, params: RetryTest, caller: &Caller) -> Result<TestStarted, ProtocolError> {
        self.start_inner(
            StartTest {
                timed_checks: Vec::new(),
                supervised_check: params.supervised_check,
                path: params.path,
                expected_worktree_id: params.expected_worktree_id,
                test: params.test,
                checks: vec![params.check],
                cases: BTreeMap::new(),
                targets: Vec::new(),
                tier: devcoordinator2_api::params::ValidationTier::Release,
                mode: params.mode,
                replace_run_id: params.replace_run_id,
                wait_for_slot: params.wait_for_slot,
                deadline_at: params.deadline_at,
            },
            Some(&params.run_id),
            caller,
        )
    }

    // Both an administrative preview and a real start resolve aliases, tiers,
    // composed checks and their closure here. Preview never opens a run slot.
    fn prepare_selection(
        &self,
        params: &StartTest,
        origin: Option<&RetryEvidence>,
        worktree: &Path,
        (execution_uid, execution_gid): (u32, u32),
        launching: Option<&str>,
    ) -> Result<PreparedSelection, ProtocolError> {
        let requested_tier = origin.map_or_else(
            || executor_tier(params.tier.clone()),
            |origin| origin.requested_tier,
        );
        let targets = origin.map_or(params.targets.as_slice(), |origin| &origin.targets);
        let cases = origin.map_or(&params.cases, |origin| &origin.case_selection);
        // An omitted test on retry refers to the failed named test, even if a
        // new default has been chosen since. Compositions retain every target.
        let test_name = if targets.is_empty() {
            origin
                .map(|origin| origin.test.as_str())
                .or(params.test.as_deref())
        } else {
            None
        };
        let requested = &params.checks;
        let invalid_selection = |error| launch::invalid_retry_selection(error, origin);
        let (specification, config_diagnostics) =
            crate::repository_config::load_requested_test_spec(
                worktree,
                test_name,
                targets,
                requested,
                cases,
                requested_tier,
            )
            .map_err(|error| invalid_selection(config_error(error)))?;
        let resolve = |name: &String| {
            specification
                .check_aliases
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.clone())
        };
        let case_selection = cases
            .iter()
            .map(|(check, cases)| (resolve(check), cases.clone()))
            .collect::<BTreeMap<_, _>>();
        if case_selection.len() != cases.len() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "case selections repeat a check through aliases",
            ));
        }
        for (name, cases) in &case_selection {
            let check = specification
                .checks
                .iter()
                .find(|check| &check.name == name)
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::ParamsInvalid,
                        "case selection names an unknown check",
                    )
                })?;
            check
                .validate_case_selection(cases)
                .map_err(|error| ProtocolError::new(ErrorCode::ParamsInvalid, error.to_string()))?;
        }
        let mut selections = requested.iter().map(resolve).collect::<Vec<_>>();
        for check in case_selection.keys() {
            if !selections.contains(check) {
                selections.push(check.clone());
            }
        }
        let requested = selections.as_slice();
        if !self.inner.command.executor_available(&self.inner.executor) {
            return Err(ProtocolError::new(
                ErrorCode::TestStartFailed,
                "Rust governed-test executor is unavailable; build the locked release target before starting tests",
            ));
        }
        if let Some(origin) = origin {
            validate_retry(origin, &requested[0], &specification).map_err(invalid_selection)?;
        }
        if requested.iter().collect::<HashSet<_>>().len() != requested.len() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "check selection contains duplicates",
            ));
        }
        let mut normal_requested = Vec::new();
        let mut shared_requested = false;
        for check in requested {
            if let Some(minimum) = crate::test_databases::shared_phase_tier(&specification, check) {
                if minimum > requested_tier {
                    return Err(ProtocolError::new(
                        ErrorCode::ParamsInvalid,
                        "database phase is outside the requested validation tier",
                    ));
                }
                shared_requested = true;
            } else {
                normal_requested.push(check.clone());
            }
        }
        let selected = if shared_requested && normal_requested.is_empty() {
            Vec::new()
        } else {
            selected_closure(&specification.checks, &normal_requested, requested_tier)
                .map_err(invalid_selection)?
        };
        let timed_checks = launch::timed_checks(params, &specification, &selected)?;
        for check in &selected {
            for case in check.cases.iter().flatten() {
                if let Some(branch) = &case.postgres {
                    let postgres =
                        postgres_for_check(&specification, &check.name).ok_or_else(|| {
                            ProtocolError::new(
                                ErrorCode::RepositoryConfigInvalid,
                                "PostgreSQL case has no declared fixture",
                            )
                        })?;
                    if branch != "default" && !postgres.templates.contains_key(branch) {
                        return Err(ProtocolError::new(
                            ErrorCode::RepositoryConfigInvalid,
                            "PostgreSQL case names an undeclared template",
                        ));
                    }
                }
            }
        }
        crate::test_databases::validate_shared_phase_names(&specification, &selected, requested)
            .map_err(|error| ProtocolError::new(ErrorCode::RepositoryConfigInvalid, error))?;
        self.validate_executables(
            worktree,
            &specification,
            &selected,
            execution_uid,
            execution_gid,
        )?;

        // Inventory can block on systemd. Fingerprint only after it
        // returns and leave the global drain gate open for other worktrees.
        if let Some(worktree_id) = launching {
            self.check_worktree_units(worktree_id)?;
        }
        let source_digest = self
            .inner
            .command
            .source_digest(&self.inner.executor, worktree, execution_uid, execution_gid)
            .map_err(command_start_error)?;
        let coverage = RunCoverage {
            supervised_input: self
                .supervised
                .as_ref()
                .map(|input| input.binding().clone()),
            test: specification.name.clone(),
            targets: specification.targets.clone(),
            case_selection,
            timed_checks,
            requested_tier,
            selection: requested.to_vec(),
            proof: if requested.is_empty() {
                ProofKind::Complete
            } else {
                ProofKind::Selected
            },
            source_digest,
            config_digest: specification.config_digest.clone(),
            origin_run_id: None,
            fresh_from_run_id: None,
        };
        Ok(PreparedSelection {
            specification,
            config_diagnostics,
            selected,
            coverage,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn start_inner(
        &self,
        params: StartTest,
        retry_run_id: Option<&str>,
        caller: &Caller,
    ) -> Result<TestStarted, ProtocolError> {
        if caller.uid == 0 {
            return Err(ProtocolError::new(
                ErrorCode::TestStartFailed,
                "repository code never runs as root; call as a non-root account",
            ));
        }
        launch::validate_replacement(&params)?;
        if params.supervised_check.as_ref()
            != self.supervised.as_ref().map(|input| &input.binding().check)
            || self.supervised.is_some() && (caller.via_edge || caller.is_console())
        {
            return Err(crate::supervised::refuse());
        }
        let deadline = params
            .deadline_at
            .as_deref()
            .map(crate::request_deadline::parse_deadline)
            .transpose()?;
        launch::check_deadline(deadline)?;
        if *self.inner.recovering.borrow() {
            return Err(admission_error(AdmissionError::TestsDraining {
                reason: RECOVERY_REASON.into(),
            }));
        }
        let operation = if retry_run_id.is_some() {
            "test.retry"
        } else {
            "test.start"
        };
        let requester_uid = caller.uid;
        // Check a continuation before registration as well as after it. A
        // rebound path must not implicitly register or run a different tree.
        if let Some(expected) = &params.expected_worktree_id {
            let (_, observed) = self.resolve(&params.path, caller)?;
            if expected != &observed {
                return Err(changed_worktree());
            }
        }
        let (registered, execution_uid, execution_gid) =
            self.execution_source(&params.path, caller)?;
        if params
            .expected_worktree_id
            .as_ref()
            .is_some_and(|id| id != &registered.worktree_id)
        {
            return Err(changed_worktree());
        }
        let execution = (execution_uid, execution_gid);
        let worktree = PathBuf::from(&registered.worktree_path);
        // No contender can enter between resolving this worktree's inputs,
        // deciding which run owns the slot and publishing an accepted launch.
        // Leave the global drain lock free during source and receipt checks.
        let admission = &self.inner.admission;
        let permit = if params.wait_for_slot {
            admission.worktree_guard(&registered.worktree_id, deadline.map(|at| at.into_std()))
        } else {
            admission.try_worktree_guard(&registered.worktree_id)
        }
        .map_err(admission_error)?;
        launch::check_deadline(deadline)?;
        let _launch_guard = permit.ok_or_else(launch::launch_in_progress)?;
        self.inner
            .registry
            .ensure_test_input_execution_available(&worktree)?;
        if params.replace_run_id.is_some() || self.current_handle(&registered.worktree_id).is_none()
        {
            drop(self.inner.admission.start_guard().map_err(|error| {
                launch::scoped(
                    admission_error(error),
                    &registered,
                    operation,
                    params.test.as_deref(),
                )
            })?);
        }
        let origin = retry_run_id
            .map(|run_id| {
                self.retry_origin(&worktree, run_id, execution)
                    .and_then(|origin| launch::validate_origin(origin, params.test.as_deref()))
                    .map_err(|error| launch::invalid_retry_origin(error, run_id))
            })
            .transpose()?;
        let PreparedSelection {
            specification,
            config_diagnostics,
            selected,
            mut coverage,
        } = self.prepare_selection(
            &params,
            origin.as_ref(),
            &worktree,
            execution,
            Some(&registered.worktree_id),
        )?;
        let scoped = |error| {
            launch::scoped(
                error,
                &registered,
                operation,
                specification
                    .targets
                    .is_empty()
                    .then_some(specification.name.as_str()),
            )
        };
        let mut reused = BTreeMap::new();
        if let Some(input) = &self.supervised {
            let check = selected
                .iter()
                .find(|c| c.name == input.binding().check)
                .ok_or_else(crate::supervised::refuse)?;
            if !specification.env.is_empty()
                || !input.matches(&worktree, &coverage.test, &coverage.config_digest, check)
            {
                return Err(crate::supervised::refuse());
            }
        }
        if let Some(origin) = &origin {
            if origin.supervised_input != coverage.supervised_input {
                return Err(crate::supervised::refuse());
            }
            if let Some(receipts) =
                self.reusable_prerequisites(origin, &coverage, &selected, &worktree, execution)?
            {
                coverage.proof = ProofKind::Retry;
                coverage.origin_run_id = Some(origin.run_id.clone());
                reused = receipts;
            } else {
                coverage.fresh_from_run_id = Some(origin.run_id.clone());
            }
        }
        // The configuration may itself be ignored by Git. Check it explicitly
        // after fingerprinting and validating any reusable prerequisites.
        if (origin.is_some() || self.supervised.is_some())
            && self.current_handle(&registered.worktree_id).is_some()
        {
            // Receipt checking may take longer than fingerprinting the
            // source. Neither attach nor replace using the pre-check digest.
            self.verify_launch_inputs(&worktree, &coverage, execution)
                .map_err(scoped)?;
        } else if crate::repository_config::test_config_digest(&worktree).map_err(config_error)?
            != coverage.config_digest
        {
            return Err(scoped(launch::changed_inputs()));
        }
        launch::check_deadline(deadline)?;
        if params.replace_run_id.is_none()
            && let Some(started) = self.attach(
                &registered,
                &coverage,
                execution,
                operation,
                &config_diagnostics,
            )?
        {
            // No new work is admitted by attaching, even during a drain.
            return Ok(started);
        }
        // Validate the complete plan before an explicit replacement can
        // stop the named owner or discard the current directory.
        let run_id = self.run_id()?;
        let mut plan = self.build_plan(
            &specification,
            &selected,
            &run_id,
            &worktree,
            &coverage,
            reused,
        )?;
        let shared_fixtures = add_shared_phases(&mut plan, &specification)
            .map_err(|error| ProtocolError::new(ErrorCode::ParamsInvalid, error))?;
        plan.validate()
            .map_err(|error| ProtocolError::new(ErrorCode::ParamsInvalid, error.to_string()))?;
        let unit = crate::ids::unit_name(
            &self.inner.config.unit_prefix,
            &registered.worktree_id,
            run_id.trim_start_matches('t'),
        );
        let mut environment = specification.env.clone();
        environment
            .entry("PATH".into())
            .or_insert_with(|| CHECK_PATH.into());
        environment.insert(
            "DEVCOORDINATOR_CAPACITY_SOCKET".into(),
            self.inner
                .capacity
                .socket_path()
                .to_string_lossy()
                .into_owned(),
        );
        let remote = self.remote_run(
            caller,
            &registered,
            &plan,
            &specification.targets,
            &unit,
            &environment,
        )?;
        if !coverage.timed_checks.is_empty() && remote.is_some() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "timed_checks requires a local run without remote capacity",
            ));
        }
        if let Some(input) = &self.supervised {
            if remote.is_some()
                || crate::local_project::transport::image(&self.inner.executor).is_none()
            {
                return Err(crate::supervised::refuse());
            }
            input
                .verify(execution_uid)
                .map_err(|_| crate::supervised::refuse())?;
        }
        let mut admission = self
            .inner
            .admission
            .start_guard()
            .map_err(|error| scoped(admission_error(error)))?;
        launch::check_deadline(deadline)?;
        self.inner
            .store
            .check_start_storage(&worktree)
            .map_err(state_start_error)?;
        // Keep the cross-worktree admission guard from the conflict check
        // through registration so a competing timed start cannot win after
        // we have stopped the exact run named for replacement.
        if !coverage.timed_checks.is_empty() {
            self.inner
                .capacity
                .validate_timing(params.replace_run_id.as_deref())?;
        }
        let superseded_run_id = self.supersede_prior(
            &worktree,
            &registered.worktree_id,
            params.replace_run_id.as_deref(),
        )?;
        let prepared = self
            .inner
            .store
            .prepare(&worktree, &run_id, execution_uid, execution_gid)
            .map_err(state_start_error)?;
        let started_at = self.timestamp()?;
        let client = client_name(caller);
        let mut summary = coverage.summary(&run_id, &started_at, requester_uid, &client);
        summary.execution_uid = (requester_uid != execution_uid).then_some(execution_uid);
        summary.work = caller.work.clone();
        self.inner
            .store
            .prepare_log_metadata(&worktree, &summary, execution_uid, execution_gid)
            .map_err(state_start_error)?;
        if let Err(error) = self.inner.store.write_summary(
            &prepared.current,
            &summary,
            execution_uid,
            execution_gid,
        ) {
            self.cleanup_unstarted(&worktree, &run_id);
            return Err(state_start_error(error));
        }
        // Current state is durable before this second check. A relocation that
        // races an earlier source read must either observe this active run or
        // have published its pending test-input fence before execution starts.
        if let Err(error) = self
            .inner
            .registry
            .ensure_test_input_execution_available(&worktree)
        {
            self.cleanup_unstarted(&worktree, &run_id);
            return Err(error);
        }
        if let Err(error) = admission.started(&run_id, &unit) {
            self.cleanup_unstarted(&worktree, &run_id);
            return Err(admission_error(error));
        }
        if let Err(error) = self.inner.capacity.register_run(&run_id, execution_uid) {
            let _ = admission.finished(&run_id);
            drop(admission);
            self.cleanup_unstarted(&worktree, &run_id);
            return Err(error);
        }
        let timing = self.inner.capacity.register_timing(
            &run_id,
            &unit,
            &coverage.timed_checks,
            self.inner.systemd.clone(),
        );
        drop(admission);
        let containers = Vec::new();
        if let Err(error) = timing {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(error);
        }

        let mut executor_command = vec![
            self.inner.executor.as_os_str().to_owned(),
            OsString::from("run"),
            prepared.current_path.join(PLAN_FILE).into_os_string(),
        ];
        if let Some(input) = &self.supervised {
            if let Err(error) = self.register_supervision(
                input.clone(),
                execution,
                &registered,
                &unit,
                &plan,
                &environment,
            ) {
                self.rollback_accepted_start(&worktree, &run_id, &containers);
                return Err(error);
            }
            executor_command.push(OsString::from("--confirm-inputs"));
        } else if let Some(remote) = remote {
            if let Err(error) = self.inner.capacity.register_remote_run(&run_id, remote) {
                self.rollback_accepted_start(&worktree, &run_id, &containers);
                return Err(error);
            }
            executor_command.push(OsString::from("--confirm-inputs"));
        }
        if let Err(error) = self.inner.store.write_environment(
            &prepared.current,
            &environment,
            execution_uid,
            execution_gid,
        ) {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(state_start_error(error));
        }
        let resources = plan
            .checks
            .iter()
            .filter(|check| !check.resources.is_empty())
            .map(|check| {
                let mut claims = check.resources.clone();
                for claim in &mut claims {
                    if claim.kind == devcoordinator2_executor_protocol::ResourceKind::Directory {
                        claim.id = worktree.join(&claim.id).to_string_lossy().into_owned();
                    }
                }
                (check.name.clone(), claims)
            })
            .collect();
        if let Err(error) = self.inner.capacity.register_resources(&run_id, resources) {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(error);
        }
        if let Err(error) =
            self.inner
                .store
                .write_plan(&prepared.current, &plan, execution_uid, execution_gid)
        {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(state_start_error(error));
        }
        let fixture_current = match prepared.current.try_clone() {
            Ok(current) => current,
            Err(_) => {
                self.rollback_accepted_start(&worktree, &run_id, &containers);
                return Err(ProtocolError::new(
                    ErrorCode::TestStartFailed,
                    "fixture state is unavailable",
                ));
            }
        };
        let fixture_specs = selected
            .iter()
            .filter_map(|check| {
                postgres_for_check(&specification, &check.name)
                    .map(|spec| (check.name.clone(), spec.clone()))
            })
            .collect();
        let fixtures = Arc::new(FixtureRun::new(
            self.inner.databases.clone(),
            fixture_specs,
            worktree.clone(),
            fixture_current,
            ManagedLabelContext {
                instance: self.inner.config.unit_prefix.clone(),
                repository_id: registered.repository_id.clone(),
                worktree_id: registered.worktree_id.clone(),
                run_id: Some(run_id.clone()),
                check: None,
                owner: None,
                deployment_id: None,
                component: None,
                generation: None,
                ttl_seconds: None,
                purpose: "test".into(),
                caller_uid: execution_uid,
                client: client.clone(),
                session: caller.client_session.clone(),
                created_at: started_at.clone(),
                data_class: "disposable".into(),
            },
            execution_gid,
            shared_fixtures,
        ));
        if let Err(error) = self
            .inner
            .capacity
            .register_fixture_handler(&run_id, fixtures.clone())
        {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(error);
        }
        let unit_specification = TransientUnitSpec {
            role: TransientUnitRole::TestExecutor,
            unit: unit.clone(),
            slice_name: self.inner.config.slice_name.clone(),
            uid: execution_uid,
            gid: execution_gid,
            timeout_seconds: specification.timeout_seconds,
            working_directory: worktree.clone(),
            environment_file: Some(prepared.current_path.join(ENV_FILE)),
            command: executor_command,
            scratch_directory: prepared.current_path.join("scratch"),
        };
        if let Err(error) = self.verify_launch_inputs(&worktree, &coverage, execution) {
            self.rollback_accepted_start(&worktree, &run_id, &containers);
            return Err(scoped(error));
        }
        let mut process = match self.inner.systemd.spawn_transient(&unit_specification) {
            Ok(process) => process,
            Err(error) => {
                self.rollback_accepted_start(&worktree, &run_id, &containers);
                return Err(ProtocolError::new(
                    ErrorCode::TestStartFailed,
                    format!("cannot spawn systemd-run: {error}"),
                ));
            }
        };
        let stdout_bytes = Arc::new(AtomicU64::new(0));
        let stderr_bytes = Arc::new(AtomicU64::new(0));
        let stdout = Drain::start(
            process.take_stdout(),
            prepared.executor_stdout,
            Arc::clone(&stdout_bytes),
        );
        let stderr = Drain::start(
            process.take_stderr(),
            prepared.executor_stderr,
            Arc::clone(&stderr_bytes),
        );
        let handle = Arc::new(RunHandle {
            reply_origin: crate::sketch_wake::address(caller),
            requester: crate::telegram::context::source_for_caller(caller),
            requester_uid,
            fixtures,
            coverage,
            work: caller.work.clone(),
            run_id: run_id.clone(),
            unit: unit.clone(),
            worktree_id: registered.worktree_id.clone(),
            worktree: worktree.clone(),
            repository_id: registered.repository_id.clone(),
            caller_uid: execution_uid,
            caller_gid: execution_gid,
            client,
            started_at,
            started_mono: self.inner.monotonic.seconds(),
            current: prepared.current,
            stdout_bytes,
            stderr_bytes,
            containers: Mutex::new(containers),
            state: Mutex::new(RunState::default()),
            finalized: Condvar::new(),
            finalizing: AtomicBool::new(false),
            supervisor_alive: Arc::new(AtomicBool::new(true)),
        });
        let launch = self.verify_launch(
            &handle,
            process.as_mut(),
            &[stdout.failure_flag(), stderr.failure_flag()],
        );
        match launch {
            Ok(LaunchState::Active | LaunchState::Exited) => {
                self.inner
                    .runs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(registered.worktree_id.clone(), Arc::clone(&handle));
                if let Err(error) = self.spawn_reaper(Arc::clone(&handle), process, stdout, stderr)
                {
                    handle.supervisor_alive.store(false, Ordering::Release);
                    self.inner.reconcile_wake.notify_one();
                    self.stop_unit(&unit)?;
                    self.finalize(&handle, None, false);
                    return Err(error);
                }
                self.inner.reconcile_wake.notify_one();
                let started = handle.started(false, superseded_run_id, config_diagnostics);
                self.publish_event(TestLifecycleEvent {
                    remote_checks: vec![],
                    database_incidents: Vec::new(),
                    reply_origin: handle.reply_origin.clone(),
                    requester: handle.requester.clone(),
                    kind: "test.started",
                    run_id: started.run_id.clone(),
                    test: started.test.clone(),
                    status: Some(TestStatus::Running),
                    exit_code: None,
                    repository_id: started.repository_id.clone(),
                    worktree_id: started.worktree_id.clone(),
                    duration_seconds: None,
                    caller_uid: requester_uid,
                    client: client_name(caller),
                    requested_tier: None,
                    proof: None,
                    cleanup_failed: false,
                    termination_reason: None,
                });
                Ok(started)
            }
            Err(error) => {
                let _ = self.stop_unit(&unit);
                let exit = process.wait().ok();
                Drain::finish_both(stdout, stderr);
                // Preserve the actual exit and report, but a rejected launch
                // cannot certify a passing run even if the child exited zero.
                self.finalize(&handle, exit, false);
                Err(error)
            }
        }
    }

    pub fn admission_status(
        &self,
    ) -> Result<devcoordinator2_api::results::TestAdmissionStatus, ProtocolError> {
        let recovering = *self.inner.recovering.borrow();
        let snapshot = crate::test_admission::snapshot(self.inner.admission.runtime_dir())
            .map_err(admission_error)?;
        Ok(devcoordinator2_api::results::TestAdmissionStatus {
            state: if recovering || snapshot.draining {
                "draining"
            } else {
                "open"
            }
            .into(),
            reason: if recovering {
                Some(RECOVERY_REASON.into())
            } else {
                snapshot.reason
            },
            created_at: snapshot.created_at,
            lease_live: snapshot.lease_live,
            active_count: snapshot.active_runs.len() as u32,
            active_runs: snapshot.active_runs,
            start_request_slots_available: None,
            safe_to_continue: true,
        })
    }

    pub(crate) async fn wait_for_admission_open(&self) -> Result<(), ProtocolError> {
        self.inner
            .recovering
            .subscribe()
            .wait_for(|recovering| !*recovering)
            .await
            .map_err(|_| {
                ProtocolError::new(ErrorCode::DaemonUnavailable, "test recovery stopped")
            })?;
        crate::test_admission::wait_for_admission_open(self.inner.admission.runtime_dir())
            .await
            .map_err(|error| {
                ProtocolError::new(ErrorCode::InternalError, "test admission watcher failed")
                    .with_detail(error.to_string())
            })
    }

    pub fn status(&self, path: &str, caller: &Caller) -> Result<TestSummary, ProtocolError> {
        let (worktree, worktree_id) = self.resolve(path, caller)?;
        let mut summary = self
            .inner
            .store
            .read_current_summary(&worktree)
            .map_err(state_error)?
            .ok_or_else(test_not_found)?;
        let handle = {
            self.inner
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&worktree_id)
                .cloned()
        };
        if let Some(handle) = handle
            && handle.run_id == summary.run_id
            && summary.status == TestStatus::Running
        {
            self.project_live(&mut summary, &handle)?;
        }
        summary.capacity = Some(self.inner.capacity.snapshot()?);
        reconcile_terminal_checks(&mut summary);
        bound_summary_response(&mut summary, 128 * 1024)?;
        Ok(summary)
    }

    pub fn history(
        &self,
        params: devcoordinator2_api::params::TestHistory,
        caller: &Caller,
    ) -> Result<devcoordinator2_api::results::TestHistory, ProtocolError> {
        if !(1..=50).contains(&params.limit) {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "Run history limit must be between 1 and 50.",
            ));
        }
        let worktree = self.resolve_history_worktree(&params.path, caller)?;
        let mut records = self
            .inner
            .store
            .read_history(&worktree)
            .map_err(state_error)?;
        if let Some(current) = self
            .inner
            .store
            .read_current_summary(&worktree)
            .map_err(state_error)?
        {
            records.retain(|record| record.run_id != current.run_id);
            records.push(crate::test_state::TestHistoryEntry {
                supervised_input_id: current.supervised_input_id,
                targets: current.targets.clone(),
                work: current.work,
                run_id: current.run_id,
                test: current.test,
                status: current.status,
                started_at: current.started_at,
                finished_at: current.finished_at,
                duration_seconds: current.duration_seconds,
                exit_code: current.exit_code,
                termination_reason: current.termination_reason,
            });
        }
        records.sort_by(|left, right| {
            right
                .started_at
                .cmp(&left.started_at)
                .then_with(|| right.run_id.cmp(&left.run_id))
        });
        let start = match params.before {
            Some(before) => records
                .iter()
                .position(|record| record.run_id == before)
                .map(|position| position + 1)
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::ParamsInvalid,
                        "Run history changed. Reload its newest page.",
                    )
                })?,
            None => 0,
        };
        let end = (start + usize::from(params.limit)).min(records.len());
        let mut runs = Vec::new();
        let mut bytes = 0;
        for record in &records[start..end] {
            let row = devcoordinator2_api::results::TestHistoryRun {
                supervised_input_id: record.supervised_input_id.clone(),
                targets: record.targets.clone(),
                work: record.work.clone(),
                run_id: record.run_id.clone(),
                test: record.test.clone(),
                status: record.status.clone(),
                started_at: record.started_at.clone(),
                finished_at: record.finished_at.clone(),
                duration_seconds: record.duration_seconds,
                termination_reason: record.termination_reason.clone(),
            };
            let size = serde_json::to_vec(&row)
                .map_err(|_| {
                    ProtocolError::new(ErrorCode::InternalError, "Cannot encode run history")
                })?
                .len();
            if size > 12_288 {
                return Err(ProtocolError::new(
                    ErrorCode::ParamsInvalid,
                    "Run history entry exceeds the bounded page size",
                ));
            }
            if bytes + size > 12_288 {
                break;
            }
            bytes += size;
            runs.push(row);
        }
        let next_before = (start + runs.len() < records.len())
            .then(|| runs.last().expect("nonempty history page").run_id.clone());
        Ok(devcoordinator2_api::results::TestHistory { runs, next_before })
    }

    pub fn reconcile_log_finalization(
        &self,
        params: ReconcileTestLogFinalization,
    ) -> Result<TestLogFinalization, ProtocolError> {
        use TestLogFinalizationStatus as Status;
        validate_log_maintenance_runs(params.run_ids.iter().map(String::as_str))?;
        let worktree = Path::new(&params.path);
        let scope = self.log_maintenance_scope(worktree)?;
        let _retention_guard = devcoordinator2_executor_core::log_query::lock_retention(worktree)
            .map_err(|error| match error {
            devcoordinator2_executor_core::log_query::LogQueryError::MaintenanceBusy => {
                ProtocolError::new(
                    ErrorCode::Busy,
                    "The selected worktree's logs are being maintained.",
                )
            }
            _ => ProtocolError::new(
                ErrorCode::TestLogUnavailable,
                "The selected worktree's log retention is unavailable.",
            ),
        })?;
        let runs = params
            .run_ids
            .into_iter()
            .map(|run_id| {
                let status = if self.log_run_active(worktree, &scope, &run_id) {
                    Status::Active
                } else {
                    self.inner
                        .store
                        .reconcile_historical_log_finalization(worktree, &run_id, scope.uid)
                        .unwrap_or(Status::Unverified)
                };
                TestLogFinalizationRun { run_id, status }
            })
            .collect();
        Ok(TestLogFinalization {
            worktree_id: scope.registration.worktree_id,
            runs,
        })
    }

    pub fn retire_aged_log_payloads(
        &self,
        params: RetireAgedTestLogPayloads,
    ) -> Result<AgedTestLogPayloads, ProtocolError> {
        use AgedTestLogPayloadStatus as Status;
        use devcoordinator2_executor_core::log_query::{
            AgedRunRetirement, AgedRunTarget, LogPruneRequest, LogQueryError,
            RetentionPruneOutcome as Outcome, retire_aged_run_payload,
        };
        validate_log_maintenance_runs(params.runs.iter().map(|run| run.run_id.as_str()))?;
        let worktree = Path::new(&params.path);
        let scope = self.log_maintenance_scope(worktree)?;
        let retention = self.inner.logs.retention()?;
        let finished_before_ms =
            self.aged_retention_cutoff(params.finished_before_ms, retention.max_age_seconds);
        let request = LogPruneRequest {
            schema: 2,
            repository_id: scope.registration.repository_id.clone(),
            max_age_seconds: u64::from(retention.max_age_seconds),
            case_depth: u64::from(retention.case_depth),
            active_run_id: None,
        };
        let runs = params
            .runs
            .into_iter()
            .map(|run| {
                let run_id = run.run_id;
                let (status, removed_leaf_folders) = if self
                    .log_run_active(worktree, &scope, &run_id)
                {
                    (Status::Active, 0)
                } else {
                    match retire_aged_run_payload(
                        worktree,
                        &request,
                        AgedRunTarget {
                            run_id: &run_id,
                            identity: (run.device, run.inode),
                            owner_uid: scope.uid,
                            finished_before_ms,
                        },
                        || {
                            crate::storage::evidence::run_is_protected(
                                &self.inner.database,
                                worktree,
                                &run_id,
                            )
                            .map_err(|_| LogQueryError::Unavailable)
                        },
                        |manifest, bytes, checks| {
                            self.retire_interrupted_manifest(
                                worktree,
                                finished_before_ms,
                                manifest,
                                bytes,
                                checks,
                            )
                        },
                        || {
                            crate::storage::evidence::record_run_expired(
                                &self.inner.database,
                                worktree,
                                &run_id,
                            )
                            .map_err(|_| LogQueryError::Unavailable)
                        },
                    ) {
                        Ok(AgedRunRetirement::InterruptedScaffold) => (Status::Retired, 0),
                        Ok(AgedRunRetirement::Payload(Outcome::Removed, 0)) => {
                            (Status::AlreadyEmpty, 0)
                        }
                        Ok(AgedRunRetirement::Payload(Outcome::Removed, removed)) => {
                            (Status::Retired, removed)
                        }
                        Ok(AgedRunRetirement::Payload(Outcome::Missing, _)) => (Status::Missing, 0),
                        Ok(AgedRunRetirement::Payload(Outcome::Protected, _)) => {
                            (Status::Protected, 0)
                        }
                        Ok(AgedRunRetirement::Payload(Outcome::Active, _))
                        | Err(LogQueryError::MaintenanceBusy) => (Status::Active, 0),
                        Ok(AgedRunRetirement::Payload(Outcome::Changed, removed)) => {
                            (Status::Unverified, removed)
                        }
                        Err(_) => (Status::Unverified, 0),
                    }
                };
                AgedTestLogPayload {
                    run_id,
                    status,
                    removed_leaf_folders,
                }
            })
            .collect();
        Ok(AgedTestLogPayloads {
            worktree_id: scope.registration.worktree_id,
            runs,
        })
    }

    fn retire_interrupted_manifest(
        &self,
        worktree: &Path,
        cutoff_ms: u64,
        manifest: &devcoordinator2_executor_core::RunLogMetadata,
        manifest_bytes: &[u8],
        checks: &[String],
    ) -> Result<bool, devcoordinator2_executor_core::log_query::LogQueryError> {
        use devcoordinator2_executor_core::log_query::LogQueryError;
        let unavailable = |_| LogQueryError::Unavailable;
        let history = self
            .inner
            .store
            .read_history(worktree)
            .map_err(unavailable)?;
        let cutoff = self.aged_retention_cutoff(cutoff_ms, 28 * 24 * 3600);
        let Some(row) =
            crate::test_state::TestHistoryEntry::interrupted_log(&history, manifest, cutoff)
        else {
            return Ok(false);
        };
        if !checks.is_empty() {
            let Some(retry) = self
                .inner
                .store
                .find_evidence(worktree, &row.run_id)
                .map_err(unavailable)?
            else {
                return Ok(false);
            };
            if retry.test != row.test
                || retry.status != devcoordinator2_executor_protocol::RunStatus::Failed
                || !checks
                    .iter()
                    .all(|name| retry.checks.iter().any(|check| &check.name == name))
            {
                return Ok(false);
            }
        }
        let original =
            std::str::from_utf8(manifest_bytes).map_err(|_| LogQueryError::StoreMalformed)?;
        let context = row.interrupted_log_custody(original);
        crate::storage::evidence::record_interrupted_run_expired(
            &self.inner.database,
            worktree,
            &row.run_id,
            context,
        )
        .map_err(|_| LogQueryError::Unavailable)?;
        Ok(true)
    }

    pub fn hold_scratch(
        &self,
        params: devcoordinator2_api::params::HoldTestScratch,
    ) -> Result<devcoordinator2_api::results::TestScratchHold, ProtocolError> {
        let worktree = Path::new(&params.path);
        let (registration, uid, _) = self.inner.registry.registered_execution_source(worktree)?;
        let scope = self.registered_log_maintenance_scope(worktree, registration, uid)?;
        if self.log_run_active(worktree, &scope, &params.run_id) {
            return Err(ProtocolError::new(
                ErrorCode::Busy,
                "Wait for the selected run to finish before holding diagnostics.",
            ));
        }
        let _lock =
            devcoordinator2_executor_core::log_query::lock_retention(worktree).map_err(|_| {
                ProtocolError::new(ErrorCode::Busy, "Wait for test log maintenance to finish.")
            })?;
        crate::test_state::hold::set(worktree, &params.run_id, uid, params.until_ms)
            .map_err(state_error)
    }

    pub fn retire_aged_current_scratch(
        &self,
        params: RetireAgedCurrentScratch,
    ) -> Result<AgedCurrentScratch, ProtocolError> {
        use crate::test_state::current_scratch;
        use AgedCurrentScratchStatus as Status;

        current_scratch::validate(&params).map_err(|error| {
            ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "Invalid scratch retention selection",
            )
            .with_detail(error.to_string())
        })?;
        let worktree = Path::new(&params.path);
        let registry = &self.inner.registry;
        let (registration, uid) = match registry.registered_execution_source(worktree) {
            Ok((registration, uid, _)) => (registration, uid),
            Err(error) if error.code == ErrorCode::RepositoryNotFound => registry
                .registered_historical_retention_source(worktree)?
                .ok_or(error)?,
            Err(error) => return Err(error),
        };
        let scope = self.registered_log_maintenance_scope(worktree, registration, uid)?;
        let all = |status| current_scratch::selection_status(&params, status);
        let (mut files, recovery_directory) =
            if self.log_run_active(worktree, &scope, &params.run_id) {
                all(Status::Active)
            } else if crate::storage::evidence::run_is_protected(
                &self.inner.database,
                worktree,
                &params.run_id,
            )
            .map_err(|_| {
                ProtocolError::new(
                    ErrorCode::TestLogUnavailable,
                    "The selected run protection is unavailable.",
                )
            })? {
                all(Status::Protected)
            } else if let Err(error) = crate::storage::ensure_relocation_inactive(&[
                worktree.join(".devcoordinator/test/current/scratch")
            ]) {
                all(match error.message.as_str() {
                    "active_process" => Status::Active,
                    "mounted_path" => Status::Protected,
                    _ => Status::Unverified,
                })
            } else {
                let retention = self.inner.logs.retention()?;
                let cutoff = self
                    .aged_retention_cutoff(params.finished_before_ms, retention.max_age_seconds);
                let proof = current_scratch::producer_tree::assessment(
                    &self.inner.database,
                    &scope.registration,
                    &params,
                )?;
                current_scratch::retire(&params, scope.uid, cutoff, proof.as_ref(), || {
                    !self.log_run_active(worktree, &scope, &params.run_id)
                        && crate::storage::evidence::run_is_protected(
                            &self.inner.database,
                            worktree,
                            &params.run_id,
                        )
                        .is_ok_and(|protected| !protected)
                        && current_scratch::producer_tree::assessment(
                            &self.inner.database,
                            &scope.registration,
                            &params,
                        )
                        .is_ok_and(|latest| latest == proof)
                })
                .map_err(state_error)?
            };
        let directory = params.directory.as_ref().and_then(|_| files.pop());
        Ok(AgedCurrentScratch {
            directory,
            worktree_id: scope.registration.worktree_id,
            run_id: params.run_id,
            files,
            recovery_directory,
        })
    }

    fn aged_retention_cutoff(&self, requested_before_ms: u64, max_age_seconds: u32) -> u64 {
        let now_ms = (self.inner.clock.now_utc().unix_timestamp_nanos() / 1_000_000).max(0) as u64;
        requested_before_ms.min(now_ms.saturating_sub(u64::from(max_age_seconds) * 1000))
    }

    fn log_maintenance_scope(
        &self,
        worktree: &Path,
    ) -> Result<LogMaintenanceScope<'_>, ProtocolError> {
        let (registration, uid, _) = self.inner.registry.registered_execution_source(worktree)?;
        self.registered_log_maintenance_scope(worktree, registration, uid)
    }

    fn registered_log_maintenance_scope(
        &self,
        worktree: &Path,
        registration: devcoordinator2_api::results::RegisteredRepository,
        uid: u32,
    ) -> Result<LogMaintenanceScope<'_>, ProtocolError> {
        let worktree_id = &registration.worktree_id;
        let Some(guard) = self
            .inner
            .admission
            .try_worktree_guard(worktree_id)
            .map_err(admission_error)?
        else {
            return Err(ProtocolError::new(
                ErrorCode::Busy,
                "The selected worktree is admitting another test.",
            ));
        };
        let mut active_runs = self
            .inner
            .admission
            .active_run_ids()
            .map_err(admission_error)?
            .into_iter()
            .collect::<HashSet<_>>();
        if let Some(summary) = self
            .inner
            .store
            .read_current_summary(worktree)
            .map_err(state_error)?
            && summary.status == TestStatus::Running
        {
            active_runs.insert(summary.run_id);
        }
        if let Some(handle) = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(worktree_id)
        {
            active_runs.insert(handle.run_id.clone());
        }
        let units = self
            .inner
            .systemd
            .list_matching_units(&crate::ids::unit_glob(
                &self.inner.config.unit_prefix,
                worktree_id,
            ))
            .map_err(systemd_error)?;
        Ok(LogMaintenanceScope {
            registration,
            uid,
            active_runs,
            units,
            _guard: guard,
        })
    }

    fn log_run_active(
        &self,
        worktree: &Path,
        scope: &LogMaintenanceScope<'_>,
        run_id: &str,
    ) -> bool {
        let unit = crate::ids::unit_name(
            &self.inner.config.unit_prefix,
            &scope.registration.worktree_id,
            run_id.trim_start_matches('t'),
        );
        scope.active_runs.contains(run_id)
            || scope.units.contains(&unit)
            || self
                .inner
                .container_service
                .has_pending_run(worktree, run_id)
    }

    pub fn current_summary_ref(
        &self,
        path: &str,
        caller: &Caller,
    ) -> Option<devcoordinator2_api::results::CurrentTest> {
        let (worktree, _) = self.resolve(path, caller).ok()?;
        let summary = self.inner.store.read_current_summary(&worktree).ok()??;
        Some(devcoordinator2_api::results::CurrentTest {
            status: summary.status,
            run_id: summary.run_id,
        })
    }

    pub fn stop(
        &self,
        path: &str,
        reason: Option<String>,
        caller: &Caller,
    ) -> Result<StopTest, ProtocolError> {
        let (worktree, worktree_id) = self.resolve(path, caller)?;
        let summary = self
            .inner
            .store
            .read_current_summary(&worktree)
            .map_err(state_error)?
            .ok_or_else(test_not_found)?;
        let handle = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&worktree_id)
            .cloned();
        let Some(handle) = handle else {
            return Ok(StopTest::AlreadyFinished {
                run_id: summary.run_id,
                status: summary.status,
                already_finished: true,
            });
        };
        {
            let mut state = handle
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(status) = &state.final_status {
                return Ok(StopTest::AlreadyFinished {
                    run_id: handle.run_id.clone(),
                    status: status.clone(),
                    already_finished: true,
                });
            }
            state.stop = Some(RequestedStop {
                status: TestStatus::Cancelled,
                detail: reason,
                termination: None,
            });
        }
        self.stop_unit(&handle.unit)?;
        let state = handle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _) = handle
            .finalized
            .wait_timeout_while(state, STOP_WAIT, |state| !state.cleanup_complete)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let status = state.final_status.clone().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::UnitStopFailed,
                "test unit stopped but finalization did not complete",
            )
        })?;
        Ok(StopTest::Cancelled {
            run_id: handle.run_id.clone(),
            status,
        })
    }

    /// Called by the capacity sampler's single emergency worker. Only exact,
    /// currently owned test handles are eligible; deployment and foreign units
    /// never enter this list. Re-sample after cleanup instead of cancelling a
    /// whole batch based on stale host pressure.
    pub fn relieve_memory_pressure(
        &self,
        mut memory: impl FnMut() -> Option<HostMemory>,
    ) -> Result<Vec<String>, ProtocolError> {
        if !memory().is_some_and(HostMemory::emergency) {
            return Ok(Vec::new());
        }
        if self.inner.databases.prune_idle(true) && !memory().is_some_and(HostMemory::emergency) {
            return Ok(Vec::new());
        }
        let handles = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let source = HostMetricSource::new(Arc::clone(&self.inner.docker));
        let mut candidates = handles
            .into_iter()
            .filter_map(|handle| {
                let state = handle
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.final_status.is_some()
                    || state.stop.as_ref().is_some_and(|stop| {
                        stop.termination.as_ref()
                            != Some(
                                &devcoordinator2_api::results::RunTerminationReason::MemoryPressure,
                            )
                    })
                {
                    return None;
                }
                drop(state);
                let properties = self
                    .inner
                    .systemd
                    .show_unit(&handle.unit, &["ActiveState", "MemoryCurrent"])
                    .ok()?;
                if property(&properties, "ActiveState") != Some("active") {
                    return None;
                }
                let mut bytes = property(&properties, "MemoryCurrent")
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                let mut database_containers = handle.fixtures.containers();
                database_containers.extend(
                    handle
                        .containers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .iter()
                        .cloned(),
                );
                database_containers.sort();
                database_containers.dedup();
                for container in database_containers {
                    let cgroup = source.container_cgroup(container.as_str());
                    bytes = bytes.saturating_add(
                        self.inner
                            .systemd
                            .cgroup_memory_current(&cgroup)
                            .unwrap_or(0),
                    );
                }
                (bytes > 0).then_some((bytes, handle))
            })
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.run_id.cmp(&right.1.run_id))
        });
        let mut stopped = Vec::new();
        let mut containment_error = None;
        for (index, (_, handle)) in candidates.iter().enumerate() {
            let Some(host) = memory().filter(|host| host.emergency()) else {
                break;
            };
            // Do not kill negligible test wrappers when pressure belongs to
            // unrelated services. Several contributing tests count together.
            let remaining_bytes = candidates[index..]
                .iter()
                .fold(0_u64, |sum, (bytes, _)| sum.saturating_add(*bytes));
            if remaining_bytes < host.total / 100 {
                break;
            }
            {
                let mut state = handle
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.final_status.is_some()
                    || state.stop.as_ref().is_some_and(|stop| {
                        stop.termination.as_ref()
                            != Some(
                                &devcoordinator2_api::results::RunTerminationReason::MemoryPressure,
                            )
                    })
                {
                    continue;
                }
                state.stop = Some(RequestedStop {
                    status: TestStatus::Failed,
                    detail: None,
                    termination: Some(
                        devcoordinator2_api::results::RunTerminationReason::MemoryPressure,
                    ),
                });
            }
            if let Err(error) = self.stop_unit(&handle.unit) {
                containment_error = Some(error);
                continue;
            }
            let state = handle
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (state, _) = handle
                .finalized
                .wait_timeout_while(state, STOP_WAIT, |state| !state.cleanup_complete)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.cleanup_complete || state.final_status.is_none() {
                return Err(ProtocolError::new(
                    ErrorCode::UnitStopFailed,
                    "memory emergency test cleanup did not complete",
                ));
            }
            if !state.evidence_complete {
                containment_error = Some(ProtocolError::new(
                    ErrorCode::UnitStopFailed,
                    "memory emergency test stopped but its evidence could not be retained",
                ));
            }
            stopped.push(handle.run_id.clone());
        }
        if let Some(error) = containment_error {
            return Err(error);
        }
        Ok(stopped)
    }

    pub fn list_current(&self) -> Result<TestList, ProtocolError> {
        self.list_current_page(devcoordinator2_api::params::TestList::default())
    }

    pub fn list_current_page(
        &self,
        params: devcoordinator2_api::params::TestList,
    ) -> Result<TestList, ProtocolError> {
        if params.worktree_id.as_ref().is_some_and(|id| {
            params.repository_id.is_none()
                || params.after_worktree_id.is_some()
                || id.is_empty()
                || id.len() > 128
                || id.contains('\0')
        }) {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "use worktree_id with its exact repository_id and omit after_worktree_id",
            ));
        }
        let limit = usize::from(params.limit.unwrap_or(50));
        if !(1..=50).contains(&limit)
            || params
                .repository_id
                .as_ref()
                .is_some_and(|id| id.is_empty() || id.len() > 128 || id.contains('\0'))
            || params
                .after_worktree_id
                .as_ref()
                .is_some_and(|id| id.len() > 128 || id.contains('\0'))
        {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "test list requires limit 1..50 and bounded repository and worktree IDs",
            ));
        }
        let rows = self
            .inner
            .database
            .read(move |connection| {
                let sql = if params.worktree_id.is_some() {
                    "SELECT w.worktree_id,w.worktree_path,w.repository_id,r.display_name FROM worktrees w JOIN repositories r ON r.repository_id=w.repository_id WHERE r.archived_at IS NULL AND r.merged_into_repository_id IS NULL AND w.repository_id=$2 AND w.worktree_id=$1 LIMIT $3"
                } else if params.repository_id.is_some() {
                    "SELECT w.worktree_id,w.worktree_path,w.repository_id,r.display_name FROM worktrees w JOIN repositories r ON r.repository_id=w.repository_id WHERE r.archived_at IS NULL AND w.repository_id=$2 AND w.worktree_id>$1 ORDER BY w.worktree_id LIMIT $3"
                } else {
                    "SELECT w.worktree_id,w.worktree_path,w.repository_id,r.display_name FROM worktrees w JOIN repositories r ON r.repository_id=w.repository_id WHERE r.archived_at IS NULL AND w.worktree_id>$1 ORDER BY w.worktree_id LIMIT $2"
                };
                let mut statement = connection.prepare(sql)?;
                let decode = |row: &crate::database::Row<'_>| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    };
                let position = params.worktree_id.as_deref().or(params.after_worktree_id.as_deref()).unwrap_or("");
                let rows = if let Some(repository) = params.repository_id {
                    statement.query_map(crate::database::params![position, repository, limit + 1], decode)?
                } else {
                    statement.query_map(crate::database::params![position, limit + 1], decode)?
                };
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(database_error)?;
        let capacity = self.inner.capacity.snapshot()?;
        let active = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut runs = Vec::new();
        let mut sources = HashMap::new();
        let mut bytes = 0usize;
        let has_more = rows.len() > limit;
        let mut next_worktree_id = has_more.then(|| rows[limit - 1].0.clone());
        let mut last_visited = None;
        for (worktree_id, path, repository_id, display_name) in rows.into_iter().take(limit) {
            let worktree = PathBuf::from(&path);
            let Some(mut summary) = self
                .inner
                .store
                .read_current_summary(&worktree)
                .map_err(state_error)?
            else {
                last_visited = Some(worktree_id);
                continue;
            };
            if let Some(handle) = active.get(&worktree_id)
                && summary.status == TestStatus::Running
            {
                self.project_live(&mut summary, handle)?;
            }
            summary.capacity = Some(capacity.clone());
            reconcile_terminal_checks(&mut summary);
            compact_list_summary(&mut summary);
            bound_summary_response(&mut summary, 48 * 1024)?;
            let repository_source = sources
                .entry(repository_id.clone())
                .or_insert_with(|| {
                    let metadata = worktree.metadata().ok()?;
                    crate::repository::test_repository_source(
                        &worktree,
                        (
                            summary.execution_uid.unwrap_or(summary.caller_uid),
                            metadata.gid(),
                        ),
                    )
                })
                .clone();
            let row = TestListRow {
                worktree_id,
                worktree_path: path,
                repository_id,
                display_name,
                repository_source,
                earlier_visual_evidence: None,
                earlier_visual_evidence_error_code: None,
                visual_evidence: devcoordinator2_api::results::VisualEvidenceSummary {
                    status: "unavailable".to_owned(),
                    bundle_count: 0,
                    image_count: 0,
                    issue_count: 0,
                    issues_truncated: false,
                    error_code: None,
                },
                summary,
            };
            let row_bytes = serde_json::to_vec(&row)
                .map_err(|_| {
                    ProtocolError::new(ErrorCode::InternalError, "test row encoding failed")
                })?
                .len();
            if !runs.is_empty() && bytes.saturating_add(row_bytes) > 160 * 1024 {
                next_worktree_id = last_visited;
                break;
            }
            bytes += row_bytes;
            last_visited = Some(row.worktree_id.clone());
            runs.push(row);
        }
        Ok(TestList {
            runs,
            next_worktree_id,
        })
    }

    /// Called before exposing the candidate socket. Releasing the installation
    /// fence must not admit new work into startup's orphan scan or activity reset.
    pub fn defer_recovery(&self) {
        self.inner.recovering.send_replace(true);
    }

    pub fn recover(&self) -> Result<(), ProtocolError> {
        self.defer_recovery();
        let result = self.recover_previous_daemon();
        self.inner.recovering.send_replace(false);
        result
    }

    fn recover_previous_daemon(&self) -> Result<(), ProtocolError> {
        let pattern = format!("{}-*.service", self.inner.config.unit_prefix);
        for unit in self
            .inner
            .systemd
            .list_matching_units(&pattern)
            .map_err(systemd_error)?
        {
            let _ = self.stop_unit(&unit);
        }
        let recorded = self.inner.container_service.recover_registered()?;
        let labels = BTreeMap::from([
            (
                "devcoordinator2.instance".into(),
                self.inner.config.unit_prefix.clone(),
            ),
            ("devcoordinator2.purpose".into(), "test".into()),
        ]);
        if let Ok(containers) = self.inner.docker.list_ids_by_labels(&labels) {
            self.remove_containers(&containers, &recorded);
        }
        self.reconcile_orphans()?;
        self.inner.admission.reset().map_err(admission_error)
    }

    fn resolve_history_worktree(
        &self,
        path: &str,
        caller: &Caller,
    ) -> Result<PathBuf, ProtocolError> {
        if !Path::new(path).is_absolute() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "path must be absolute",
            ));
        }
        if !caller.is_console() {
            let info = resolve_worktree(Path::new(path), Some((caller.uid, caller.gid)))?;
            self.inner.registry.preview_source_identity(&info)?;
            return Ok(info.worktree_root);
        }
        let requested = path.to_owned();
        self.inner
            .database
            .read(move |connection| {
                connection
                    .query_row(
                        "SELECT worktree_path FROM worktrees WHERE worktree_path=$1",
                        [&requested],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?
            .map(PathBuf::from)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::RepositoryNotFound,
                    "No registered worktree matches this request.",
                )
            })
    }

    fn resolve(&self, path: &str, caller: &Caller) -> Result<(PathBuf, String), ProtocolError> {
        if caller.is_console() {
            let worktree = self.resolve_history_worktree(path, caller)?;
            let requested = path.to_owned();
            let id = self
                .inner
                .database
                .read(move |connection| {
                    connection
                        .query_row(
                            "SELECT worktree_id FROM worktrees WHERE worktree_path=$1",
                            [requested],
                            |row| row.get::<_, String>(0),
                        )
                        .map_err(DatabaseError::from)
                })
                .map_err(database_error)?;
            return Ok((worktree, id));
        }
        let info = resolve_worktree(Path::new(path), Some((caller.uid, caller.gid)))?;
        let (_, worktree_id) = self.inner.registry.observed_identity_for_info(&info)?;
        Ok((info.worktree_root, worktree_id))
    }

    fn execution_source(
        &self,
        path: &str,
        caller: &Caller,
    ) -> Result<(devcoordinator2_api::results::RegisteredRepository, u32, u32), ProtocolError> {
        if caller.is_console() {
            self.inner
                .registry
                .registered_execution_source(Path::new(path))
        } else {
            Ok((
                self.inner
                    .registry
                    .register(Path::new(path), caller.uid, caller.gid)?,
                caller.uid,
                caller.gid,
            ))
        }
    }

    fn validate_executables(
        &self,
        worktree: &Path,
        specification: &TestSpec,
        selected: &[CheckPlan],
        uid: u32,
        gid: u32,
    ) -> Result<(), ProtocolError> {
        for check in selected {
            for command in [&check.command, &check.discover, &check.case_command]
                .into_iter()
                .flatten()
            {
                let executable = &command[0];
                if resolve_program(
                    self.inner.command.as_ref(),
                    (uid, gid),
                    worktree,
                    &check.cwd,
                    executable,
                    command_path(check, &specification.env),
                )
                .is_none()
                {
                    return Err(ProtocolError::new(
                        ErrorCode::TestStartFailed,
                        format!(
                            "check {:?} executable {:?} is unavailable",
                            check.name, executable
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn build_plan(
        &self,
        specification: &TestSpec,
        selected: &[CheckPlan],
        run_id: &str,
        worktree: &Path,
        coverage: &RunCoverage,
        reused: BTreeMap<String, Vec<devcoordinator2_executor_protocol::ArtifactReceipt>>,
    ) -> Result<ExecutionPlan, ProtocolError> {
        let (current_path, log_path) = TestRunStore::run_paths(worktree, run_id);
        let selected_names = selected
            .iter()
            .map(|check| check.name.as_str())
            .collect::<HashSet<_>>();
        let checks = selected
            .iter()
            .cloned()
            .map(|mut check| -> Result<CheckPlan, ProtocolError> {
                check
                    .invalidates
                    .retain(|name| selected_names.contains(name.as_str()));
                let relative = Path::new(&check.cwd).strip_prefix(worktree).map_err(|_| {
                    ProtocolError::new(
                        ErrorCode::TestStartFailed,
                        format!(
                            "check {:?} working directory escaped the worktree",
                            check.name
                        ),
                    )
                })?;
                check.cwd = if relative.as_os_str().is_empty() {
                    ".".into()
                } else {
                    relative.to_string_lossy().into_owned()
                };
                Ok(check)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let plan = ExecutionPlan {
            supervised_input: coverage.supervised_input.clone(),
            database_checks: selected
                .iter()
                .filter(|check| {
                    postgres_for_check(specification, &check.name).is_some_and(|pg| !pg.cases_only)
                })
                .map(|check| check.name.clone())
                .collect(),
            fixture_program: (specification.postgres.is_some()
                || !specification.postgres_instances.is_empty())
            .then(|| self.inner.executor.to_string_lossy().into_owned()),
            environment_files: BTreeMap::new(),
            schema: Schema2,
            run_id: run_id.into(),
            test: specification.name.clone(),
            worktree_root: worktree.to_string_lossy().into_owned(),
            current_dir: current_path.to_string_lossy().into_owned(),
            log_dir: log_path.to_string_lossy().into_owned(),
            requested_tier: coverage.requested_tier,
            readiness_eligible: coverage.readiness_eligible(),
            proof: coverage.proof,
            selection: coverage.selection.clone(),
            origin_run_id: coverage.origin_run_id.clone(),
            source_digest: coverage.source_digest.clone(),
            config_digest: coverage.config_digest.clone(),
            reused,
            case_selection: coverage.case_selection.clone(),
            postgres_databases: BTreeMap::new(),
            reused_qualifications: Default::default(),
            checks,
        };
        Ok(plan)
    }

    fn verify_launch(
        &self,
        handle: &RunHandle,
        process: &mut dyn UnitProcess,
        capture_failures: &[Arc<AtomicBool>],
    ) -> Result<LaunchState, ProtocolError> {
        let deadline = self.inner.monotonic.seconds() + LAUNCH_VERIFY.as_secs_f64();
        let observation_failed = || {
            launch::unconfirmed(
                handle,
                "unit_observation_failed",
                "The system manager could not confirm the test unit.",
            )
        };
        let check_capture = || {
            if capture_failures
                .iter()
                .any(|failed| failed.load(Ordering::SeqCst))
            {
                return Err(launch::unconfirmed(
                    handle,
                    "capture_failed",
                    "Executor output capture failed during launch.",
                ));
            }
            Ok(())
        };
        let poll_launcher = |process: &mut dyn UnitProcess| {
            process.try_wait().map_err(|_| {
                launch::unconfirmed(
                    handle,
                    "launcher_unavailable",
                    "The systemd-run process could not be observed.",
                )
            })
        };
        let mut final_read = false;
        let mut mismatched = false;
        loop {
            check_capture()?;
            // A manager read started within the window may finish after it
            // with a stale snapshot. Confirm the same child and unit once,
            // without restarting the ten-second window or spawning again.
            let exited = if final_read {
                poll_launcher(process)?
            } else {
                None
            };
            // --pipe reports the exact child's exit even after collection.
            if exited.is_some_and(|status| status.success()) && !mismatched {
                return Ok(LaunchState::Exited);
            }
            let fields = &["ActiveState", "MainPID", "Result", "ExecMainStatus"];
            let properties = if final_read {
                self.inner
                    .systemd
                    .show_unit_with_timeout(&handle.unit, fields, LAUNCH_CONFIRMATION)
            } else {
                self.inner.systemd.show_unit(&handle.unit, fields)
            };
            check_capture()?;
            if matches!(properties, Err(crate::systemd::SystemdError::Invalid(_))) {
                return Err(observation_failed());
            }
            let observed = properties.as_deref().unwrap_or_default();
            let active = property(observed, "ActiveState") == Some("active");
            let owner = property(observed, "MainPID")
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|pid| active && *pid != 0)
                .and_then(|pid| self.inner.systemd.process_uids(pid));
            let status = match exited {
                Some(status) => Some(status),
                None => poll_launcher(process)?,
            };
            // A later matching PID or successful launcher cannot undo an
            // observed process running under the wrong account.
            mismatched |= owner.is_some_and(|uids| uids != [handle.caller_uid; 4]);
            if owner.is_some() && !mismatched && status.is_none() {
                return Ok(LaunchState::Active);
            }
            if mismatched && (status.is_some() || final_read) {
                return Err(launch::unconfirmed(
                    handle,
                    "unit_identity_mismatch",
                    "The unit process owner did not match the test execution account.",
                ));
            }
            if let Some(status) = status {
                if status.success() {
                    return Ok(LaunchState::Exited);
                }
                // A failed check is still an executed test. A nonzero
                // launcher status alone cannot distinguish it from a failed
                // launch. Only the exact unit can confirm an executor exit.
                let ran = if final_read {
                    properties
                } else {
                    self.inner.systemd.show_unit_with_timeout(
                        &handle.unit,
                        &["Result", "ExecMainStatus"],
                        LAUNCH_CONFIRMATION,
                    )
                };
                check_capture()?;
                if let Ok(ran) = ran
                    && property(&ran, "Result").is_some_and(|value| !value.is_empty())
                    && property(&ran, "ExecMainStatus")
                        .and_then(|value| value.parse::<i32>().ok())
                        .is_some_and(|code| (1..200).contains(&code))
                {
                    return Ok(LaunchState::Exited);
                }
                return Err(launch::unconfirmed(
                    handle,
                    "launcher_failed",
                    &format!("Launch failed (systemd-run exit {status})."),
                ));
            }
            // A failed invocation that consumed the entire window may be
            // just as inconclusive as a stale read. Never retry early errors
            // or issue a second confirmation.
            if properties.is_err() && (final_read || self.inner.monotonic.seconds() < deadline) {
                return Err(observation_failed());
            }
            if final_read {
                if active {
                    return Err(launch::unconfirmed(
                        handle,
                        "unit_identity_unavailable",
                        "The reported unit process and its owner could not be verified.",
                    ));
                }
                return Err(launch::unconfirmed(
                    handle,
                    "launch_unconfirmed",
                    "No running test process or completed launcher was confirmed in time.",
                ));
            }
            thread::sleep(LOOP_WAKE);
            final_read = mismatched || self.inner.monotonic.seconds() >= deadline;
        }
    }

    fn spawn_reaper(
        &self,
        handle: Arc<RunHandle>,
        mut process: Box<dyn UnitProcess>,
        stdout: Drain,
        stderr: Drain,
    ) -> Result<(), ProtocolError> {
        let lifecycle = self.clone();
        thread::Builder::new()
            .spawn(move || {
                struct SupervisorGuard(Arc<AtomicBool>, Arc<Notify>);
                impl Drop for SupervisorGuard {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                        self.1.notify_one();
                    }
                }
                let _supervisor = SupervisorGuard(
                    Arc::clone(&handle.supervisor_alive),
                    Arc::clone(&lifecycle.inner.reconcile_wake),
                );
                let stdout_failed = stdout.failure_flag();
                let stderr_failed = stderr.failure_flag();
                let (sender, receiver) = mpsc::sync_channel(1);
                let waiter = thread::spawn(move || {
                    let _ = sender.send(process.wait());
                });
                let mut stop_requested = false;
                let exit = loop {
                    match receiver.recv_timeout(Duration::from_millis(100)) {
                        Ok(exit) => break exit.ok(),
                        Err(RecvTimeoutError::Disconnected) => break None,
                        Err(RecvTimeoutError::Timeout) => {
                            if !stop_requested
                                && (stdout_failed.load(Ordering::SeqCst)
                                    || stderr_failed.load(Ordering::SeqCst))
                            {
                                let _ = lifecycle.stop_unit(&handle.unit);
                                stop_requested = true;
                            }
                        }
                    }
                };
                let _ = waiter.join();
                lifecycle.finalize(&handle, exit, Drain::finish_both(stdout, stderr));
                let _ = lifecycle.inner.systemd.reset_failed(&handle.unit);
                let mut runs = lifecycle
                    .inner
                    .runs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if runs
                    .get(&handle.worktree_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &handle))
                {
                    runs.remove(&handle.worktree_id);
                }
            })
            .map(|_| ())
            .map_err(|error| {
                ProtocolError::new(ErrorCode::TestStartFailed, "cannot start test supervisor")
                    .with_detail(error.to_string())
            })
    }

    fn finalize(&self, handle: &RunHandle, exit: Option<ExitStatus>, completion_verified: bool) {
        if handle
            .finalizing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let creation_sealed = self
            .inner
            .store
            .seal_container_creation(
                &handle.worktree,
                &handle.current,
                &handle.run_id,
                handle.caller_uid,
                handle.caller_gid,
            )
            .is_ok();
        let (report, report_issue) = self.report_snapshot(handle, true);
        let properties = self
            .inner
            .systemd
            .show_unit(&handle.unit, &["Result", "ExecMainStatus"])
            .unwrap_or_default();
        let requested_stop = {
            let mut state = handle
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.final_status.is_some() {
                return;
            }
            state.stop.take()
        };
        let (mut status, exit_code, termination) = if let Some(stop) = requested_stop {
            let termination = if stop.termination.is_some() {
                stop.termination
            } else if stop.status == TestStatus::Superseded {
                Some(devcoordinator2_api::results::RunTerminationReason::Superseded)
            } else if stop.detail.is_some() {
                Some(devcoordinator2_api::results::RunTerminationReason::OperatorCancelled)
            } else {
                None
            };
            (stop.status, None, termination)
        } else if property(&properties, "Result") == Some("timeout") {
            (
                TestStatus::TimedOut,
                None,
                Some(devcoordinator2_api::results::RunTerminationReason::TimedOut),
            )
        } else if exit.as_ref().and_then(ExitStatus::code) == Some(STORAGE_EXHAUSTED_EXIT)
            || (property(&properties, "Result") == Some("exit-code")
                && property(&properties, "ExecMainStatus").and_then(|code| code.parse().ok())
                    == Some(STORAGE_EXHAUSTED_EXIT))
        {
            (
                TestStatus::Failed,
                Some(STORAGE_EXHAUSTED_EXIT),
                Some(RunTerminationReason::StorageExhausted),
            )
        } else if completion_verified
            && exit.as_ref().is_some_and(ExitStatus::success)
            && report
                .as_ref()
                .is_some_and(|report| report.status == RunStatus::Passed)
        {
            (TestStatus::Passed, Some(0), None)
        } else {
            (
                TestStatus::Failed,
                exit.and_then(|status| status.code()),
                None,
            )
        };
        let fixtures_cleaned = handle.fixtures.finish();
        let cleanup_caller = Caller {
            via_edge: false,
            pid: 0,
            uid: handle.caller_uid,
            gid: handle.caller_gid,
            client_kind: ClientKind::Other,
            model: None,
            effort: None,
            client_session: None,
            work: handle.work.clone(),
            identity: None,
        };
        let container_cleanup = self.inner.container_service.cleanup_run(
            &handle.worktree.to_string_lossy(),
            &handle.run_id,
            &cleanup_caller,
        );
        let container_cleanup_complete = container_cleanup
            .as_ref()
            .is_ok_and(|summary| summary.cleanup_completed && summary.failed_operations == 0);
        if (!creation_sealed || !fixtures_cleaned || !container_cleanup_complete)
            && status == TestStatus::Passed
        {
            status = TestStatus::Failed;
        }
        self.remove_containers_scoped(
            &handle
                .containers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            &handle.worktree,
            Some(&handle.run_id),
        );
        let mut summary = handle.coverage.summary(
            &handle.run_id,
            &handle.started_at,
            handle.requester_uid,
            &handle.client,
        );
        summary.execution_uid =
            (handle.requester_uid != handle.caller_uid).then_some(handle.caller_uid);
        summary.work = handle.work.clone();
        summary.report_issue = report_issue;
        terminal_status(
            &mut summary,
            status.clone(),
            self.timestamp()
                .unwrap_or_else(|_| handle.started_at.clone()),
            (self.inner.monotonic.seconds() - handle.started_mono).max(0.0),
            exit_code,
            termination,
        );
        summary.stdout_bytes_observed = handle.stdout_bytes.load(Ordering::SeqCst);
        summary.stderr_bytes_observed = handle.stderr_bytes.load(Ordering::SeqCst);
        if let Ok(cleanup) = &container_cleanup {
            if !cleanup.records.is_empty() {
                summary.native_execution_started = Some(cleanup.native_execution_started);
                summary.container_cleanup_status = Some(cleanup.cleanup_status);
                summary.container_lifecycle_ref =
                    Some(crate::test_state::CONTAINER_LIFECYCLE_FILE.into());
            }
        } else if !container_cleanup_complete {
            summary.container_cleanup_status =
                Some(devcoordinator2_api::test_containers::ContainerCleanupStatus::Failed);
            summary.container_lifecycle_ref =
                Some(crate::test_state::CONTAINER_LIFECYCLE_FILE.into());
        }
        if !creation_sealed {
            summary.container_cleanup_status =
                Some(devcoordinator2_api::test_containers::ContainerCleanupStatus::Failed);
        }
        let mut retry_evidence_written = true;
        if let Some(report) = report
            .as_ref()
            .filter(|report| report_matches(handle, report))
        {
            let _ = apply_report(&mut summary, report);
            self.inner.capacity.project_admission(&mut summary, false);
            retry_evidence_written = self
                .inner
                .store
                .record_evidence(
                    &handle.worktree,
                    report,
                    &status,
                    summary.work.as_ref(),
                    handle.caller_uid,
                    handle.caller_gid,
                )
                .is_ok();
        }
        reconcile_terminal_checks(&mut summary);
        let summary_written = self
            .inner
            .store
            .write_summary(
                &handle.current,
                &summary,
                handle.caller_uid,
                handle.caller_gid,
            )
            .is_ok();
        let history_written = self
            .inner
            .store
            .record_history(
                &handle.worktree,
                &summary,
                handle.caller_uid,
                handle.caller_gid,
            )
            .is_ok();
        // A superseding start can register as soon as it sees final_status.
        // Release the prior capacity ownership first, outside the state lock.
        let _ = self.inner.capacity.unregister_run(&handle.run_id);
        let mut state = handle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.final_status = Some(status.clone());
        state.terminal_summary = Some(summary.clone());
        state.evidence_complete = summary_written && history_written && retry_evidence_written;
        if state.evidence_complete {
            state.evidence_complete = self
                .inner
                .store
                .finish_log_finalization(&handle.worktree, &handle.run_id)
                .is_ok();
        }
        handle.finalized.notify_all();
        drop(state);
        // Publish the terminal summary before releasing admission. A
        // superseding start already holds the admission state lock; notifying
        // it first avoids a lock inversion while still keeping the prior run
        // in the activity receipt until that guard advances the successor.
        let _ = self.inner.admission.finished(&handle.run_id);
        self.inner
            .logs
            .notify_run_finished(&handle.worktree, &handle.run_id);
        self.inner.reconcile_wake.notify_one();
        self.publish_event(TestLifecycleEvent {
            remote_checks: remote_checks(&summary),
            reply_origin: handle.reply_origin.clone(),
            database_incidents: handle.fixtures.database_incidents(
                report
                    .as_ref()
                    .filter(|report| report_matches(handle, report)),
            ),
            requester: handle.requester.clone(),
            kind: "test.finished",
            run_id: handle.run_id.clone(),
            test: handle.coverage.test.clone(),
            status: Some(status),
            exit_code,
            repository_id: handle.repository_id.clone(),
            worktree_id: handle.worktree_id.clone(),
            duration_seconds: summary.duration_seconds,
            caller_uid: handle.requester_uid,
            client: handle.client.clone(),
            requested_tier: Some(summary.requested_tier),
            proof: Some(summary.proof),
            cleanup_failed: !creation_sealed || !fixtures_cleaned || !container_cleanup_complete,
            termination_reason: summary.termination_reason,
        });
        let mut state = handle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.cleanup_complete = fixtures_cleaned && container_cleanup_complete;
        handle.finalized.notify_all();
    }

    fn project_live(
        &self,
        summary: &mut TestSummary,
        handle: &RunHandle,
    ) -> Result<(), ProtocolError> {
        if let Some(terminal) = handle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .terminal_summary
            .clone()
        {
            *summary = terminal;
            return Ok(());
        }
        summary.stdout_bytes_observed = handle.stdout_bytes.load(Ordering::SeqCst);
        summary.stderr_bytes_observed = handle.stderr_bytes.load(Ordering::SeqCst);
        let (report, issue) = self.report_snapshot(handle, false);
        summary.report_issue = issue;
        if let Some(report) = report {
            apply_report(summary, &report).map_err(state_error)?;
            self.inner.capacity.project_admission(summary, true);
        }
        if summary.report_issue.is_some() {
            summary.readiness_eligible = false;
        }
        Ok(())
    }

    fn report_snapshot(
        &self,
        handle: &RunHandle,
        terminal: bool,
    ) -> (
        Option<ExecutionReport>,
        Option<devcoordinator2_api::results::TestReportIssue>,
    ) {
        use crate::test_state::TestStateError;
        use devcoordinator2_api::results::TestReportIssue;
        match self.inner.store.read_report(&handle.current) {
            Ok(Some(report))
                if !report_matches(handle, &report)
                    || (report.supervised_input.is_some()
                        && report.status == RunStatus::Passed
                        && !self.inner.capacity.input_delivered(&handle.run_id)) =>
            {
                (None, Some(TestReportIssue::IdentityMismatch))
            }
            Ok(Some(report)) => {
                let issue = (terminal && report.status == RunStatus::Running)
                    .then_some(TestReportIssue::Incomplete);
                (Some(report), issue)
            }
            Ok(None) => (None, terminal.then_some(TestReportIssue::Missing)),
            Err(
                TestStateError::Filesystem(_)
                | TestStateError::StorageExhausted
                | TestStateError::Busy,
            ) => (None, Some(TestReportIssue::Unreadable)),
            Err(TestStateError::Json(_) | TestStateError::Invalid(_)) => {
                (None, Some(TestReportIssue::Invalid))
            }
        }
    }

    fn supersede_prior(
        &self,
        worktree: &Path,
        worktree_id: &str,
        replace_run_id: Option<&str>,
    ) -> Result<Option<String>, ProtocolError> {
        let previous = self.current_handle(worktree_id);
        if let Some(expected) = replace_run_id
            && previous
                .as_ref()
                .is_none_or(|owner| owner.run_id != expected)
        {
            return Err(launch::changed_owner(previous.as_deref()));
        }
        if let Some(previous) = previous {
            let mut state = previous
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(expected) = replace_run_id {
                if previous.run_id != expected
                    || state.final_status.is_some()
                    || state.stop.is_some()
                    || previous.finalizing.load(Ordering::Acquire)
                {
                    return Err(launch::changed_owner(Some(&previous)));
                }
                state.stop = Some(RequestedStop {
                    status: TestStatus::Superseded,
                    detail: None,
                    termination: None,
                });
                drop(state);
                if let Err(error) = self.stop_unit(&previous.unit) {
                    // A failed stop cannot abandon ownership or authorize a
                    // later caller to silently supersede this run.
                    let mut state = previous
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if state
                        .stop
                        .as_ref()
                        .is_some_and(|stop| stop.status == TestStatus::Superseded)
                        && state.final_status.is_none()
                    {
                        state.stop = None;
                    }
                    return Err(error);
                }
                let state = previous
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (state, wait) = previous
                    .finalized
                    .wait_timeout_while(state, STOP_WAIT, |state| state.final_status.is_none())
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if wait.timed_out() {
                    return Err(ProtocolError::new(
                        ErrorCode::UnitStopFailed,
                        "superseded test did not finalize after its unit stopped",
                    ));
                }
                if state.final_status != Some(TestStatus::Superseded) {
                    return Err(launch::changed_owner(Some(&previous)));
                }
            } else if state.final_status.is_none() {
                return Err(launch::changed_owner(Some(&previous)));
            }
        }
        let labels = BTreeMap::from([
            (
                "devcoordinator2.instance".into(),
                self.inner.config.unit_prefix.clone(),
            ),
            ("devcoordinator2.purpose".into(), "test".into()),
            ("devcoordinator2.worktree".into(), worktree_id.into()),
        ]);
        if let Ok(mut containers) = self.inner.docker.list_ids_by_labels(&labels) {
            containers.retain(|container| !self.inner.databases.owns(container));
            self.remove_containers_scoped(&containers, worktree, None);
        }
        Ok(replace_run_id.map(str::to_owned))
    }

    fn stop_unit(&self, unit: &str) -> Result<(), ProtocolError> {
        let cgroup = self
            .inner
            .systemd
            .control_group_path(unit)
            .map_err(systemd_error)?;
        self.inner.systemd.stop_unit(unit).map_err(systemd_error)?;
        if !self
            .inner
            .systemd
            .prove_cgroup_empty(cgroup.as_deref(), Duration::from_secs(15))
        {
            return Err(ProtocolError::new(
                ErrorCode::UnitStopFailed,
                format!("cgroup of {unit} still has processes after stop"),
            ));
        }
        self.inner.systemd.reset_failed(unit).map_err(systemd_error)
    }

    fn remove_containers_scoped(
        &self,
        containers: &[ExactContainerId],
        worktree: &Path,
        run_id: Option<&str>,
    ) {
        if containers.is_empty() {
            return;
        }
        if let Ok(protection) = self
            .inner
            .container_service
            .protection_for_scope(worktree, run_id)
        {
            self.remove_containers(containers, &protection);
        }
    }

    fn remove_containers(&self, containers: &[ExactContainerId], protection: &ContainerProtection) {
        for container in containers {
            // Typed ownership has its own durable cleanup receipt and lease.
            // Keep this fallback only for containers from the legacy path.
            if !matches!(
                self.inner
                    .container_service
                    .is_recorded_container(container, protection),
                Ok(false)
            ) {
                continue;
            }
            let _ = self.inner.docker.remove_container(container, true);
        }
    }

    fn rollback_accepted_start(
        &self,
        worktree: &Path,
        run_id: &str,
        containers: &[ExactContainerId],
    ) {
        self.remove_containers_scoped(containers, worktree, Some(run_id));
        let _ = self.inner.capacity.unregister_run(run_id);
        let _ = self.inner.admission.finished(run_id);
        self.cleanup_unstarted(worktree, run_id);
    }

    fn cleanup_unstarted(&self, worktree: &Path, run_id: &str) {
        let _ = self.inner.store.remove_current(worktree);
        let _ = self.inner.store.remove_log_run(worktree, run_id);
    }

    fn publish_event(&self, event: TestLifecycleEvent) {
        if let Some(sink) = self
            .inner
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            sink.publish(event);
        }
    }

    fn run_id(&self) -> Result<String, ProtocolError> {
        let timestamp = self
            .inner
            .clock
            .now_utc()
            .format(RUN_FORMAT)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::InternalError, "cannot format test run ID")
                    .with_detail(error.to_string())
            })?;
        let mut random = [0_u8; 3];
        self.inner.random.fill(&mut random).map_err(|error| {
            ProtocolError::new(ErrorCode::InternalError, "cannot create test run ID")
                .with_detail(error.to_string())
        })?;
        let suffix = if self.supervised.is_some() {
            crate::test_state::SUPERVISED_RUN_SUFFIX
        } else {
            ""
        };
        Ok(format!("t{timestamp}-{}{suffix}", lower_hex(&random)))
    }

    fn timestamp(&self) -> Result<String, ProtocolError> {
        self.inner
            .clock
            .now_utc()
            .format(TIMESTAMP_FORMAT)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::InternalError, "cannot format test timestamp")
                    .with_detail(error.to_string())
            })
    }
}

fn selected_closure(
    configured: &[CheckPlan],
    requested: &[String],
    tier: ValidationTier,
) -> Result<Vec<CheckPlan>, ProtocolError> {
    let by_name = configured
        .iter()
        .map(|check| (check.name.as_str(), check))
        .collect::<HashMap<_, _>>();
    if requested.iter().collect::<HashSet<_>>().len() != requested.len() {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            "check selection contains duplicates",
        ));
    }
    let missing = requested
        .iter()
        .filter(|name| !by_name.contains_key(name.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            format!("unknown checks: {}", missing.join(", ")),
        ));
    }
    let excluded = requested
        .iter()
        .filter(|name| {
            by_name[name.as_str()].tier > tier
                && by_name[name.as_str()].phase
                    != devcoordinator2_executor_protocol::CheckPhase::Cleanup
        })
        .cloned()
        .collect::<Vec<_>>();
    if !excluded.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            format!(
                "checks are outside requested {} tier: {}",
                tier_name(tier),
                excluded.join(", ")
            ),
        ));
    }
    if requested.is_empty() {
        let selected = configured
            .iter()
            .filter(|check| check.tier <= tier)
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                format!("no checks are configured for the {} tier", tier_name(tier)),
            ));
        }
        return Ok(include_cleanup(configured, selected));
    }
    let mut included = requested.iter().cloned().collect::<HashSet<_>>();
    let mut pending = requested.to_vec();
    while let Some(name) = pending.pop() {
        let check = by_name[&name.as_str()];
        for dependency in check.after.iter().chain(&check.requires) {
            if included.insert(dependency.clone()) {
                pending.push(dependency.clone());
            }
        }
    }
    Ok(include_cleanup(
        configured,
        configured
            .iter()
            .filter(|check| {
                included.contains(&check.name)
                    && (check.tier <= tier
                        || check.phase == devcoordinator2_executor_protocol::CheckPhase::Cleanup)
            })
            .cloned()
            .collect(),
    ))
}

fn include_cleanup(configured: &[CheckPlan], mut selected: Vec<CheckPlan>) -> Vec<CheckPlan> {
    use devcoordinator2_executor_protocol::CheckPhase;
    let mut included = selected
        .iter()
        .map(|check| check.name.clone())
        .collect::<HashSet<_>>();
    loop {
        let mut changed = false;
        for check in configured
            .iter()
            .filter(|check| check.phase == CheckPhase::Cleanup)
        {
            if !included.contains(&check.name)
                && (check.after.is_empty() && check.requires.is_empty()
                    || check
                        .after
                        .iter()
                        .chain(&check.requires)
                        .any(|name| included.contains(name)))
            {
                included.insert(check.name.clone());
                selected.push(check.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let ordinary = selected
        .iter()
        .filter(|check| check.phase != CheckPhase::Cleanup)
        .map(|check| check.name.clone())
        .collect::<Vec<_>>();
    for check in selected
        .iter_mut()
        .filter(|check| check.phase == CheckPhase::Cleanup)
    {
        let whole_run = check.after.is_empty() && check.requires.is_empty();
        check.after.retain(|name| included.contains(name));
        check.requires.retain(|name| included.contains(name));
        if whole_run {
            check.after.extend(ordinary.iter().cloned());
        }
    }
    selected
}

fn validate_retry(
    origin: &RetryEvidence,
    check: &str,
    specification: &TestSpec,
) -> Result<(), ProtocolError> {
    let source_test = if origin.targets.is_empty() {
        specification.name.clone()
    } else {
        crate::repository_config::composed_test_name(&origin.config_digest, &specification.targets)
    };
    if origin.test != source_test || origin.targets != specification.targets {
        return Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            "retry evidence belongs to another test",
        ));
    }
    if !specification
        .checks
        .iter()
        .any(|candidate| candidate.name == check)
        && crate::test_databases::shared_phase_tier(specification, check).is_none()
    {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            format!("unknown check: {check}"),
        ));
    }
    if origin.status != RunStatus::Failed
        || !origin.checks.iter().any(|candidate| {
            candidate.name == check
                && matches!(
                    candidate.status,
                    LeafStatus::Failed | LeafStatus::TimedOut | LeafStatus::Cancelled
                )
        })
    {
        return Err(ProtocolError::new(
            ErrorCode::TestStartFailed,
            "only a failed, timed-out, or cancelled check from that complete run can retry",
        ));
    }
    Ok(())
}

fn bound_summary_response(summary: &mut TestSummary, budget: usize) -> Result<(), ProtocolError> {
    while serde_json::to_vec(summary)
        .map_err(|_| ProtocolError::new(ErrorCode::InternalError, "test summary encoding failed"))?
        .len()
        > budget
    {
        if let Some(checks) = &mut summary.checks
            && checks.iter().any(|check| !check.cases.is_empty())
        {
            for check in checks.iter_mut().filter(|check| !check.cases.is_empty()) {
                check.cases.truncate(check.cases.len() / 2);
                check.cases_truncated = true;
            }
        } else if let Some(failures) = &mut summary.failure_index
            && !failures.is_empty()
        {
            failures.truncate(failures.len() / 2);
            summary.failure_index_truncated = Some(true);
        } else if let Some(checks) = &mut summary.checks
            && !checks.is_empty()
        {
            checks.truncate(checks.len() / 2);
            summary.checks_truncated = Some(true);
        } else {
            return Err(ProtocolError::new(
                ErrorCode::InternalError,
                "test summary metadata exceeds response budget",
            ));
        }
    }
    Ok(())
}

fn compact_list_summary(summary: &mut TestSummary) {
    if let Some(checks) = &mut summary.checks {
        if checks.len() > 8 {
            summary.checks_truncated = Some(true);
            checks.truncate(8);
        }
        for check in checks {
            if !check.cases.is_empty() {
                check.cases_truncated = true;
                check.cases.clear();
            }
            check.streams.clear();
        }
    }
    if summary
        .failure_index
        .as_ref()
        .is_some_and(|failures| !failures.is_empty())
    {
        summary.failure_index_truncated = Some(true);
        summary.failure_index = Some(Vec::new());
    }
}

fn close_execution_observation(
    execution: Option<&mut devcoordinator2_api::results::ExecutionProgress>,
) {
    if let Some(execution) = execution {
        execution.finished += execution.waiting + execution.admitted + execution.executing;
        execution.waiting = 0;
        execution.admitted = 0;
        execution.executing = 0;
    }
}

fn reconcile_terminal_checks(summary: &mut TestSummary) {
    use devcoordinator2_api::results::LeafStatus;
    if summary.report_issue.is_some()
        || matches!(
            summary.termination_reason,
            Some(RunTerminationReason::MemoryPressure | RunTerminationReason::StorageExhausted)
        )
    {
        summary.readiness_eligible = false;
    }
    if summary.status == TestStatus::Running {
        return;
    }
    let interrupted = if summary.status == TestStatus::TimedOut {
        LeafStatus::TimedOut
    } else {
        LeafStatus::Cancelled
    };
    if let Some(counts) = summary.check_summary.as_mut() {
        let running = counts.insert("running".into(), 0).unwrap_or(0);
        let pending = counts.insert("pending".into(), 0).unwrap_or(0);
        *counts.entry("cancelled".into()).or_default() += pending;
        let key = if interrupted == LeafStatus::TimedOut {
            "timed_out"
        } else {
            "cancelled"
        };
        *counts.entry(key.into()).or_default() += running;
    }
    for check in summary.checks.iter_mut().flatten() {
        check.resource_waiting = false;
        close_execution_observation(check.execution.as_mut());
        if matches!(check.status, LeafStatus::Pending | LeafStatus::Running) {
            check.status = if check.status == LeafStatus::Pending {
                LeafStatus::Cancelled
            } else {
                interrupted.clone()
            };
            check.finished_at.clone_from(&summary.finished_at);
        }
        for case in &mut check.cases {
            close_execution_observation(case.execution.as_mut());
            if matches!(case.status, LeafStatus::Pending | LeafStatus::Running) {
                case.status = if case.status == LeafStatus::Pending {
                    LeafStatus::Cancelled
                } else {
                    interrupted.clone()
                };
            }
        }
    }
}

fn apply_report(
    summary: &mut TestSummary,
    report: &ExecutionReport,
) -> Result<(), crate::test_state::TestStateError> {
    if report
        .supervised_input
        .as_ref()
        .map(|input| &input.binding_id)
        != summary.supervised_input_id.as_ref()
    {
        return Err(crate::test_state::TestStateError::Invalid(
            "supervised input receipt mismatch".into(),
        ));
    }
    let all_checks = &report.checks;
    summary.requested_tier = api_tier(report.requested_tier);
    summary.readiness_eligible = report.readiness_eligible;
    summary.proof = api_proof(report.proof);
    summary.selection = report.selection.clone();
    summary.check_summary = Some(report.counts.clone());
    summary.failed_diagnostics = Some(report.failed_diagnostics);
    summary.checks = Some(
        all_checks
            .iter()
            .take(64)
            .map(api_check)
            .collect::<Result<Vec<_>, _>>()?,
    );
    summary.checks_truncated = Some(all_checks.len() > 64);
    summary.phase_durations = report
        .phase_durations
        .iter()
        .map(convert)
        .collect::<Result<Vec<_>, _>>()?;
    summary.failure_index = Some(
        report
            .failure_index
            .iter()
            .take(16)
            .map(convert)
            .collect::<Result<Vec<_>, _>>()?,
    );
    summary.failure_index_truncated =
        Some(report.failure_index_truncated || report.failure_index.len() > 16);
    summary.source_changed = Some(report.source_changed);
    summary.execution_capacity = Some(ExecutionCapacity {
        learned_capacity: report.capacity.learned_capacity,
        effective_capacity: report.capacity.effective_capacity,
        capacity_wait_count: report.capacity.capacity_wait_count,
    });
    summary.capacity_wait_count = Some(report.capacity.capacity_wait_count);
    let (stdout, stderr) = aggregate_bytes(all_checks);
    summary.stdout_bytes_observed = stdout;
    summary.stderr_bytes_observed = stderr;
    Ok(())
}

fn api_check(check: &CheckReport) -> Result<CheckProjection, crate::test_state::TestStateError> {
    Ok(CheckProjection {
        admission: None,
        phase_durations: check
            .phase_durations
            .iter()
            .map(convert)
            .collect::<Result<Vec<_>, _>>()?,
        resource_waiting: check.resource_waiting,
        display_name: check.display_name.clone(),
        phase: convert(&check.phase)?,
        execution: check.execution.as_ref().map(convert).transpose()?,
        name: check.name.clone(),
        tier: api_tier(check.tier),
        role: convert(&check.role)?,
        status: convert(&check.status)?,
        failed_diagnostics: check.failed_diagnostics,
        started_at: check.started_at.clone(),
        finished_at: check.finished_at.clone(),
        duration_seconds: check.duration_seconds,
        exit: ApiDiagnosticExit {
            code: check.exit.code,
            signal: check.exit.signal.map(i32::from),
        },
        streams: check
            .streams
            .iter()
            .map(convert)
            .collect::<Result<Vec<ExecutionLogStreamSummary>, _>>()?,
        case_count: check.case_count,
        artifacts: check
            .artifacts
            .iter()
            .take(8)
            .map(convert)
            .collect::<Result<Vec<ApiArtifactReceipt>, _>>()?,
        artifacts_truncated: check.artifacts.len() > 8,
        retained_artifacts: check
            .retained_artifacts
            .iter()
            .take(8)
            .map(convert)
            .collect::<Result<Vec<_>, _>>()?,
        retained_artifacts_truncated: check.retained_artifacts.len() > 8,
        cases: check
            .cases
            .iter()
            .take(32)
            .map(convert)
            .collect::<Result<Vec<CaseProjection>, _>>()?,
        cases_truncated: check.cases_truncated || check.cases.len() > 32,
    })
}

fn aggregate_bytes(checks: &[CheckReport]) -> (u64, u64) {
    let mut stdout = 0_u64;
    let mut stderr = 0_u64;
    for stream in checks.iter().flat_map(|check| check.streams.iter()).chain(
        checks
            .iter()
            .flat_map(|check| check.cases.iter())
            .flat_map(|case| case.streams.iter()),
    ) {
        match stream.log_ref.stream {
            devcoordinator2_executor_protocol::LogStream::Stdout => {
                stdout = stdout.saturating_add(stream.bytes);
            }
            devcoordinator2_executor_protocol::LogStream::Stderr => {
                stderr = stderr.saturating_add(stream.bytes);
            }
        }
    }
    (stdout, stderr)
}

fn convert<T, U>(value: &T) -> Result<U, crate::test_state::TestStateError>
where
    T: serde::Serialize,
    U: serde::de::DeserializeOwned,
{
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|error| crate::test_state::TestStateError::Json(error.to_string()))
}

fn report_matches(handle: &RunHandle, report: &ExecutionReport) -> bool {
    let coverage = &handle.coverage;
    report.run_id == handle.run_id
        && report.supervised_input == coverage.supervised_input
        && report.test == coverage.test
        && report.proof == coverage.proof
        && report.selection == coverage.selection
        && report.origin_run_id == coverage.origin_run_id
        && report.requested_tier == coverage.requested_tier
        && report.source_digest == coverage.source_digest
        && report.config_digest == coverage.config_digest
        && report.readiness_eligible == coverage.readiness_eligible()
}

fn property<'a>(values: &'a [(String, String)], name: &str) -> Option<&'a str> {
    values
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn regular_executable(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o111 != 0
    })
}

fn executor_sibling_path(executable: &Path) -> Option<PathBuf> {
    let candidate = executable.parent()?.join("devcoordinator2-executor");
    regular_executable(&candidate).then_some(candidate)
}

fn resolve_executor_path(current_exe: Option<&Path>, canonical: PathBuf) -> PathBuf {
    current_exe
        .and_then(executor_sibling_path)
        .unwrap_or(canonical)
}

pub(crate) fn default_executor_path() -> PathBuf {
    #[cfg(feature = "root-acceptance")]
    if let Some(path) = std::env::var_os("DEVCOORDINATOR2_ROOT_EXECUTOR") {
        return PathBuf::from(path);
    }
    // Unit tests may use an isolated Cargo target directory. Resolve candidates
    // from that test executable, never from another checkout or installed daemon.
    #[cfg(test)]
    if let Ok(executable) = std::env::current_exe()
        && let Some(candidate) = executor_sibling_path(&executable)
    {
        return candidate;
    }
    #[cfg(test)]
    if let Ok(executable) = std::env::current_exe()
        && let Some(profile) = executable.parent().and_then(Path::parent)
    {
        let release = profile
            .parent()
            .map(|target| target.join("release/devcoordinator2-executor"));
        for candidate in release
            .into_iter()
            .chain(std::iter::once(profile.join("devcoordinator2-executor")))
        {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let canonical = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/release/devcoordinator2-executor");
    #[cfg(not(test))]
    {
        resolve_executor_path(std::env::current_exe().ok().as_deref(), canonical)
    }
    #[cfg(test)]
    canonical
}

fn client_name(caller: &Caller) -> String {
    match caller.client_kind {
        devcoordinator2_api::ClientKind::Codex => "codex",
        devcoordinator2_api::ClientKind::Claude => "claude",
        devcoordinator2_api::ClientKind::Cursor => "cursor",
        devcoordinator2_api::ClientKind::Antigravity => "antigravity",
        devcoordinator2_api::ClientKind::Human => "human",
        devcoordinator2_api::ClientKind::Edge => "edge",
        devcoordinator2_api::ClientKind::Other => "other",
    }
    .into()
}

fn api_proof(proof: ProofKind) -> ApiProofKind {
    match proof {
        ProofKind::Complete => ApiProofKind::Complete,
        ProofKind::Selected => ApiProofKind::Selected,
        ProofKind::Retry => ApiProofKind::Retry,
    }
}

fn tier_name(tier: ValidationTier) -> &'static str {
    match tier {
        ValidationTier::Development => "development",
        ValidationTier::PreMerge => "pre-merge",
        ValidationTier::Release => "release",
    }
}

fn lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(HEX[usize::from(byte >> 4)] as char);
        value.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    value
}

const RECOVERY_REASON: &str = "governed test recovery is in progress";

fn admission_error(error: AdmissionError) -> ProtocolError {
    let code = if matches!(&error, AdmissionError::TestsDraining { .. }) {
        ErrorCode::TestsDraining
    } else {
        ErrorCode::TestStartFailed
    };
    let mut result = ProtocolError::new(code, error.to_string());
    if let AdmissionError::TestsDraining { reason } = error {
        let mut guidance = recovery::Guidance::transient(reason.clone(), "draining");
        guidance.reason =
            format!("{reason}. New tests can start when the Coordinator reopens admission.");
        guidance.retryable = true;
        guidance.options = vec![recovery::RecoveryOption {
            id: "wait-for-admission".into(),
            action: recovery::Action::Wait,
            operation: Some("test.admission.wait".into()),
            effect: "Wait for test admission to reopen, then retry the original request.".into(),
            target: None,
            cost: Some("bounded by the supplied deadline".into()),
            risk: Some("none".into()),
            prerequisites: vec!["provide an RFC 3339 deadline_at".into()],
            independent_work_safe: true,
            user_action_required: false,
        }];
        result = result.with_recovery(guidance);
    }
    result
}

fn postgres_for_check<'a>(
    spec: &'a TestSpec,
    check: &str,
) -> Option<&'a crate::repository_config::PostgresSpec> {
    spec.postgres.as_ref().or_else(|| {
        spec.check_postgres
            .get(check)
            .and_then(|scope| spec.postgres_instances.get(scope))
    })
}

fn config_error(error: crate::repository_config::RepositoryConfigError) -> ProtocolError {
    ProtocolError::new(ErrorCode::RepositoryConfigInvalid, error.to_string())
}

fn command_start_error(error: crate::test_command::TestCommandError) -> ProtocolError {
    ProtocolError::new(ErrorCode::TestStartFailed, error.to_string())
}

fn state_start_error(error: crate::test_state::TestStateError) -> ProtocolError {
    if matches!(error, crate::test_state::TestStateError::StorageExhausted) {
        let mut guidance = recovery::Guidance::transient(error.to_string(), "storage_exhausted");
        guidance.class = recovery::Class::External;
        guidance.waitable = false;
        guidance.options.push(recovery::RecoveryOption {
            id: "inspect-storage".into(),
            action: recovery::Action::Inspect,
            operation: Some("storage.capacity".into()),
            effect: "Inspect filesystem pressure and restore writable space before submitting another test.".into(),
            target: None,
            cost: None,
            risk: Some("none".into()),
            prerequisites: vec![],
            independent_work_safe: true,
            user_action_required: false,
        });
        return ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string())
            .with_recovery(guidance);
    }
    ProtocolError::new(ErrorCode::TestStartFailed, error.to_string())
}

fn validate_log_maintenance_runs<'a>(
    run_ids: impl ExactSizeIterator<Item = &'a str>,
) -> Result<(), ProtocolError> {
    let count = run_ids.len();
    let selected = run_ids.collect::<HashSet<_>>();
    if count == 0
        || count > 32
        || selected.len() != count
        || selected
            .iter()
            .any(|id| crate::test_state::validate_run_id(id).is_err())
    {
        return Err(ProtocolError::new(
            ErrorCode::ParamsInvalid,
            "Select between 1 and 32 distinct governed run IDs.",
        ));
    }
    Ok(())
}

fn state_error(error: crate::test_state::TestStateError) -> ProtocolError {
    ProtocolError::new(ErrorCode::TestLogUnavailable, error.to_string())
}

fn systemd_error(error: crate::systemd::SystemdError) -> ProtocolError {
    ProtocolError::new(ErrorCode::UnitStopFailed, error.to_string())
}

fn database_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        other => ProtocolError::new(ErrorCode::InternalError, "test registry query failed")
            .with_detail(other.to_string()),
    }
}

fn test_not_found() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::TestNotFound,
        "no current test run for this worktree",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executor_path_prefers_regular_executable_sibling() {
        let temporary = tempfile::tempdir().unwrap();
        let release = temporary.path().join("release");
        std::fs::create_dir(&release).unwrap();
        let daemon = release.join("devcoordinator2");
        let executor = release.join("devcoordinator2-executor");
        std::fs::write(&daemon, b"daemon").unwrap();
        std::fs::write(&executor, b"executor").unwrap();
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&executor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let canonical = temporary.path().join("canonical/devcoordinator2-executor");

        assert_eq!(
            resolve_executor_path(Some(&daemon), canonical),
            executor,
            "a verified release executable should use its adjacent executor"
        );
    }

    #[test]
    fn executor_path_falls_back_when_sibling_is_not_a_regular_executable() {
        let temporary = tempfile::tempdir().unwrap();
        let release = temporary.path().join("release");
        std::fs::create_dir(&release).unwrap();
        let daemon = release.join("devcoordinator2");
        let executor = release.join("devcoordinator2-executor");
        std::fs::write(&daemon, b"daemon").unwrap();
        std::fs::write(&executor, b"executor").unwrap();
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&executor, std::fs::Permissions::from_mode(0o644)).unwrap();
        let canonical = temporary.path().join("canonical/devcoordinator2-executor");

        assert_eq!(
            resolve_executor_path(Some(&daemon), canonical.clone()),
            canonical
        );
        assert_eq!(resolve_executor_path(None, canonical.clone()), canonical);
    }

    fn check(name: &str, tier: ValidationTier, dependencies: &[&str]) -> CheckPlan {
        CheckPlan {
            display_name: None,
            source_name: None,
            expected_failure: None,
            expected_exit_code: None,
            name: name.into(),
            tier,
            role: devcoordinator2_executor_protocol::CheckRole::Work,
            phase: devcoordinator2_executor_protocol::CheckPhase::Check,
            resources: Vec::new(),
            consumes: Vec::new(),
            cacheable: false,
            cache_inputs: Vec::new(),
            fingerprint: String::new(),
            expect_failure: false,
            qualification_of: None,
            after: dependencies.iter().map(|value| (*value).into()).collect(),
            requires: Vec::new(),
            invalidates: Vec::new(),
            cwd: ".".into(),
            env: BTreeMap::new(),
            timeout_seconds: None,
            completion: devcoordinator2_executor_protocol::CompletionMode::Process,
            on_failure: devcoordinator2_executor_protocol::FailureMode::Continue,
            produces: Vec::new(),
            retained_artifacts: Vec::new(),
            diagnostic_sources: Vec::new(),
            command: Some(vec!["true".into()]),
            discover: None,
            case_command: None,
            cases: None,
        }
    }

    #[test]
    fn selection_closes_dependencies_and_enforces_tiers_and_duplicates() {
        let checks = vec![
            check("format", ValidationTier::Development, &[]),
            check("unit", ValidationTier::PreMerge, &["format"]),
            check("release", ValidationTier::Release, &["unit"]),
        ];
        let selected =
            selected_closure(&checks, &["release".into()], ValidationTier::Release).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|check| check.name.as_str())
                .collect::<Vec<_>>(),
            ["format", "unit", "release"]
        );
        assert_eq!(
            selected_closure(&checks, &[], ValidationTier::Development)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            selected_closure(&checks, &["release".into()], ValidationTier::PreMerge)
                .unwrap_err()
                .code,
            ErrorCode::ParamsInvalid
        );
        assert!(
            selected_closure(
                &checks,
                &["unit".into(), "unit".into()],
                ValidationTier::Release
            )
            .is_err()
        );
    }
}
