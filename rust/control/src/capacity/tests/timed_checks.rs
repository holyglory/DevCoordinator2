//! Exercise the real executor socket. The systemd adapter here can lose a
//! readback or pause a write at an exact point in a concurrent grant.

use super::*;
use crate::systemd::{
    PersistentUnitSpec, ProcessState, SystemdControl, SystemdError, TransientUnitSpec, UnitProcess,
};
use std::sync::mpsc;
use tokio::sync::oneshot;

const TIMED: &str = "20-23,44-47";
const ORDINARY: &str = "0-19,24-43";

#[derive(Default)]
pub(super) struct Units {
    masks: Mutex<BTreeMap<String, String>>,
    wrong_pid: AtomicBool,
    fail_write: AtomicBool,
    fail_restore: AtomicBool,
    pause: Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<()>)>>,
    changed: Notify,
}

fn name(run: &str) -> String {
    format!("fixture-{run}.service")
}

impl Units {
    fn pause_write(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (started, writing) = oneshot::channel();
        let (resume, paused) = mpsc::channel();
        *self.pause.lock().unwrap() = Some((started, paused));
        (writing, resume)
    }

    fn start(&self, run: &str) {
        self.masks.lock().unwrap().insert(name(run), String::new());
    }

    fn assert_mask(&self, run: &str, expected: &str) {
        assert_eq!(self.masks.lock().unwrap()[&name(run)], expected);
    }

    pub(super) fn assert_timed(&self, run: &str) {
        self.assert_mask(run, TIMED);
        self.assert_mask("other", ORDINARY);
    }

    pub(super) fn restored(&self) -> bool {
        self.masks.lock().unwrap().values().all(String::is_empty)
    }

    pub(super) async fn wait_restored(&self) {
        timeout(Duration::from_secs(3), async {
            loop {
                let notified = self.changed.notified();
                if self.restored() {
                    return;
                }
                notified.await;
            }
        })
        .await
        .expect("CPU restoration after cancellation");
    }
}

impl SystemdControl for Units {
    fn process_state(&self, _: &str) -> Result<ProcessState, SystemdError> {
        Ok(ProcessState {
            main_pid: std::process::id() + u32::from(self.wrong_pid.load(Ordering::SeqCst)),
            state: "running".into(),
            active_state: "active".into(),
            sub_state: "running".into(),
            result: String::new(),
            restarts: 0,
            cgroup: String::new(),
        })
    }

    fn test_cpu_partition(&self, _: &str) -> Result<(String, String), SystemdError> {
        Ok((TIMED.to_owned(), ORDINARY.to_owned()))
    }

    fn set_test_cpus(
        &self,
        unit: &str,
        requested: &str,
        expected: &str,
    ) -> Result<bool, SystemdError> {
        if requested == TIMED
            && let Some((started, resume)) = self.pause.lock().unwrap().take()
        {
            started.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        let mut masks = self.masks.lock().unwrap();
        let Some(current) = masks.get_mut(unit) else {
            return Ok(false);
        };
        if current != requested && current != expected {
            return Err(SystemdError::Invalid("unrelated override".into()));
        }
        if requested.is_empty() && self.fail_restore.swap(false, Ordering::SeqCst) {
            return Err(SystemdError::Operation("transient reset failure".into()));
        }
        *current = requested.to_owned();
        self.changed.notify_waiters();
        if requested == TIMED && self.fail_write.swap(false, Ordering::SeqCst) {
            return Err(SystemdError::Operation("lost readback".into()));
        }
        Ok(true)
    }

    fn spawn_transient(&self, _: &TransientUnitSpec) -> Result<Box<dyn UnitProcess>, SystemdError> {
        unreachable!()
    }
    fn start_persistent(&self, _: &PersistentUnitSpec) -> Result<(), SystemdError> {
        unreachable!()
    }
    fn show_unit(&self, _: &str, _: &[&str]) -> Result<Vec<(String, String)>, SystemdError> {
        unreachable!()
    }
    fn list_matching_units(&self, _: &str) -> Result<Vec<String>, SystemdError> {
        unreachable!()
    }
    fn stop_unit(&self, _: &str) -> Result<(), SystemdError> {
        unreachable!()
    }
    fn reset_failed(&self, _: &str) -> Result<(), SystemdError> {
        unreachable!()
    }
    fn control_group_path(&self, _: &str) -> Result<Option<PathBuf>, SystemdError> {
        unreachable!()
    }
    fn prove_cgroup_empty(&self, _: Option<&Path>, _: Duration) -> bool {
        unreachable!()
    }
    fn process_uids(&self, _: u32) -> Option<[u32; 4]> {
        unreachable!()
    }
}

pub(super) fn setup(broker: &CapacityBroker, owner: &str) -> Arc<Units> {
    let units = Arc::new(Units::default());
    units.start(owner);
    units.start("other");
    let checks = [
        "check".into(),
        "second".into(),
        "held-during-shutdown".into(),
    ];
    broker
        .register_timing(owner, &name(owner), &checks, units.clone())
        .unwrap();
    broker
        .register_run("other", rustix::process::getuid().as_raw())
        .unwrap();
    broker
        .register_timing("other", &name("other"), &[], units.clone())
        .unwrap();
    units
}

fn request(run: &str, leaf: &str) -> PermitRequest {
    PermitRequest {
        run_id: run.into(),
        leaf_id: leaf.into(),
    }
}

async fn wait_active(broker: &CapacityBroker, count: u32) {
    timeout(Duration::from_secs(3), async {
        loop {
            let notified = broker.inner.notify.notified();
            if broker.snapshot().unwrap().active == count {
                return;
            }
            notified.await;
        }
    })
    .await
    .expect("capacity transition");
}

pub(super) async fn exercise(
    broker: &CapacityBroker,
    provider: &UnixPermitProvider,
    units: &Arc<Units>,
) {
    let before = broker.snapshot().unwrap();
    let uid = rustix::process::getuid().as_raw();
    assert!(broker.validate_timing(Some("run-ok")).is_ok());
    assert_eq!(
        broker.validate_timing(None).unwrap_err().code,
        ErrorCode::Busy
    );
    broker.register_run("early", uid).unwrap();
    assert!(
        broker
            .register_timing("early", &name("early"), &["check".into()], units.clone())
            .is_err()
    );
    broker
        .register_timing("early", &name("early"), &[], units.clone())
        .unwrap();
    let other = provider.acquire(request("other", "check")).await.unwrap();
    let sibling = provider
        .acquire(request("run-ok", "check-extra"))
        .await
        .unwrap();
    assert!(units.restored());

    units.wrong_pid.store(true, Ordering::SeqCst);
    assert!(provider.acquire(request("run-ok", "check")).await.is_err());
    assert!(units.restored());
    units.wrong_pid.store(false, Ordering::SeqCst);
    units.fail_write.store(true, Ordering::SeqCst);
    assert!(provider.acquire(request("run-ok", "check")).await.is_err());
    assert!(!units.fail_write.load(Ordering::SeqCst));
    assert!(units.restored());
    wait_active(broker, 2).await;

    // A disconnect while the last write is pending revokes scheduler
    // ownership immediately. Rollback includes the in-flight write.
    let (writing, resume) = units.pause_write();
    let client = UnixPermitProvider::new(broker.socket_path()).unwrap();
    let pending = tokio::spawn(async move { client.acquire(request("run-ok", "check")).await });
    timeout(Duration::from_secs(3), writing)
        .await
        .unwrap()
        .unwrap();
    pending.abort();
    assert!(pending.await.is_err_and(|e| e.is_cancelled()));
    wait_active(broker, 2).await;
    units.assert_mask("other", ORDINARY);
    resume.send(()).unwrap();
    units.wait_restored().await;

    // "early" registered before the partition snapshot but had not spawned.
    // "late" registers and requests its first permit during the systemd write.
    let (writing, resume) = units.pause_write();
    let client = UnixPermitProvider::new(broker.socket_path()).unwrap();
    let timed =
        tokio::spawn(async move { client.acquire(request("run-ok", "check")).await.unwrap() });
    timeout(Duration::from_secs(3), writing)
        .await
        .unwrap()
        .unwrap();
    broker.register_run("late", uid).unwrap();
    broker
        .register_timing("late", &name("late"), &[], units.clone())
        .unwrap();
    units.start("late");
    let client = UnixPermitProvider::new(broker.socket_path()).unwrap();
    let late = tokio::spawn(async move { client.acquire(request("late", "check")).await.unwrap() });
    wait_active(broker, 4).await;
    assert!(!late.is_finished());
    resume.send(()).unwrap();
    let timed = timed.await.unwrap();
    let late = late.await.unwrap();
    units.assert_timed("run-ok");
    units.assert_mask("late", ORDINARY);
    units.start("early");
    let early = provider.acquire(request("early", "check")).await.unwrap();
    units.assert_mask("early", ORDINARY);

    let second = provider.acquire(request("run-ok", "second")).await.unwrap();
    drop(timed);
    wait_active(broker, 5).await;
    units.assert_timed("run-ok");
    units.fail_restore.store(true, Ordering::SeqCst);
    drop(second);
    wait_active(broker, 4).await;
    assert!(!units.fail_restore.load(Ordering::SeqCst));
    assert!(units.restored());
    drop((other, sibling, early, late));
    wait_active(broker, 0).await;

    let cancelled = provider.acquire(request("run-ok", "check")).await.unwrap();
    units.assert_timed("run-ok");
    units
        .masks
        .lock()
        .unwrap()
        .insert(name("other"), "2-4".to_owned());
    broker.unregister_run("run-ok").unwrap();
    units.assert_mask("other", "2-4");
    units.start("other");
    assert!(units.restored());
    drop(cancelled);
    broker.register_run("run-ok", uid).unwrap();
    broker
        .register_timing(
            "run-ok",
            &name("run-ok"),
            &["held-during-shutdown".into()],
            units.clone(),
        )
        .unwrap();
    let after = broker.snapshot().unwrap();
    assert_eq!(
        (after.cap, after.learned_capacity),
        (before.cap, before.learned_capacity)
    );
}
