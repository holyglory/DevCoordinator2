//! One supervisor per admitted job. The supervisor owns an OS lock throughout
//! the run and never depends on the lifetime of an SSH session or scheduler.
//! The durable 'started' marker is written before spawn. If the supervisor
//! itself dies, an unknown exit becomes failure evidence, never a second run.
use crate::store::{self, Completion, RECEIPT, RECORD, RESULT, Record, SOURCE, Store};
use devcoordinator2_worker::{Demand, Job, archive, digest_file, now};
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tar::Builder;

const LOGS: [&str; 2] = ["stdout.log", "stderr.log"];

#[derive(Default)]
pub struct Supervisors(BTreeMap<String, Child>);

fn claim(dir: &Path) -> io::Result<Option<File>> {
    let lock = store::options()
        .create(true)
        .read(true)
        .write(true)
        .open(dir.join("run.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

impl Supervisors {
    pub fn reconcile(&mut self, store: &mut Store) -> io::Result<()> {
        for job in store.queue() {
            if store.jobs[&job.id].timed_out() {
                store.expire(&job.id)?;
            }
            if store.jobs[&job.id].phase != "running" {
                continue;
            }
            if let Some(child) = self.0.get_mut(&job.id) {
                if child.try_wait()?.is_none() {
                    continue;
                }
                self.0.remove(&job.id);
            }
            let dir = store.dir(&job.id);
            let Some(lock) = claim(&dir)? else {
                continue;
            }; // an earlier service's supervisor
            if dir.join(RECEIPT).try_exists()? {
                store.finish(&job.id, store::load(&dir.join(RECEIPT))?)?;
                continue;
            }
            let mut supervisor = Command::new(std::env::current_exe()?);
            supervisor
                .arg("run-child")
                .arg(&dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                supervisor.process_group(0);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                supervisor.creation_flags(0x0800_0200); // no console, new process group
            }
            drop(lock);
            match supervisor.spawn() {
                Ok(child) => {
                    self.0.insert(job.id, child);
                }
                Err(_) => {
                    if let Some(_lock) = claim(&dir)? {
                        if dir.join(RECEIPT).try_exists()? {
                            store.finish(&job.id, store::load(&dir.join(RECEIPT))?)?;
                            continue;
                        }
                        // Recheck after reacquiring the lock. The helper may
                        // have written its launch marker while this spawn was
                        // in flight, in which case publishing a receipt here
                        // could race a command that still needs to be reaped.
                        if dir.join("started").try_exists()? {
                            continue;
                        }
                        // No helper reached the launch boundary, so this is a
                        // certain pre-spawn failure.
                        finish(
                            &dir,
                            &store.jobs[&job.id],
                            Execution::failure("spawn_failed"),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Execution {
    exit_code: Option<i32>,
    failure: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    incomplete_outputs: Vec<String>,
    measured: Demand,
    started_at: Option<u64>,
    finished_at: u64,
}

impl Execution {
    fn failure(reason: &str) -> Self {
        Self {
            failure: Some(reason.into()),
            finished_at: now(),
            ..Self::default()
        }
    }
}

fn log(dir: &Path, name: &str) -> io::Result<File> {
    store::options()
        .create(true)
        .append(true)
        .open(dir.join(name))
}

pub fn supervise(dir: &Path) -> io::Result<()> {
    let Some(_lock) = claim(dir)? else {
        return Ok(());
    };
    let record: Record = store::load(&dir.join(RECORD))?;
    if record.phase != "running" || dir.join(RECEIPT).try_exists()? {
        return Ok(());
    }
    let report = dir.join("execution.json");
    let started = dir.join("started");
    let execution = if report.try_exists()? {
        store::load(&report)?
    } else if record.expired {
        Execution::failure("reservation_expired")
    } else if started.try_exists()? {
        Execution {
            started_at: wait_for_orphan(dir)?,
            ..Execution::failure("supervisor_interrupted")
        }
    } else {
        store::save(&started, &now())?;
        let result = match launch(dir, &record.job) {
            Ok((child, started)) => monitor(dir, child, started)?,
            Err(reason) => Execution::failure(reason),
        };
        store::save(&report, &result)?;
        result
    };
    finish(dir, &record, execution)
}

// If just the supervisor died, an existing command may still be producing
// logs. Keep its capacity and defer recovery until it exits.
fn wait_for_orphan(dir: &Path) -> io::Result<Option<u64>> {
    let path = dir.join("pid.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let (raw_pid, at): (u32, u64) = store::load(&path)?;
    if raw_pid == 0 {
        return Err(store::reject("invalid_process_metadata"));
    }
    let pid = Pid::from_u32(raw_pid);
    let mut system = System::new();
    loop {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing(),
        );
        if !system.process(pid).is_some_and(|p| {
            p.start_time() <= at.saturating_add(1) && p.status() != sysinfo::ProcessStatus::Zombie
        }) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // The durable pid record proves that a child was spawned even when it has
    // already exited or its pid has since been reused.
    Ok(Some(at))
}

// An error from this function is proof that no command started. Keep all
// fallible work after spawn in monitor, including recording the PID.
fn launch(dir: &Path, job: &Job) -> Result<(Child, u64), &'static str> {
    let source = dir.join(SOURCE);
    let work = dir.join("work");
    if !digest_file(&source)
        .map_err(|_| "invalid_source")?
        .eq_ignore_ascii_case(&job.source_sha256)
    {
        return Err("invalid_source");
    }
    if let Err(error) = archive::unpack_source(&source, &work, job.demand.disk_mb) {
        return Err(if error.kind() == io::ErrorKind::FileTooLarge {
            "source_too_large"
        } else {
            "invalid_source"
        });
    }
    let mut command = command(dir, &work, job).map_err(|_| "spawn_failed")?;
    let started = now();
    let child = command.spawn().map_err(|_| "spawn_failed")?;
    Ok((child, started))
}

fn command(dir: &Path, work: &Path, job: &Job) -> io::Result<Command> {
    // Windows resolves a relative executable before changing the child's
    // directory. Explicit paths in a snapshot must always use the snapshot.
    let program = Path::new(&job.command[0]);
    let mut command = if program.is_relative() && program.components().count() > 1 {
        Command::new(work.join(program))
    } else {
        Command::new(program)
    };
    command
        .args(&job.command[1..])
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(log(dir, LOGS[0])?)
        .stderr(log(dir, LOGS[1])?);
    if !job.native {
        // A disposable profile for ordinary builds. Native jobs instead use
        // the destination account's existing installed tools and profile.
        let home = dir.join("home");
        store::private_dir(&home)?;
        command.env_clear();
        for key in [
            "PATH",
            "LANG",
            "LC_ALL",
            "SystemRoot",
            "WINDIR",
            "ComSpec",
            "PATHEXT",
            "ProgramFiles",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            command.env(key, &home);
        }
        command.env("XDG_CACHE_HOME", home.join(".cache"));
    }
    if !job.native || store::native_job_temp(dir)? {
        let temp = dir.join("tmp");
        store::private_dir(&temp)?;
        for key in ["TMPDIR", "TEMP", "TMP"] {
            command.env(key, &temp);
        }
    }
    Ok(command)
}

fn monitor(dir: &Path, mut child: Child, started: u64) -> io::Result<Execution> {
    // Always reap the child, including if saving diagnostic information fails.
    let mut metadata_failed = store::save(&dir.join("pid.json"), &(child.id(), started)).is_err();
    let (exit, mut measured) = match measure(&mut child) {
        Ok(result) => result,
        Err(_) => {
            // If waiting also fails, publish no receipt. Recovery will see the
            // durable marker and must never run the command again.
            metadata_failed = true;
            (child.wait()?, Demand::default())
        }
    };
    measured.disk_mb = tree_size(dir).div_ceil(1 << 20);
    Ok(Execution {
        exit_code: exit.code(),
        failure: metadata_failed
            .then(|| "process_metadata_failed".into())
            .or_else(|| exit.code().is_none().then(|| "command_interrupted".into())),
        incomplete_outputs: Vec::new(),
        measured,
        started_at: Some(started),
        finished_at: now(),
    })
}

fn measure(child: &mut Child) -> io::Result<(std::process::ExitStatus, Demand)> {
    let root = Pid::from_u32(child.id());
    let mut system = System::new();
    let mut observed = Demand::default();
    let mut next = Instant::now();
    loop {
        if let Some(exit) = child.try_wait()? {
            return Ok((exit, observed));
        }
        if Instant::now() >= next {
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .without_tasks()
                    .with_memory()
                    .with_cpu(),
            );
            // Account for build/test subprocesses without sampling unrelated workloads.
            let mut pids = HashSet::from([root]);
            loop {
                let before = pids.len();
                for (id, process) in system.processes() {
                    if process.parent().is_some_and(|p| pids.contains(&p)) {
                        pids.insert(*id);
                    }
                }
                if pids.len() == before {
                    break;
                }
            }
            let mut cpu = 0.0;
            let mut memory = 0u64;
            for process in pids.iter().filter_map(|id| system.process(*id)) {
                cpu += process.cpu_usage();
                memory = memory.saturating_add(process.memory());
            }
            observed.cores = observed.cores.max((cpu / 100.).ceil() as u32);
            observed.memory_mb = observed.memory_mb.max(memory.div_ceil(1 << 20));
            next = Instant::now() + Duration::from_secs(1);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn tree_size(dir: &Path) -> u64 {
    let mut size = 0u64;
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if archive::is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            } else if meta.is_file() {
                size = size.saturating_add(meta.len());
            }
        }
    }
    size
}

fn outputs(root: &Path, job: &Job, incomplete: &mut Vec<String>) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let mut visited = HashSet::new();
    let mut remaining = job
        .outputs
        .iter()
        .map(|name| (name.clone(), name, true))
        .chain(
            job.output_files
                .iter()
                .map(|name| (name.clone(), name, false)),
        )
        .collect::<Vec<_>>();
    while let Some((name, declared, recursive)) = remaining.pop() {
        if !visited.insert((declared, name.clone())) {
            continue;
        }
        let collect = || -> io::Result<()> {
            if !archive::valid_relative(&name) || archive::is_link(&root.symlink_metadata()?) {
                return Err(store::reject("invalid_output"));
            }
            let mut path = root.to_path_buf();
            for part in name.split('/') {
                path.push(part);
                if archive::is_link(&path.symlink_metadata()?) {
                    return Err(store::reject("linked_output"));
                }
            }
            let meta = path.symlink_metadata()?;
            if meta.is_file() {
                // Check for inaccessible files and hard links before writing a
                // tar header. Reopen safely at pack time in case of replacement.
                archive::check_file(root, &name)?;
                files.insert(name);
            } else if recursive && meta.is_dir() {
                for entry in fs::read_dir(path)? {
                    let file = entry?
                        .file_name()
                        .into_string()
                        .map_err(|_| store::reject("invalid_output"))?;
                    remaining.push((format!("{name}/{file}"), declared, true));
                }
            } else {
                return Err(store::reject("special_output"));
            }
            Ok(())
        };
        if collect().is_err() && !incomplete.contains(declared) {
            incomplete.push(declared.clone());
        }
    }
    files
}

fn bundle(dir: &Path, execution: &mut Execution, job: &Job) -> io::Result<()> {
    let work = dir.join("work");
    let files = if execution.started_at.is_none()
        && archive::confirmed_non_start(execution.failure.as_deref())
    {
        // Keep the launch failure and never package staged inputs as results.
        execution.incomplete_outputs.clone_from(&job.output_files);
        BTreeSet::new()
    } else {
        let files = outputs(&work, job, &mut execution.incomplete_outputs);
        if !execution.incomplete_outputs.is_empty() {
            execution.failure = Some("output_collection_failed".into());
        }
        files
    };
    let temp = dir.join("result.tmp");
    let file = store::options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp)?;
    let mut builder = Builder::new(GzEncoder::new(file, Compression::fast()));
    for name in LOGS {
        archive::append_file(&mut builder, dir, name, name)?;
    }
    store::save(&dir.join("result.json"), execution)?;
    archive::append_file(&mut builder, dir, "result.json", "result.json")?;
    for name in files {
        archive::append_file(&mut builder, &work, &name, &format!("outputs/{name}"))?;
    }
    builder.into_inner()?.finish()?.sync_all()?;
    fs::rename(temp, dir.join(RESULT))?;
    store::sync_dir(dir)
}

fn finish(dir: &Path, record: &Record, mut execution: Execution) -> io::Result<()> {
    for name in LOGS {
        log(dir, name)?.sync_all()?;
    }
    // A write failure or a mid-pack change must retry packaging the saved
    // execution on reconciliation, never replace it with a logs-only success.
    bundle(dir, &mut execution, &record.job)?;
    let path = dir.join(RESULT);
    store::save(
        &dir.join(RECEIPT),
        &Completion {
            sha256: digest_file(&path)?,
            bytes: path.metadata()?.len(),
            failed: execution.failure.is_some(),
            exit_code: execution.exit_code,
            measured: execution.measured,
        },
    )
}
