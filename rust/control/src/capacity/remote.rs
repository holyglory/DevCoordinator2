//! Additional, small local coordination budgets for approved remote work.
//! All three kinds of work share one broker, one hard ceiling, pressure
//! handling, the same reservations, and the same connection-owned release.

use super::*;
use devcoordinator2_api::results::{RemoteCapacity, RemoteRole};
use std::os::unix::fs::MetadataExt;
use tokio::net::unix::UCred;

// Independent of the learned build allowance. Each active wrapper consumes
// one coordination slot and exclusive use of its approved logical host.
const EXECUTION_LIMIT: usize = 2;
const COLLECTION_LIMIT: usize = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Route {
    pub host: u8,
    pub role: RemoteRole,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Decision {
    Approved,
    Ordinary,
    Deny,
}

type Verifier = Arc<dyn Fn(&str, u32, &AtomicBool) -> Decision + Send + Sync>;

pub(crate) struct RemoteRun {
    routes: BTreeMap<String, Route>,
    gid: u32,
    executor: (u64, u64),
    digest: String,
    verify: Verifier,
    // At most one grant per approved direct check. Results persist until the
    // supervisor has projected terminal status and released its registration.
    admitted: BTreeMap<String, Option<Route>>,
}

impl std::fmt::Debug for RemoteRun {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("RemoteRun").finish_non_exhaustive()
    }
}

impl RemoteRun {
    pub(crate) fn new(
        routes: BTreeMap<String, Route>,
        gid: u32,
        executor: (u64, u64),
        digest: String,
        verify: Verifier,
    ) -> Self {
        Self {
            routes,
            gid,
            executor,
            digest,
            verify,
            admitted: BTreeMap::new(),
        }
    }

    pub(super) fn granted(&self, check: &str) -> Option<Route> {
        self.admitted.get(check).copied().flatten()
    }

    pub(super) fn proposed(&self, check: &str) -> Option<Route> {
        self.routes.get(check).copied()
    }
}

pub(super) struct RemotePeer {
    pub(super) pid: u32,
    pub(super) route: Route,
    verify: Verifier,
}

impl RemotePeer {
    pub(super) fn verify(
        &self,
        check: String,
        cancelled: Arc<AtomicBool>,
    ) -> tokio::task::JoinHandle<Decision> {
        let verify = self.verify.clone();
        let pid = self.pid;
        tokio::task::spawn_blocking(move || verify(&check, pid, &cancelled))
    }
}

#[derive(Debug, Default)]
pub(super) struct RemoteState {
    pub(super) runs: BTreeMap<String, RemoteRun>,
    pub(super) queued: VecDeque<u64>,
    pub(super) verifying: BTreeMap<u64, Route>,
    next_turn: usize,
}

fn unavailable() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "executor identity is unavailable",
    )
}

impl CapacityBroker {
    pub(crate) fn register_remote_run(
        &self,
        run: &str,
        registration: RemoteRun,
    ) -> Result<(), ProtocolError> {
        let mut state = self.state()?;
        if state.stopping
            || !state.registered_runs.contains_key(run)
            || state.native_runs.contains_key(run)
            || state.remote.runs.contains_key(run)
        {
            return Err(unavailable());
        }
        state.remote.runs.insert(run.to_owned(), registration);
        Ok(())
    }

    pub(super) fn remote_peer(
        &self,
        request: &AcquireRequest,
        credentials: &UCred,
    ) -> Result<Option<RemotePeer>, ProtocolError> {
        let (peer, executor) = {
            let state = self.state()?;
            let Some(run) = state.remote.runs.get(&request.run_id) else {
                return Ok(None);
            };
            let Some(&route) = run.routes.get(&request.leaf_id) else {
                return Ok(None);
            };
            if state.registered_runs.get(&request.run_id) != Some(&credentials.uid())
                || run.gid != credentials.gid()
                || request.action == "fixture"
                || request.plan_digest.as_ref() != Some(&run.digest)
                || run.admitted.contains_key(&request.leaf_id)
            {
                return Err(unavailable());
            }
            let pid = credentials
                .pid()
                .and_then(|p| u32::try_from(p).ok())
                .ok_or_else(unavailable)?;
            (
                RemotePeer {
                    pid,
                    route,
                    verify: run.verify.clone(),
                },
                run.executor,
            )
        };
        // Claiming another run and check, even under the same Unix account,
        // never substitutes for the exact daemon-launched executable.
        let executable =
            std::fs::metadata(format!("/proc/{}/exe", peer.pid)).map_err(|_| unavailable())?;
        if (executable.dev(), executable.ino()) != executor {
            return Err(unavailable());
        }
        Ok(Some(peer))
    }

    /// Unregister and shutdown must wake an executor even if its source
    /// helper is still reading a large checkout outside the broker mutex.
    pub(super) async fn verification_ended(&self, id: u64) {
        loop {
            let notified = self.inner.notify.notified();
            if !self
                .state()
                .is_ok_and(|state| state.remote.verifying.contains_key(&id))
            {
                return;
            }
            notified.await;
        }
    }

    pub(super) fn finish_verification(
        &self,
        id: u64,
        peer: &RemotePeer,
        decision: Decision,
    ) -> Result<(), ProtocolError> {
        let now = self.inner.monotonic.seconds();
        let mut state = self.state()?;
        // Shutdown, cancellation and unregister can win while the helper
        // runs outside the mutex. A stale completion cannot resurrect a slot.
        if state.remote.verifying.remove(&id) != Some(peer.route) {
            return Ok(());
        }
        let Some(pending) = state.pending.get(&id) else {
            return Ok(());
        };
        let run = pending.run_id.clone();
        let check = pending.leaf_id.clone();
        let decision = if state.stopping || !state.owns_remote_request(&run, &check, peer) {
            Decision::Deny
        } else {
            decision
        };
        match decision {
            Decision::Deny => {
                state.pending.get_mut(&id).unwrap().outcome = PendingOutcome::Denied(
                    "the accepted test inputs or execution identity changed".into(),
                );
            }
            Decision::Ordinary => {
                state
                    .remote
                    .runs
                    .get_mut(&run)
                    .unwrap()
                    .admitted
                    .insert(check, None);
                let pending = state.pending.get_mut(&id).unwrap();
                pending.outcome = PendingOutcome::Waiting;
                pending.remote = None;
                pending.waited = true;
                state.queue_local(&run, id);
            }
            Decision::Approved if state.paused || !state.has_room() => {
                let pending = state.pending.get_mut(&id).unwrap();
                pending.outcome = PendingOutcome::Waiting;
                pending.waited = true;
                // Keep the original arrival order and check again at the
                // next opportunity. Neither the pause nor the cap is waived.
                let at = state.remote.queued.partition_point(|other| *other < id);
                state.remote.queued.insert(at, id);
            }
            Decision::Approved => {
                state.grant(
                    id,
                    None,
                    self.inner.random.as_ref(),
                    self.inner.monotonic.seconds(),
                )?;
                state
                    .remote
                    .runs
                    .get_mut(&run)
                    .unwrap()
                    .admitted
                    .insert(check, Some(peer.route));
            }
        }
        state.grant_ready(self.inner.random.as_ref(), now)?;
        drop(state);
        self.inner.notify.notify_waiters();
        Ok(())
    }
}

impl State {
    fn owns_remote_request(&self, run: &str, check: &str, peer: &RemotePeer) -> bool {
        self.remote.runs.get(run).is_some_and(|registration| {
            Arc::ptr_eq(&registration.verify, &peer.verify)
                && registration.routes.get(check) == Some(&peer.route)
                && !registration.admitted.contains_key(check)
        }) && (!self
            .resources
            .get(run)
            .is_some_and(|resources| resources.contains_key(check))
            || self.reservations.values().any(|reservation| {
                reservation.run_id == run
                    && reservation.check == check
                    && reservation.granted
                    && reservation.peer == Some(peer.pid)
            }))
    }

    pub(super) fn queue_remote(
        &mut self,
        run: &str,
        check: &str,
        id: u64,
        peer: &RemotePeer,
    ) -> Result<(), ProtocolError> {
        if !self.owns_remote_request(run, check, peer)
            || self
                .pending
                .values()
                .any(|pending| pending.run_id == run && pending.leaf_id == check)
        {
            return Err(unavailable());
        }
        self.remote.queued.push_back(id);
        Ok(())
    }

    pub(super) fn remove_remote_run(&mut self, run: &str) {
        if self.remote.runs.remove(run).is_none() {
            return;
        }
        for (&id, pending) in &mut self.pending {
            if pending.run_id == run {
                self.remote.verifying.remove(&id);
                pending.outcome = PendingOutcome::Denied("run is no longer active".into());
            }
        }
        self.remote
            .queued
            .retain(|id| self.pending.get(id).is_some_and(|row| row.run_id != run));
    }

    pub(super) fn local_active(&self) -> usize {
        if self.remote.runs.is_empty() {
            return self.active.len() + self.incoming.len();
        }
        self.active
            .values()
            .filter(|row| row.remote.is_none())
            .count()
            + self.incoming.len()
    }

    fn used(&self) -> usize {
        self.active.len() + self.remote.verifying.len() + self.incoming.len()
    }

    pub(super) fn within_cap(&self) -> bool {
        self.used() <= self.cap.unwrap_or(CAP_MAX) as usize
    }

    pub(super) fn has_room(&self) -> bool {
        self.used() < self.cap.unwrap_or(CAP_MAX) as usize
    }

    fn coordinating(&self) -> impl Iterator<Item = Route> + '_ {
        self.active
            .values()
            .filter_map(|row| row.remote)
            .chain(self.remote.verifying.values().copied())
    }

    pub(super) fn host_busy(&self, host: u8) -> bool {
        self.coordinating().any(|route| route.host == host)
    }

    pub(super) fn at_coordination_limit(&self, role: RemoteRole) -> bool {
        let limit = match role {
            RemoteRole::Collect => COLLECTION_LIMIT,
            RemoteRole::Execute => EXECUTION_LIMIT,
        };
        self.coordinating()
            .filter(|route| route.role == role)
            .count()
            >= limit
    }

    /// The local turn preserves the full existing run rotation (including
    /// checkout deadlines). Remote turns use arrival order among free hosts.
    /// Rotate all three when an administrator cap makes them compete.
    pub(super) fn select_remote(&mut self) -> bool {
        if self.remote.queued.is_empty() {
            return false;
        }
        let turns = [None, Some(RemoteRole::Collect), Some(RemoteRole::Execute)];
        for index in 0..turns.len() {
            let turn = (self.remote.next_turn + index) % turns.len();
            let Some(role) = turns[turn] else {
                if !self.round_robin.is_empty() && self.local_active() < self.effective() as usize {
                    self.remote.next_turn = (turn + 1) % turns.len();
                    return false;
                }
                continue;
            };
            if self.at_coordination_limit(role) {
                continue;
            }
            let Some(index) = self.remote.queued.iter().position(|id| {
                self.pending
                    .get(id)
                    .and_then(|request| request.remote)
                    .is_some_and(|route| route.role == role && !self.host_busy(route.host))
            }) else {
                continue;
            };
            let id = self.remote.queued.remove(index).unwrap();
            let request = self.pending.get_mut(&id).unwrap();
            request.outcome = PendingOutcome::Verifying;
            self.remote.verifying.insert(id, request.remote.unwrap());
            self.remote.next_turn = (turn + 1) % turns.len();
            return true;
        }
        false
    }

    pub(super) fn remote_capacity(&self) -> Option<RemoteCapacity> {
        if self.remote.runs.is_empty() {
            return None;
        }
        let mut result = RemoteCapacity {
            execution_limit: EXECUTION_LIMIT as u32,
            collection_limit: COLLECTION_LIMIT as u32,
            executing: 0,
            collecting: 0,
            waiting_for_execution: 0,
            waiting_for_collection: 0,
        };
        for route in self.active.values().filter_map(|permit| permit.remote) {
            match route.role {
                RemoteRole::Execute => result.executing += 1,
                RemoteRole::Collect => result.collecting += 1,
            }
        }
        for id in self
            .remote
            .queued
            .iter()
            .chain(self.remote.verifying.keys())
        {
            match self
                .pending
                .get(id)
                .and_then(|row| row.remote)
                .map(|route| route.role)
            {
                Some(RemoteRole::Execute) => result.waiting_for_execution += 1,
                Some(RemoteRole::Collect) => result.waiting_for_collection += 1,
                None => {}
            }
        }
        Some(result)
    }
}
