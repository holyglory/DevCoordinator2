//! Live projections are derived from broker-owned monotonic timestamps. The
//! executor report records completed waits only. Never change its stored bytes
//! or invent a process timestamp for a leaf that is still in the queue.

use super::*;
use devcoordinator2_api::results::{
    CapacityLocation, CapacityWaitReason as Reason, CheckAdmission, ExecutionProgress, RemoteRole,
    TestSummary,
};

fn admission(route: Option<Route>) -> CheckAdmission {
    CheckAdmission {
        location: if route.is_some() {
            CapacityLocation::Remote
        } else {
            CapacityLocation::Local
        },
        host: route.map(|route| route.host),
        role: route.map(|route| route.role),
        reason: None,
        queue_position: None,
        wait_ms: None,
    }
}

fn queued(route: Option<Route>, position: u32, reason: Reason, seconds: f64) -> CheckAdmission {
    CheckAdmission {
        reason: Some(reason),
        queue_position: Some(position),
        wait_ms: Some((seconds.max(0.0) * 1000.0) as u64),
        ..admission(route)
    }
}

fn observe(
    output: &mut Option<CheckAdmission>,
    execution: Option<&mut ExecutionProgress>,
    row: CheckAdmission,
) {
    if let Some(progress) = execution.filter(|progress| progress.waiting > 0) {
        progress.capacity_wait_ms = progress
            .capacity_wait_ms
            .saturating_add(row.wait_ms.unwrap_or_default());
        // Multiple cases may be waiting in parallel. Show the oldest ticket
        // and sum their elapsed waits, as the completed executor report does.
        if output.is_none_or(|current| current.wait_ms < row.wait_ms) {
            *output = Some(row);
        }
    }
}

impl State {
    fn wait_reason(&self, id: u64, pending: &Pending) -> Reason {
        if self.memory_emergency {
            Reason::MemoryEmergency
        } else if self.paused {
            Reason::SustainedPressure
        } else if self.remote.destination.contains(&id) {
            Reason::RemoteHost
        } else if matches!(pending.outcome, PendingOutcome::Verifying) {
            Reason::Verifying
        } else if self.cap.is_some() && !self.has_room() {
            Reason::AdministratorCap
        } else if let Some(route) = pending.remote {
            if self.host_busy(route) {
                Reason::RemoteHost
            } else if self.at_coordination_limit(route) {
                Reason::CoordinationCapacity
            } else {
                Reason::FairTurn
            }
        } else if self.local_active() >= self.effective() as usize {
            Reason::LocalCapacity
        } else {
            Reason::FairTurn
        }
    }
}

impl CapacityBroker {
    pub(crate) fn project_admission(&self, summary: &mut TestSummary, live: bool) {
        let Some(checks) = &mut summary.checks else {
            return;
        };
        let Ok(state) = self.state() else { return };
        let registration = state.remote.runs.get(&summary.run_id);
        for check in checks.iter_mut() {
            if check.execution.is_some() {
                check.admission = Some(admission(
                    registration.and_then(|run| run.granted(&check.name)),
                ));
            }
            for case in &mut check.cases {
                if case.execution.is_some() {
                    case.admission = Some(admission(None));
                }
            }
        }
        if !live {
            return;
        }
        let now = self.inner.monotonic.seconds();
        let mut positions = [0u32; 3];
        for (&id, request) in &state.pending {
            if !matches!(
                request.outcome,
                PendingOutcome::Waiting | PendingOutcome::Verifying
            ) {
                continue;
            }
            let index = match request.remote.map(|route| route.role) {
                None => 0,
                Some(RemoteRole::Collect) => 1,
                Some(RemoteRole::Execute) => 2,
            };
            positions[index] = positions[index].saturating_add(1);
            if request.run_id != summary.run_id {
                continue;
            }
            let mut parts = request.leaf_id.split('/');
            let name = parts.next().unwrap_or_default();
            let Some(check) = checks.iter_mut().find(|row| row.name == name) else {
                continue;
            };
            let row = queued(
                request.remote,
                positions[index],
                state.wait_reason(id, request),
                now - request.queued_at,
            );
            observe(&mut check.admission, check.execution.as_mut(), row);
            if matches!(parts.next(), Some("case" | "fixture" | "cleanup"))
                && let Some(id) = parts.next()
                && let Some(case) = check.cases.iter_mut().find(|row| row.id == id)
            {
                observe(&mut case.admission, case.execution.as_mut(), row);
            }
        }
        for (index, reservation) in state
            .reservations
            .values()
            .filter(|row| !row.granted)
            .enumerate()
        {
            if reservation.run_id == summary.run_id
                && let Some(check) = checks
                    .iter_mut()
                    .find(|check| check.name == reservation.check && check.resource_waiting)
            {
                check.admission = Some(queued(
                    registration.and_then(|run| run.proposed(&check.name)),
                    saturating_u32(index + 1),
                    Reason::ResourceConflict,
                    now - reservation.queued_at,
                ));
            }
        }
    }
}
