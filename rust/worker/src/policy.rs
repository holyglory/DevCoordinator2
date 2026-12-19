//! Selection is per destination. Estimates protect simultaneous starts.
//! Later samples reclaim unused estimates, without preempting any running job.
use crate::{Demand, Metrics, QueueItem};

pub const CPU_HOT: f32 = 98.;
pub const CPU_WINDOW: u64 = 180;
pub const QUIET_CPU: f32 = 5.;
pub const QUIET_WINDOW: u64 = 30;
pub const WARMUP: u64 = 15;

#[derive(Debug, Default)]
pub struct Scheduler {
    hot_since: Option<u64>,
    quiet_since: Option<u64>,
    last_sample: Option<u64>,
    last_cool_cores: Option<f32>,
}
#[derive(Default)]
struct Load<'a> {
    slots: usize,
    cores: u32,
    memory: u64,
    disk: u64,
    quiet: bool,
    exclusive: Vec<&'a str>,
}

impl Scheduler {
    pub fn choose(
        &mut self,
        now: u64,
        metrics: &Metrics,
        queue: &mut [QueueItem],
        accepting: bool,
    ) -> Option<usize> {
        if self.last_sample.is_none_or(|t| now < t || now - t > 22) {
            self.hot_since = None;
            self.quiet_since = None;
            self.last_cool_cores = None;
        }
        self.last_sample = Some(now);
        if metrics.cpu_percent >= CPU_HOT {
            self.hot_since.get_or_insert(now);
        } else {
            self.hot_since = None;
            self.last_cool_cores = Some(metrics.cores as f32 * metrics.cpu_percent / 100.);
        }
        let mut used = Load::default();
        for row in queue
            .iter()
            .filter(|r| matches!(r.phase.as_str(), "running" | "reserved"))
        {
            used.slots += 1;
            used.quiet |= row.demand.quiet;
            if row.phase == "reserved" || now.saturating_sub(row.since) < WARMUP {
                used.cores = used.cores.saturating_add(row.demand.cores.max(1));
                used.memory = used.memory.saturating_add(row.demand.memory_mb);
            }
            used.disk = used.disk.saturating_add(row.demand.disk_mb);
            used.exclusive
                .extend(row.demand.exclusive.iter().map(String::as_str));
        }
        if metrics.cpu_percent <= QUIET_CPU && used.slots == 0 {
            self.quiet_since.get_or_insert(now);
        } else {
            self.quiet_since = None;
        }
        let hot = self
            .hot_since
            .is_some_and(|t| now.saturating_sub(t) >= CPU_WINDOW);
        let quiet = self
            .quiet_since
            .is_some_and(|t| now.saturating_sub(t) >= QUIET_WINDOW);
        let available = ((metrics.cores as f32 - self.last_cool_cores.unwrap_or(0.)).ceil() as u32)
            .saturating_sub(used.cores);
        let free = metrics.available_mb.saturating_sub(used.memory);
        let available_disk = metrics.free_mb.saturating_sub(used.disk);
        let fits = |d: &Demand, local: bool| -> &'static str {
            if !accepting && !local {
                return "paused";
            }
            if used.quiet {
                return "exclusive_measurement";
            }
            if hot {
                return "sustained_cpu";
            }
            if metrics.memory_mb == 0 || free < d.memory_mb.max(64) || free < metrics.memory_mb / 20
            {
                return "memory";
            }
            if d.disk_mb > available_disk {
                return "disk";
            }
            if d.exclusive
                .iter()
                .any(|name| used.exclusive.contains(&name.as_str()))
            {
                return "resource";
            }
            if d.quiet && !quiet {
                return "quiet_host";
            }
            if d.cores > metrics.cores || (d.cores.max(1) > available && used.slots != 0) {
                return "cores";
            }
            ""
        };
        // A quiet test waits for a genuinely quiet interval. Once alone it must
        // get a chance to measure that interval before more peers are admitted.
        let mut winner = None;
        let mut reasons = Vec::new();
        let mut draining = false;
        for local in [true, false] {
            for (i, row) in queue
                .iter()
                .enumerate()
                .filter(|(_, r)| r.phase == "waiting" && r.local == local)
            {
                let reason = fits(&row.demand, local);
                let reason = if reason.is_empty() && draining {
                    "quiet_period"
                } else {
                    reason
                };
                if reason == "quiet_host" && used.slots == 0 && self.quiet_since.is_some() {
                    draining = true;
                }
                if reason.is_empty() && winner.is_none() {
                    winner = Some(i);
                }
                reasons.push((i, reason));
            }
        }
        for (i, reason) in reasons {
            queue[i].reason = reason.to_owned();
        }
        winner
    }
}
