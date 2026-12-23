//! Additional, small local coordination budgets for approved remote work.
//! All three kinds of work share one broker, one hard ceiling, pressure
//! handling, the same reservations, and the same connection-owned release.

use super::*;
use crate::execution::transport::Ticket;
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
    pub cost: Option<Cost>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Cost {
    pub millicores: u32,
    pub memory_mb: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Decision {
    Approved,
    Ordinary,
    Deny,
}

type Verifier = Arc<dyn Fn(&str, u32, &AtomicBool) -> Decision + Send + Sync>;

pub(crate) struct RemoteRun {
    pub(crate) tickets: BTreeMap<String, Ticket>,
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
            tickets: BTreeMap::new(),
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
    pub(super) ticket: Option<Ticket>,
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
    pub(super) destination: BTreeSet<u64>,
    pub(super) available_mb: u64,
    pub(super) runs: BTreeMap<String, RemoteRun>,
    pub(super) queued: VecDeque<u64>,
    pub(super) verifying: BTreeMap<u64, Route>,
    pub(super) next_turn: usize,
}

fn unavailable() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "executor identity is unavailable",
    )
}

impl CapacityBroker {
    /// Activate only after local setup and a fresh input check. A disconnected
    /// executor before activation cannot have received permission to launch.
    /// From the activation response onward, only an explicit verified
    /// completion can release the remote claim, even after a broker restart.
    pub(super) async fn serve_transport(
        &self,
        stream: &mut UnixStream,
        request: &AcquireRequest,
        permit: &str,
        ticket: &Ticket,
    ) -> std::io::Result<()> {
        for action in ["activate", "complete"] {
            let frame = tokio::select! {
                frame = read_line(stream) => frame,
                _ = self.transport_ended(permit) => return Ok(()),
            };
            let expected = serde_json::json!({
                "schema": CAPACITY_PROTOCOL_SCHEMA, "action": action,
                "run_id": request.run_id, "leaf_id": request.leaf_id, "permit_id": permit,
            });
            let received = frame
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
            if received.as_ref() != Some(&expected)
                || !self.is_active(permit).map_err(protocol_io)?
            {
                if action == "activate" {
                    let _ = ticket.cancel_unstarted().await;
                }
                return Ok(());
            }
            if action == "activate" {
                if ticket.activate().await.is_err() {
                    let _ = ticket.cancel_unstarted().await;
                    return Ok(());
                }
                // Only this already authenticated Unix permit sees the grant.
                // It never becomes a queue identity, event, or error detail.
                if let Some(grant) = ticket.grant() {
                    let mut line = serde_json::to_vec(grant)?;
                    line.push(b'\n');
                    timeout(WRITE_DEADLINE, stream.write_all(&line)).await??;
                    continue;
                }
            } else {
                ticket.release().await?;
            }
            timeout(WRITE_DEADLINE, stream.write_all(b"ok\n")).await??;
        }
        Ok(())
    }

    async fn transport_ended(&self, permit: &str) {
        loop {
            let notified = self.inner.notify.notified();
            if !self.is_active(permit).unwrap_or(false) {
                return;
            }
            notified.await;
        }
    }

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
                || route.cost.is_some() != run.tickets.contains_key(&request.leaf_id)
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
                    ticket: run.tickets.get(&request.leaf_id).cloned(),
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
            if !self.state().is_ok_and(|state| {
                state.remote.verifying.contains_key(&id) || state.remote.destination.contains(&id)
            }) {
                return;
            }
            notified.await;
        }
    }

    /// Do not occupy a local slot while another machine is busy. Re-enter
    /// ordinary selection and check the whole current approval after waiting.
    pub(super) async fn await_destination(
        &self,
        id: u64,
        ticket: &Ticket,
    ) -> std::io::Result<bool> {
        if ticket.ready().await? {
            return Ok(true);
        }
        {
            let mut state = self.state().map_err(protocol_io)?;
            if state.remote.verifying.remove(&id).is_none() {
                return Err(std::io::Error::other("transport cancelled"));
            }
            state.remote.destination.insert(id);
            let pending = state
                .pending
                .get_mut(&id)
                .expect("verification has a pending leaf");
            pending.waited = true;
            pending.outcome = PendingOutcome::Waiting;
            state
                .grant_ready(self.inner.random.as_ref(), self.inner.monotonic.seconds())
                .map_err(protocol_io)?;
        }
        self.inner.notify.notify_waiters();
        // The worker reports availability only in reply to this ticket.
        // Start each interval at the last waiting response so slow requests
        // cannot trigger catch-up probes. The caller still owns cancellation.
        let mut probes = interval(Duration::from_secs(2));
        loop {
            probes.reset();
            probes.tick().await;
            if ticket.ready().await? {
                break;
            }
        }
        let mut state = self.state().map_err(protocol_io)?;
        if state.remote.destination.remove(&id) {
            state.remote.queued.push_back(id);
            state
                .grant_ready(self.inner.random.as_ref(), self.inner.monotonic.seconds())
                .map_err(protocol_io)?;
        }
        drop(state);
        self.inner.notify.notify_waiters();
        Ok(false)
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
        let decision = if state.stopping
            || !state.owns_remote_request(&run, &check, peer)
            || (decision == Decision::Ordinary && peer.ticket.is_some())
        {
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
            Decision::Approved
                if state.paused || !state.has_room() || state.at_coordination_limit(peer.route) =>
            {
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
                self.remote.destination.remove(&id);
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

    pub(super) fn used(&self) -> usize {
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

    pub(super) fn host_busy(&self, proposed: Route) -> bool {
        self.coordinating().any(|route| {
            route.host == proposed.host && (route.cost.is_none() || proposed.cost.is_none())
        })
    }

    pub(super) fn at_coordination_limit(&self, proposed: Route) -> bool {
        if let Some(cost) = proposed.cost {
            let (cpu, memory) = self.coordinating().filter_map(|r| r.cost).fold(
                (cost.millicores as u64, cost.memory_mb as u64),
                |(cpu, memory), c| (cpu + c.millicores as u64, memory + c.memory_mb as u64),
            );
            return self.incoming.values().any(|row| row.demand.quiet)
                || cpu > self.logical_cpus as u64 * 1000
                || memory > self.remote.available_mb;
        }
        let limit = match proposed.role {
            RemoteRole::Collect => COLLECTION_LIMIT,
            RemoteRole::Execute => EXECUTION_LIMIT,
        };
        self.coordinating()
            .filter(|route| route.cost.is_none() && route.role == proposed.role)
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
            let Some(index) = self.remote.queued.iter().position(|id| {
                self.pending
                    .get(id)
                    .and_then(|request| request.remote)
                    .is_some_and(|route| {
                        route.role == role
                            && !self.host_busy(route)
                            && !self.at_coordination_limit(route)
                    })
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
            transports: None,
        };
        for route in self.active.values().filter_map(|permit| permit.remote) {
            if let Some(cost) = route.cost {
                let tally = result.transports.get_or_insert_default();
                tally.active += 1;
                tally.local_memory_mb += cost.memory_mb as u64;
                tally.local_millicores += cost.millicores;
                continue;
            }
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
            .chain(&self.remote.destination)
        {
            if self
                .pending
                .get(id)
                .and_then(|row| row.remote)
                .is_some_and(|r| r.cost.is_some())
            {
                result.transports.get_or_insert_default().waiting += 1;
                continue;
            }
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
