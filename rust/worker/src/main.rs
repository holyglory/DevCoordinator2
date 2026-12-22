mod ipc;
mod runner;
mod store;
mod transport;

use devcoordinator2_worker::{
    Health, MetricsSampler, QueueItem, Reply, Request, Scheduler, VERSION, coordinator_admit,
    coordinator_sync, now,
};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use store::{Store, reject};

struct Service {
    store: Store,
    transports: transport::Claims,
    runners: runner::Supervisors,
    scheduler: Scheduler,
    sampler: MetricsSampler,
    coordinator: bool,
    synced: Option<(Instant, Option<Health>)>,
    busy: HashSet<String>,
    health: Health,
}

impl Service {
    fn open(root: PathBuf, coordinator: bool) -> io::Result<Self> {
        let sampler = MetricsSampler::new(&root);
        let store = Store::open(root)?;
        let transports = transport::Claims::open(&store.root, store.worker_id())?;
        Ok(Self {
            health: Health {
                coordinator,
                version: VERSION,
                exact_output_files: true,
                transport_claims: true,
                verified_transport_return: true,
                worker_id: store.worker_id().to_owned(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                ..Health::default()
            },
            store,
            transports,
            sampler,
            coordinator,
            scheduler: Scheduler::default(),
            runners: runner::Supervisors::default(),
            synced: None,
            busy: HashSet::new(),
        })
    }

    fn synchronize(&mut self, queue: &[QueueItem]) -> bool {
        if !self.coordinator {
            return true;
        }
        let poll = Duration::from_secs(3);
        if self
            .synced
            .as_ref()
            .is_none_or(|(time, _)| time.elapsed() >= poll)
        {
            // Only our active reservations belong in the broker's reconciliation
            // input. Its local work is included exclusively in the health view.
            let active: Vec<_> = queue
                .iter()
                .filter(|item| matches!(item.phase.as_str(), "running" | "reserved"))
                .cloned()
                .collect();
            self.synced = Some((Instant::now(), coordinator_sync(&active).ok()));
            self.busy.clear();
        }
        matches!(self.synced, Some((_, Some(_))))
    }

    fn devices(&self) -> Vec<String> {
        let path = self.store.root.join("devices.json");
        let mut devices: Vec<String> = store::load(&path).unwrap_or_default();
        if let Some((_, Some(local))) = &self.synced {
            devices.extend_from_slice(&local.devices);
        }
        devices.retain(|name| {
            !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
        });
        devices.sort();
        devices.dedup();
        devices
    }

    fn update(&mut self) -> io::Result<()> {
        self.runners.reconcile(&mut self.store)?;
        let mut queue = self.store.queue();
        self.transports.extend(&mut queue)?;
        let synced = self.synchronize(&queue);
        let stamp = now();
        if self.health.sampled_at != stamp {
            self.health.metrics = self.sampler.sample();
            self.health.sampled_at = stamp;
        }
        self.health.accepting = synced && self.store.accepting();
        self.health.devices = self.devices();
        if synced {
            let mut deferred: Vec<_> = queue
                .extract_if(.., |row| {
                    if row.phase != "waiting" {
                        return false;
                    }
                    let unavailable = row
                        .demand
                        .exclusive
                        .iter()
                        .filter_map(|resource| resource.strip_prefix("device:"))
                        .any(|name| !self.health.devices.iter().any(|d| d == name));
                    if unavailable {
                        row.reason = "device_unavailable".into();
                    } else if self.busy.contains(&row.id) {
                        row.reason = "coordinator_busy".into();
                    } else {
                        return false;
                    }
                    true
                })
                .collect();
            while let Some(index) = self.scheduler.choose(
                stamp,
                &self.health.metrics,
                &mut queue,
                self.health.accepting,
            ) {
                if self.coordinator && !coordinator_admit(&queue[index]).unwrap_or(false) {
                    // A distinct candidate may still fit the broker's limits.
                    let mut row = queue.remove(index);
                    self.busy.insert(row.id.clone());
                    row.reason = "coordinator_busy".into();
                    deferred.push(row);
                    continue;
                }
                let row = &mut queue[index];
                if self.transports.contains(&row.id) {
                    self.transports.reserve(row)?;
                } else {
                    self.store.admit(&row.id)?;
                    let record = &self.store.jobs[&row.id];
                    row.since = record.since;
                    row.phase.clone_from(&record.phase);
                }
            }
            queue.extend(deferred);
            self.runners.reconcile(&mut self.store)?;
        } else {
            for row in queue.iter_mut().filter(|row| row.phase == "waiting") {
                row.reason = "coordinator_unavailable".into();
            }
        }
        self.health.projects.clear();
        if let Some((_, Some(local))) = &self.synced {
            queue.extend_from_slice(&local.queue);
            self.health.projects.clone_from(&local.projects);
        }
        self.health.queue = queue;
        Ok(())
    }

    fn handle(&mut self, request: Request) -> io::Result<Reply> {
        match request {
            Request::ReserveTicket {
                claim,
                worker_id,
                controller_sha256,
                wrapper_sha256,
            } => {
                if self.store.jobs.contains_key(&claim.id) {
                    return Err(reject("different_job"));
                }
                let id = self.transports.reserve_ticket(
                    claim,
                    worker_id,
                    controller_sha256,
                    wrapper_sha256,
                )?;
                self.update()?;
                self.transports.status(&id)
            }
            Request::Ticket {
                id,
                origin,
                worker_id,
                key,
                step,
            } => {
                self.update()?;
                self.transports
                    .advance(&id, &origin, &worker_id, &key, step, &self.health)
            }
            Request::Transport { claim } => {
                if self.store.jobs.contains_key(&claim.id) {
                    return Err(reject("different_job"));
                }
                let id = self.transports.enqueue(claim)?;
                self.update()?;
                self.transports.status(&id)
            }
            Request::ActivateTransport { id, origin } => {
                self.update()?;
                self.transports
                    .activate(&id, &origin, self.health.accepting)
            }
            Request::ReleaseTransport { id, origin } => self.transports.release(&id, &origin),
            Request::Begin { job }
                if self.transports.contains(&job.id) || self.transports.completed(&job.id)? =>
            {
                Err(reject("different_job"))
            }
            Request::Health | Request::Pause { .. } => {
                if let Request::Pause { paused } = request {
                    self.store.pause(paused)?;
                }
                self.update()?;
                Ok(Reply {
                    health: Some(self.health.clone()),
                    ..Reply::default()
                })
            }
            other => self.store.handle(other),
        }
    }
}

fn serve(root: PathBuf, coordinator: bool) -> io::Result<()> {
    store::private_dir(&root)?;
    let mut endpoint = ipc::Endpoint::bind(&root)?;
    let mut service = Service::open(root, coordinator)?;
    let mut due = Instant::now();
    let mut activity = due;
    loop {
        if Instant::now() >= due {
            service.update()?;
            due = Instant::now() + Duration::from_millis(250);
        }
        if endpoint.dispatch(|request| service.handle(request))? {
            activity = Instant::now();
        } else {
            let delay = if activity.elapsed() < Duration::from_secs(2) {
                4
            } else {
                80
            };
            std::thread::sleep(Duration::from_millis(delay));
        }
    }
}

fn default_root() -> io::Result<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(name)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| reject("missing_home"))?;
    Ok(Path::new(&home).join(".devcoordinator2"))
}

fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut root = None;
    let mut command = None;
    let mut coordinator = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--version") if command.is_none() => {
                println!(
                    "devcoordinator2-worker {} protocol {} {}",
                    env!("CARGO_PKG_VERSION"),
                    VERSION,
                    option_env!("DEVCOORDINATOR2_SOURCE_COMMIT").unwrap_or("development")
                );
                return Ok(());
            }
            Some("serve" | "rpc") if command.is_none() => command = Some(arg),
            Some("--root") if root.is_none() => {
                root = Some(PathBuf::from(
                    args.next().ok_or_else(|| reject("missing_root"))?,
                ));
            }
            Some("--coordinator") => coordinator = true,
            Some("run-child") if command.is_none() => {
                let dir = args.next().ok_or_else(|| reject("missing_job"))?;
                return runner::supervise(Path::new(&dir));
            }
            _ => return Err(reject("invalid_worker_command")),
        }
    }
    let base = match root {
        Some(path) => path,
        None => default_root()?,
    };
    let root = std::path::absolute(base)?.join("worker-data");
    match command.as_deref().and_then(|c| c.to_str()) {
        Some("serve") => serve(root, coordinator),
        Some("rpc") if !coordinator => ipc::rpc(&root),
        _ => Err(reject("expected_serve_or_rpc")),
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("worker unavailable ({})", error.kind());
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
