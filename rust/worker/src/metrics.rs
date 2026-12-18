use crate::Metrics;
use std::path::{Path, PathBuf};
use sysinfo::{Disks, System};

// On Darwin sysinfo 0.37 subtracts the compressor from free + inactive
// pages. The compressor is already part of used_memory, and is disjoint
// from those reclaimable pages. Subtract the occupied set exactly once.
#[cfg(any(target_os = "macos", test))]
fn darwin_available(total: u64, used: u64) -> u64 {
    // sysinfo leaves used at zero if the initial Mach query fails.
    if used == 0 {
        0
    } else {
        total.saturating_sub(used)
    }
}

/// One sampler per machine. CPU deltas always use the preceding observation.
pub struct MetricsSampler {
    system: System,
    disks: Disks,
    root: PathBuf,
    last: std::time::Instant,
}
impl MetricsSampler {
    pub fn new(root: &Path) -> Self {
        let mut system = System::new();
        system.refresh_cpu_usage();
        Self {
            system,
            disks: Disks::new_with_refreshed_list(),
            root: root.to_owned(),
            last: std::time::Instant::now(),
        }
    }

    pub fn sample(&mut self) -> Metrics {
        self.system.refresh_memory();
        if self.last.elapsed() >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL {
            self.system.refresh_cpu_usage();
            self.last = std::time::Instant::now();
        }
        let disk = self
            .disks
            .list_mut()
            .iter_mut()
            .filter(|disk| self.root.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().as_os_str().len());
        let (disk_mb, free_mb) = disk.map_or((0, 0), |d| {
            d.refresh();
            (d.total_space() >> 20, d.available_space() >> 20)
        });
        let total = self.system.total_memory();
        #[cfg(target_os = "macos")]
        let available = darwin_available(total, self.system.used_memory());
        #[cfg(not(target_os = "macos"))]
        let available = self.system.available_memory();
        Metrics {
            cores: std::thread::available_parallelism()
                .map_or_else(|_| self.system.cpus().len().max(1), |n| n.get())
                as u32,
            cpu_percent: self.system.global_cpu_usage().clamp(0., 100.),
            memory_mb: total >> 20,
            available_mb: available >> 20,
            disk_mb,
            free_mb,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Demand, QueueItem, Scheduler};

    #[test]
    fn compressed_pages_do_not_starve_a_small_job_on_darwin() {
        // A 16 KiB-page machine where compressed pages outnumber free
        // and inactive pages. Used is active + wired + compressor + speculative.
        let total = 524_288;
        let used = 123_453 + 95_902 + 141_392 + 2_709;
        let sample = |pages| Metrics {
            cores: 8,
            memory_mb: 8192,
            available_mb: darwin_available(total << 14, pages << 14) >> 20,
            free_mb: 4096,
            ..Default::default()
        };
        let mut jobs = [QueueItem {
            id: "small".into(),
            origin: "origin".into(),
            project: "build".into(),
            title: "build".into(),
            phase: "waiting".into(),
            local: false,
            reason: String::new(),
            since: 0,
            demand: Demand {
                cores: 1,
                memory_mb: 128,
                ..Default::default()
            },
        }];
        let mut policy = Scheduler::default();
        for unavailable in [0, total - 1024, total + 1] {
            assert_eq!(
                policy.choose(1, &sample(unavailable), &mut jobs, true),
                None
            );
            assert_eq!(jobs[0].reason, "memory");
        }
        assert_eq!(policy.choose(2, &sample(used), &mut jobs, true), Some(0));
    }
}
