use crate::Metrics;
use std::path::{Path, PathBuf};
use sysinfo::{Disks, System};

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
        Metrics {
            cores: std::thread::available_parallelism()
                .map_or_else(|_| self.system.cpus().len().max(1), |n| n.get())
                as u32,
            cpu_percent: self.system.global_cpu_usage().clamp(0., 100.),
            memory_mb: self.system.total_memory() >> 20,
            available_mb: self.system.available_memory() >> 20,
            disk_mb,
            free_mb,
        }
    }
}
