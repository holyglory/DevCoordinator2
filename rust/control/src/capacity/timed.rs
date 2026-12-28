//! Temporary CPU placement follows the lifetime of named local check permits.
//! Only lifecycle registration supplies units. Peers cannot choose a unit or CPU set.

use super::*;
use crate::systemd::{SystemdControl, SystemdError};
use tokio::net::unix::UCred;
use tokio::task::{JoinHandle, spawn_blocking};

const UNAVAILABLE: &str = "The requested test CPU placement is unavailable.";
const STALE: &str = "The test run or executor is no longer active.";

pub(super) struct TestUnit {
    unit: String,
    checks: BTreeSet<String>,
    systemd: Arc<dyn SystemdControl>,
}

impl std::fmt::Debug for TestUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestUnit")
            .field("unit", &self.unit)
            .finish_non_exhaustive()
    }
}

struct Reservation {
    owner: String,
    ordinary: String,
    permits: BTreeSet<String>,
}

struct Change {
    target: Arc<TestUnit>,
    cpus: String,
    confirmed: bool,
}

// Serialize systemd changes separately. Never hold the scheduling lock during I/O.
#[derive(Default)]
pub(super) struct Timing {
    active: Option<Reservation>,
    changes: BTreeMap<String, Change>,
}

impl State {
    fn timing_available(&self, replacing: Option<&str>) -> Result<(), ProtocolError> {
        if self
            .test_units
            .iter()
            .any(|(id, unit)| Some(id.as_str()) != replacing && !unit.checks.is_empty())
        {
            return Err(ProtocolError::new(
                ErrorCode::Busy,
                "Another test run has requested timed checks. Retry after that run finishes.",
            ));
        }
        Ok(())
    }
}

impl CapacityBroker {
    pub(crate) fn validate_timing(
        &self,
        replacing_run_id: Option<&str>,
    ) -> Result<(), ProtocolError> {
        self.state()?.timing_available(replacing_run_id)
    }

    pub(crate) fn register_timing(
        &self,
        run_id: &str,
        unit: &str,
        checks: &[String],
        systemd: Arc<dyn SystemdControl>,
    ) -> Result<(), ProtocolError> {
        let mut state = self.state()?;
        if state.stopping
            || !state.registered_runs.contains_key(run_id)
            || state.native_runs.contains_key(run_id)
            || state.test_units.contains_key(run_id)
            || !unit.ends_with(&format!("-{}.service", run_id.trim_start_matches('t')))
            || state.test_units.values().any(|target| target.unit == unit)
        {
            return Err(ProtocolError::new(ErrorCode::PermissionDenied, STALE));
        }
        if !checks.is_empty() {
            state.timing_available(None)?;
        }
        state.test_units.insert(
            run_id.to_owned(),
            Arc::new(TestUnit {
                unit: unit.to_owned(),
                checks: checks.iter().cloned().collect(),
                systemd: systemd.test_cpu_control().unwrap_or(systemd),
            }),
        );
        Ok(())
    }

    fn timing(&self) -> MutexGuard<'_, Timing> {
        self.inner
            .timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Called by the synchronous lifecycle worker after capacity has been revoked.
    pub(super) fn unregister_timing(&self, run_id: &str) {
        let mut timing = self.timing();
        if timing.active.as_ref().is_some_and(|r| r.owner == run_id) {
            timing.finish();
        } else if timing.active.is_none() {
            timing.restore(None);
        } else {
            timing.restore(Some(run_id));
        }
    }

    pub(super) async fn shutdown_timing(&self) -> std::io::Result<()> {
        let broker = self.clone();
        spawn_blocking(move || broker.timing().finish())
            .await
            .map_err(std::io::Error::other)
    }

    pub(super) async fn bind_timing(
        &self,
        request: &AcquireRequest,
        peer: &UCred,
        permit: &str,
    ) -> Result<Option<TimedPermit>, &'static str> {
        let target = self
            .state()
            .map_err(|_| STALE)?
            .test_units
            .get(&request.run_id)
            .cloned();
        let Some(target) = target else {
            return Ok(None);
        };
        let timed = target.checks.contains(&request.leaf_id);
        // No systemd work on the normal grant path. If an activation is in
        // progress, the worker rechecks after that transition has settled.
        if !timed
            && let Ok(timing) = self.inner.timing.try_lock()
            && !timing.needs_change(&request.run_id)
        {
            return Ok(None);
        }
        let pid = peer
            .pid()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| *p != 0);
        let broker = self.clone();
        let id = permit.to_owned();
        let run = request.run_id.clone();
        spawn_blocking(move || {
            let mut timing = broker.timing();
            let units = {
                let state = broker.state().map_err(|_| STALE)?;
                let grant = state.active.get(&id).ok_or(STALE)?;
                if grant.run_id != run
                    || (timed && grant.remote.is_some())
                    || !state
                        .test_units
                        .get(&run)
                        .is_some_and(|current| Arc::ptr_eq(current, &target))
                {
                    return Err(STALE);
                }
                // Only one selected run can be registered. A different owner
                // has already been revoked and its cleanup is racing this grant.
                (timed && timing.active.as_ref().is_none_or(|r| r.owner != run))
                    .then(|| state.test_units.clone())
            };
            if !timed {
                timing.admit_ordinary(&run, &target)?;
                return Ok(None);
            }
            if target
                .systemd
                .process_state(&target.unit)
                .map_err(|_| STALE)?
                .main_pid
                != pid.ok_or(STALE)?
            {
                return Err(STALE);
            }
            if let Some(units) = units {
                timing.start(&run, &target, units, || {
                    broker.is_active(&id).unwrap_or(false)
                })?;
            }
            let active = timing
                .active
                .as_mut()
                .filter(|r| r.owner == run)
                .ok_or(UNAVAILABLE)?;
            active.permits.insert(id.clone());
            Ok(Some(TimedPermit(Some((broker.clone(), id)))))
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }
}

impl Timing {
    fn needs_change(&self, run: &str) -> bool {
        if self.active.is_some() {
            !self.changes.get(run).is_some_and(|change| change.confirmed)
        } else {
            self.changes.contains_key(run)
        }
    }

    fn start(
        &mut self,
        owner: &str,
        target: &Arc<TestUnit>,
        units: BTreeMap<String, Arc<TestUnit>>,
        still_active: impl Fn() -> bool,
    ) -> Result<(), &'static str> {
        self.finish();
        if !self.changes.is_empty() {
            return Err(UNAVAILABLE);
        }
        let (timed, ordinary) = target
            .systemd
            .test_cpu_partition(&target.unit)
            .map_err(|_| UNAVAILABLE)?;
        // An ordinary unit may be between registration and spawn or already
        // retired. A grant for that unit must still pass admit_ordinary.
        for (run, unit) in units {
            if !still_active() || (run != owner && self.apply(&run, &unit, &ordinary).is_err()) {
                self.restore(None);
                return Err(UNAVAILABLE);
            }
        }
        if !still_active() || self.apply(owner, target, &timed) != Ok(true) || !still_active() {
            self.restore(None);
            return Err(UNAVAILABLE);
        }
        tracing::info!(run_id = owner, %timed, %ordinary, "reserved CPUs for timed checks");
        self.active = Some(Reservation {
            owner: owner.to_owned(),
            ordinary,
            permits: BTreeSet::new(),
        });
        Ok(())
    }

    fn admit_ordinary(&mut self, run: &str, target: &Arc<TestUnit>) -> Result<(), &'static str> {
        if !self.needs_change(run) {
            return Ok(());
        }
        self.restore(Some(run));
        if self.changes.contains_key(run) {
            return Err(UNAVAILABLE);
        }
        if let Some(active) = &self.active {
            let ordinary = active.ordinary.clone();
            if self.apply(run, target, &ordinary) != Ok(true) {
                self.restore(Some(run));
                return Err(UNAVAILABLE);
            }
        }
        Ok(())
    }

    fn apply(
        &mut self,
        run: &str,
        target: &Arc<TestUnit>,
        cpus: &str,
    ) -> Result<bool, &'static str> {
        // A failed readback may follow a successful write. Include the
        // attempted unit in rollback and clear only our exact mask.
        let result = target.systemd.set_test_cpus(&target.unit, cpus, "");
        if !matches!(result, Ok(false) | Err(SystemdError::Invalid(_))) {
            self.changes.insert(
                run.to_owned(),
                Change {
                    target: target.clone(),
                    cpus: cpus.to_owned(),
                    confirmed: result.is_ok(),
                },
            );
        }
        result.map_err(|_| UNAVAILABLE)
    }

    fn restore(&mut self, only: Option<&str>) {
        self.changes.retain(|run, change| {
            if only.is_some_and(|id| id != run) {
                return true;
            }
            let restore = || change.target.systemd.set_test_cpus(&change.target.unit, "", &change.cpus);
            // Recover an ambiguous write once. The second call verifies a
            // successful reset or refuses to overwrite an independent change.
            let result = match restore() {
                Err(SystemdError::Invocation { .. } | SystemdError::Operation(_)) => restore(),
                result => result,
            };
            match result {
                Ok(_) => false,
                Err(SystemdError::Invalid(_)) => {
                    error!(run_id = %run, "test unit CPU settings changed independently, leaving them intact");
                    false
                }
                Err(_) => {
                    error!(run_id = %run, "could not restore the test unit's CPU set");
                    change.confirmed = false;
                    true
                }
            }
        });
    }

    fn finish(&mut self) {
        self.restore(None);
        if let Some(active) = self.active.take() {
            tracing::info!(run_id = %active.owner, pending_restores = self.changes.len(),
                "timed CPU reservation ended");
        }
    }
}

// Created inside the blocking operation so cancellation even before the
// JoinHandle delivers its result cannot strand a reservation.
pub(super) struct TimedPermit(Option<(CapacityBroker, String)>);

impl TimedPermit {
    fn release_worker(&mut self) -> Option<JoinHandle<()>> {
        let (broker, permit) = self.0.take()?;
        Some(spawn_blocking(move || {
            let mut timing = broker.timing();
            if let Some(active) = &mut timing.active
                && active.permits.remove(&permit)
                && active.permits.is_empty()
            {
                timing.finish();
            }
        }))
    }

    pub(super) async fn release(mut self) -> std::io::Result<()> {
        if let Some(worker) = self.release_worker() {
            worker.await.map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}

impl Drop for TimedPermit {
    fn drop(&mut self) {
        drop(self.release_worker());
    }
}
