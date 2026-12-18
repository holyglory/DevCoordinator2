//! Incoming work joins the broker's existing critical section. Its execution
//! lives beyond an SSH connection (and even a daemon restart), unlike a
//! connection permit. Only the local installation worker reconciles holds.
use super::*;
use devcoordinator2_worker::{Demand, QueueItem};

pub(super) fn restore(db: &Database) -> Result<BTreeMap<String, QueueItem>, ProtocolError> {
    db.read(|c| {
        let mut rows = c.prepare("SELECT item::text FROM execution_admissions")?;
        let mut holds = BTreeMap::new();
        for row in rows.query_map([], |r| r.get::<_, String>(0))? {
            let item: QueueItem = serde_json::from_str(&row?).map_err(|_| invalid())?;
            holds.insert(item.id.clone(), item);
        }
        Ok(holds)
    })
    .map_err(database_error)
}
fn invalid() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ParamsInvalid,
        "Invalid destination admission record.",
    )
}
fn matches_claims(d: &Demand, claims: &[ResourceClaim]) -> bool {
    d.exclusive
        .iter()
        .any(|key| claims.iter().any(|c| &c.id == key))
}
impl State {
    // Account for simultaneous starts and reservations on both sides of the
    // broker. A settled process is already included in measured utilization.
    pub(super) fn starting_cores(&self, elapsed: f64) -> usize {
        let now = devcoordinator2_worker::now();
        let startup = devcoordinator2_worker::WARMUP;
        let launching = self
            .active
            .values()
            .filter(|a| a.remote.is_none() && elapsed - a.started < startup as f64)
            .count();
        self.incoming
            .values()
            .filter(|i| i.phase == "reserved" || now.saturating_sub(i.since) < startup)
            .fold(launching, |n, i| {
                n.saturating_add(i.demand.cores.max(1) as usize)
            })
    }
    fn fits_incoming(&self, row: &QueueItem, elapsed: f64) -> bool {
        if self.paused
            || self.stopping
            || !self.has_room()
            || self.local_active() >= self.effective() as usize
            || self.local_waiting() != 0
            || self.incoming.values().any(|i| i.demand.quiet)
            || (row.demand.quiet && self.local_active() != 0)
            || self
                .reservations
                .values()
                .any(|r| matches_claims(&row.demand, &r.claims))
        {
            return false;
        }
        let busy = self.starting_cores(elapsed);
        let wanted = row.demand.cores.max(1) as usize;
        busy.saturating_add(wanted) <= self.logical_cpus
    }
}
impl CapacityBroker {
    pub(crate) fn admit_incoming(&self, mut row: QueueItem) -> Result<bool, ProtocolError> {
        if !valid_run_id(&row.id) {
            return Err(invalid());
        }
        let mut s = self.state()?;
        if let Some(already) = s.incoming.get(&row.id) {
            return Ok(already.origin == row.origin);
        }
        if !s.fits_incoming(&row, self.inner.monotonic.seconds()) {
            return Ok(false);
        }
        row.phase = "running".into();
        row.since = devcoordinator2_worker::now();
        let json = serde_json::to_string(&row).map_err(|_| invalid())?;
        // Reserve before unlocking so no competing local grant can slip in.
        // Never hold the scheduling lock across a database call.
        s.incoming.insert(row.id.clone(), row.clone());
        drop(s);
        let saved=self.inner.database.call(|c|{
            c.execute("INSERT INTO execution_admissions (id,item) VALUES($1,$2::jsonb) ON CONFLICT(id) DO UPDATE SET item=EXCLUDED.item",crate::database::params![row.id,json])?;
            Ok(())
        });
        if let Err(e) = saved {
            self.state()?.incoming.remove(&row.id);
            return Err(database_error(e));
        }
        Ok(true)
    }
    pub(crate) fn sync_incoming(&self, items: Vec<QueueItem>) -> Result<(), ProtocolError> {
        if items
            .iter()
            .any(|i| !valid_run_id(&i.id) || !matches!(i.phase.as_str(), "reserved" | "running"))
        {
            return Err(invalid());
        }
        let next = items
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect::<BTreeMap<_, _>>();
        if self.state()?.incoming == next {
            return Ok(());
        }
        self.inner
            .database
            .transaction(|tx| {
                tx.execute("DELETE FROM execution_admissions", [])?;
                for row in next.values() {
                    let json = serde_json::to_string(row).map_err(|_| invalid())?;
                    tx.execute(
                        "INSERT INTO execution_admissions (id,item) VALUES($1,$2::jsonb)",
                        crate::database::params![row.id, json],
                    )?;
                }
                Ok(())
            })
            .map_err(database_error)?;
        let mut s = self.state()?;
        s.incoming = next;
        s.grant_ready(self.inner.random.as_ref(), self.inner.monotonic.seconds())?;
        drop(s);
        self.inner.notify.notify_waiters();
        Ok(())
    }
    pub(crate) fn execution_queue(&self) -> Result<Vec<QueueItem>, ProtocolError> {
        let s = self.state()?;
        let now = devcoordinator2_worker::now();
        let elapsed = self.inner.monotonic.seconds();
        let item = |run: &str, title: &str, phase: &str, since: f64, reason: &str| QueueItem {
            id: format!("{run}/{title}"),
            origin: "local".into(),
            project: run.to_owned(),
            title: title.to_owned(),
            local: true,
            phase: phase.into(),
            reason: reason.into(),
            since: now.saturating_sub((elapsed - since).max(0.) as u64),
            demand: Demand::default(),
        };
        let mut rows = Vec::new();
        for a in s.active.values().filter(|a| a.remote.is_none()) {
            rows.push(item(&a.run_id, &a.leaf_id, "running", a.started, ""));
        }
        for p in s
            .pending
            .values()
            .filter(|p| p.remote.is_none() && matches!(p.outcome, PendingOutcome::Waiting))
        {
            let reason = if s.paused {
                "pressure"
            } else if s.incoming.values().any(|i| i.demand.quiet) {
                "exclusive_measurement"
            } else {
                "capacity"
            };
            rows.push(item(&p.run_id, &p.leaf_id, "waiting", p.queued_at, reason));
        }
        for r in s.reservations.values().filter(|r| !r.granted) {
            rows.push(item(
                &r.run_id,
                &r.check,
                "waiting",
                r.queued_at,
                "resource",
            ));
        }
        Ok(rows)
    }
}
pub(super) fn blocked_by_incoming(state: &State, claims: &[ResourceClaim]) -> bool {
    state
        .incoming
        .values()
        .any(|row| matches_claims(&row.demand, claims))
}
