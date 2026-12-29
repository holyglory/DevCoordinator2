//! Exercise actual launch admission, supervision, persistence and capture with
//! a deterministic manager snapshot that straddles the verification window.
use super::*;
use std::os::unix::net::UnixStream;
use std::sync::{OnceLock, mpsc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SlowLaunch {
    Active,
    ManagerSetup,
    ManagerSetupThenExit,
    ManagerSetupWrongUser,
    ManagerRecovers,
    ManagerUnavailable,
    InvalidUnit,
    Collected,
    CollectedDuringConfirmation,
    ExecutorFailed,
    LauncherFailed,
    Pending,
    InvalidPid,
    MissingUids,
    WrongUidsThenExit,
    WrongUidsThenCorrect,
    CaptureFailed,
}

#[derive(Default)]
pub(super) struct Probe {
    setup: OnceLock<(SlowLaunch, Arc<FixtureMonotonic>)>,
    exec_service: OnceLock<(bool, u32)>,
    reads: AtomicU64,
    capture_finished: Mutex<Option<mpsc::Receiver<()>>>,
    held_stderr: Mutex<Option<UnixStream>>,
    stop_observed: Mutex<Option<mpsc::Sender<()>>>,
}

impl Probe {
    pub(super) fn configure(
        &self,
        process: &mut FixtureProcess,
        specification: &TransientUnitSpec,
    ) {
        let Some((scenario, _)) = self.setup.get() else {
            return;
        };
        if matches!(
            scenario,
            SlowLaunch::ManagerSetup
                | SlowLaunch::ManagerSetupThenExit
                | SlowLaunch::ManagerSetupWrongUser
        ) {
            // Use the real transient service arguments. A simple service
            // reports a forked process as active before setting its UID,
            // while exec remains activating until the executable is started.
            let argv =
                devcoordinator2_control::systemd::build_systemd_run_argv(specification).unwrap();
            assert!(
                argv.iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--property=LimitNOFILE=8192:524288")
            );
            let waits_for_exec = argv
                .iter()
                .take_while(|arg| *arg != "--")
                .any(|arg| arg == "--service-type=exec" || arg == "--property=Type=exec");
            self.exec_service
                .set((waits_for_exec, specification.uid))
                .unwrap();
            process.state.0.lock().unwrap().uid = 0;
        }
        process.exit_after_poll = matches!(
            scenario,
            SlowLaunch::Collected
                | SlowLaunch::ManagerSetupThenExit
                | SlowLaunch::ExecutorFailed
                | SlowLaunch::LauncherFailed
                | SlowLaunch::WrongUidsThenExit
        );
        if *scenario == SlowLaunch::CaptureFailed {
            let (lifetime, finished) = mpsc::channel();
            *self.capture_finished.lock().unwrap() = Some(finished);
            process.stdout = Some(Box::new(ErrorReader {
                _lifetime: Some(lifetime),
            }));
            process.stderr = Some(Box::new(self.held_stderr.lock().unwrap().take().unwrap()));
        }
    }

    pub(super) fn stopped(&self) {
        if let Some(observed) = self.stop_observed.lock().unwrap().take() {
            let _ = observed.send(());
        }
    }

    pub(super) fn unreadable_owner(&self) -> bool {
        matches!(self.setup.get(), Some((SlowLaunch::MissingUids, _)))
    }
}

type UnitProperties = Vec<(String, String)>;

impl FixtureSystemd {
    pub(super) fn delayed_observation(
        &self,
        unit: &str,
        properties: &[&str],
        running: bool,
    ) -> Result<Option<UnitProperties>, SystemdError> {
        use SlowLaunch::*;
        let Some((scenario, clock)) = self.probe.setup.get() else {
            return Ok(None);
        };
        let first = properties
            .contains(&"MainPID")
            .then(|| self.probe.reads.fetch_add(1, Ordering::SeqCst) == 0);
        if !running && matches!(scenario, Collected | LauncherFailed) {
            return Ok(Some(Vec::new()));
        }
        let Some(first) = first else {
            return Ok(None);
        };
        if first {
            // Advance virtual time inside the first manager call, without
            // depending on a concurrent host reload or wall-clock sleeps.
            clock.advance.fetch_add(12, Ordering::SeqCst);
        }
        match scenario {
            ManagerSetup | ManagerSetupThenExit | ManagerSetupWrongUser => {
                let &(waits_for_exec, uid) = self.probe.exec_service.get().unwrap();
                if first {
                    let state = if waits_for_exec {
                        "activating"
                    } else {
                        "active"
                    };
                    return Ok(Some(vec![
                        ("ActiveState".into(), state.into()),
                        ("MainPID".into(), "500".into()),
                    ]));
                }
                if *scenario != ManagerSetupWrongUser {
                    let process = self.runs.lock().unwrap().get(unit).unwrap().clone();
                    process.0.lock().unwrap().uid = uid;
                }
            }
            InvalidUnit => return Err(SystemdError::Invalid("fixture invalid unit".into())),
            ManagerUnavailable | ManagerRecovers if first || *scenario == ManagerUnavailable => {
                return Err(SystemdError::Invocation {
                    program: "systemctl".into(),
                    message: "private manager diagnostic".into(),
                });
            }
            InvalidPid => {
                return Ok(Some(vec![
                    ("ActiveState".into(), "active".into()),
                    ("MainPID".into(), "invalid".into()),
                ]));
            }
            WrongUidsThenCorrect => self.mismatch_uid.store(first, Ordering::SeqCst),
            WrongUidsThenExit | MissingUids => {}
            CaptureFailed => {
                // Don't return an active snapshot until the drain has
                // published its failure, even under a busy test runner.
                if let Some(finished) = self.probe.capture_finished.lock().unwrap().take() {
                    assert!(matches!(
                        finished.recv_timeout(Duration::from_secs(3)),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    ));
                }
            }
            CollectedDuringConfirmation if !first => {
                self.finish(unit);
                return Ok(Some(Vec::new()));
            }
            Pending => return Ok(Some(Vec::new())),
            _ if first => return Ok(Some(Vec::new())),
            _ => {}
        }
        Ok(None)
    }
}

fn delayed_start(scenario: SlowLaunch) -> LifecycleWorld {
    let world = LifecycleWorld::new();
    assert!(
        world
            .systemd
            .probe
            .setup
            .set((scenario, world.monotonic.clone()))
            .is_ok()
    );
    if matches!(
        scenario,
        SlowLaunch::ExecutorFailed | SlowLaunch::LauncherFailed
    ) {
        world.systemd.next_exit.store(1, Ordering::SeqCst);
    }
    if scenario == SlowLaunch::WrongUidsThenExit {
        world.systemd.mismatch_uid.store(true, Ordering::SeqCst);
    }
    world
}

#[test]
fn slow_launch_confirms_a_running_unit_without_replacing_it() {
    for scenario in [
        SlowLaunch::ManagerSetup,
        SlowLaunch::Active,
        SlowLaunch::ManagerRecovers,
    ] {
        let world = delayed_start(scenario);
        let started = world.start();
        assert_eq!(world.systemd.probe.reads.load(Ordering::SeqCst), 2);
        assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
        assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            world.wait_status(TestStatus::Running).run_id,
            started.run_id
        );
        world.systemd.finish(&started.unit);
        assert_eq!(world.wait_status(TestStatus::Passed).run_id, started.run_id);
    }
}

#[test]
fn slow_launch_recognizes_the_same_exited_child_and_keeps_its_real_outcome() {
    for (scenario, status) in [
        (SlowLaunch::ManagerSetupThenExit, TestStatus::Passed),
        (SlowLaunch::Collected, TestStatus::Passed),
        (SlowLaunch::CollectedDuringConfirmation, TestStatus::Passed),
        (SlowLaunch::ExecutorFailed, TestStatus::Failed),
    ] {
        let world = delayed_start(scenario);
        let started = world.start();
        let finished = world.wait_status(status);
        assert_eq!(finished.run_id, started.run_id);
        let evidence = TestRunStore
            .find_evidence(&world.worktree, &started.run_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            evidence.status,
            if scenario == SlowLaunch::ExecutorFailed {
                RunStatus::Failed
            } else {
                RunStatus::Passed
            }
        );
        assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
        assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
        assert!((1..=2).contains(&world.systemd.probe.reads.load(Ordering::SeqCst)));
    }
}

#[test]
fn slow_launch_rejects_an_unverified_process_even_with_a_passing_report() {
    // The fixture writes an executor report before the first manager read.
    // It cannot by itself prove a launch or repair a mismatched process.
    for (scenario, reason) in [
        (SlowLaunch::ManagerSetupWrongUser, "unit_identity_mismatch"),
        (SlowLaunch::WrongUidsThenCorrect, "unit_identity_mismatch"),
        (SlowLaunch::WrongUidsThenExit, "unit_identity_mismatch"),
        (SlowLaunch::MissingUids, "unit_identity_unavailable"),
        (SlowLaunch::InvalidPid, "unit_identity_unavailable"),
        (SlowLaunch::Pending, "launch_unconfirmed"),
        (SlowLaunch::LauncherFailed, "launcher_failed"),
        (SlowLaunch::ManagerUnavailable, "unit_observation_failed"),
        (SlowLaunch::InvalidUnit, "unit_observation_failed"),
    ] {
        let world = delayed_start(scenario);
        let failed = world.try_start().unwrap_err();
        assert_eq!(
            failed.code,
            devcoordinator2_api::ErrorCode::TestStartFailed,
            "{scenario:?}"
        );
        let status = world.wait_status(TestStatus::Failed);
        if scenario == SlowLaunch::WrongUidsThenExit {
            assert_eq!(
                status.exit_code,
                Some(0),
                "preserve the actual launcher exit"
            );
        }
        let evidence = TestRunStore
            .find_evidence(&world.worktree, &status.run_id)
            .unwrap()
            .unwrap();
        assert_eq!(evidence.status, RunStatus::Failed);
        assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
        assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 1);
        let reads = world.systemd.probe.reads.load(Ordering::SeqCst);
        assert_eq!(
            reads,
            if scenario == SlowLaunch::InvalidUnit {
                1
            } else {
                2
            },
            "{scenario:?}"
        );
        assert!(!format!("{failed:?}").contains("private manager diagnostic"));
        assert!(
            !world
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.kind == "test.started")
        );
        let guidance = failed.recovery.as_ref().unwrap();
        assert_eq!(guidance.state.as_deref(), Some(reason));
        assert_eq!(guidance.run_id.as_deref(), Some(status.run_id.as_str()));
        assert!(!guidance.retryable && !guidance.waitable);
        assert!(
            guidance
                .options
                .iter()
                .any(|option| option.operation.as_deref() == Some("test.status"))
        );
    }
}

#[test]
fn slow_launch_capture_failure_waits_for_the_other_stream_before_finalizing() {
    let world = delayed_start(SlowLaunch::CaptureFailed);
    let (reader, writer) = UnixStream::pair().unwrap();
    *world.systemd.probe.held_stderr.lock().unwrap() = Some(reader);
    let (signal, stopped) = mpsc::channel();
    *world.systemd.probe.stop_observed.lock().unwrap() = Some(signal);
    let (returned, result) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| returned.send(world.try_start()).unwrap());
        stopped.recv_timeout(Duration::from_secs(3)).unwrap();
        let early = result.recv_timeout(Duration::from_millis(250));
        drop(writer);
        assert!(
            matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
            "the launcher finalized before the remaining stream closed"
        );
        let failed = result
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap_err();
        assert_eq!(failed.code, ErrorCode::TestStartFailed);
        assert_eq!(
            failed.recovery.unwrap().state.as_deref(),
            Some("capture_failed")
        );
    });
    world.wait_status(TestStatus::Failed);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
}
