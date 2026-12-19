//! A private per-account spool is the only bridge between SSH stdio and
//! the resident scheduler. A generation prevents stale requests reaching a
//! restarted service. Losing a reply is safe: job operations are idempotent.
use crate::store::{self, reject};
use devcoordinator2_worker::{Reply, Request, fresh_id};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_REQUEST: u64 = 2 << 20; // 1 MiB plus base64 and JSON framing
const DEADLINE: Duration = Duration::from_secs(120);

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Unlike durable records, these are ephemeral transport frames.
    let temp = path.with_extension("tmp");
    let mut file = store::options().create_new(true).write(true).open(&temp)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(temp, path)
}

fn error(e: io::Error) -> Reply {
    let code = if let Some(reason) = e
        .get_ref()
        .and_then(|e| e.downcast_ref::<store::Rejection>())
    {
        reason.0
    } else if e.kind() == io::ErrorKind::StorageFull {
        "storage_full"
    } else {
        "worker_io_failed"
    };
    Reply {
        error: Some(code.into()),
        ..Reply::default()
    }
}

pub struct Endpoint {
    _lock: File,
    dir: PathBuf,
    generation: String,
    sweep: Instant,
}

impl Endpoint {
    pub fn bind(root: &Path) -> io::Result<Self> {
        let lock = store::options()
            .read(true)
            .write(true)
            .create(true)
            .open(root.join("serve.lock"))?;
        // An offline probe may briefly acquire this lock just as we start.
        // A live service holds it throughout its lifetime.
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < Duration::from_secs(1) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err(reject("worker_already_running")),
                Err(TryLockError::Error(err)) => return Err(err),
            }
        }
        let dir = root.join("spool");
        store::private_dir(&dir)?;
        let generation = fresh_id()?;
        store::save(&root.join("generation"), &generation)?;
        Ok(Self {
            _lock: lock,
            dir,
            generation,
            sweep: Instant::now(),
        })
    }

    pub fn dispatch(
        &mut self,
        mut handle: impl FnMut(Request) -> io::Result<Reply>,
    ) -> io::Result<bool> {
        let sweep = self.sweep.elapsed() > Duration::from_secs(60);
        if sweep {
            self.sweep = Instant::now();
        }
        let mut busy = false;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                continue;
            }
            if !name.starts_with(&self.generation) || !name.ends_with(".req") {
                if sweep
                    && entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|at| at.elapsed().ok())
                        .is_some_and(|age| age > DEADLINE)
                {
                    let _ = fs::remove_file(path);
                }
                continue;
            }
            // Consume the frame once. A transport failure can only cause a
            // retry from the caller, never autonomous replay by the worker.
            let Ok(file) = store::options().read(true).open(&path) else {
                continue;
            };
            let mut frame = Vec::new();
            file.take(MAX_REQUEST + 1).read_to_end(&mut frame)?;
            if fs::remove_file(&path).is_err() {
                continue;
            }
            let reply = serde_json::from_slice(&frame)
                .map_err(|_| reject("invalid_request"))
                .and_then(&mut handle)
                .unwrap_or_else(error);
            publish(&path.with_extension("reply"), &serde_json::to_vec(&reply)?)?;
            busy = true;
        }
        Ok(busy)
    }
}

fn running(lock: &File) -> io::Result<()> {
    // Concurrent probes must not mistake each other for a resident.
    match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => Ok(()),
        Ok(()) => {
            lock.unlock()?;
            Err(reject("worker_offline"))
        }
        Err(TryLockError::Error(err)) => Err(err),
    }
}

fn exchange(root: &Path, frame: &[u8], session: &mut Option<String>) -> io::Result<Vec<u8>> {
    let lock = store::options()
        .read(true)
        .write(true)
        .open(root.join("serve.lock"))
        .map_err(|_| reject("worker_offline"))?;
    running(&lock)?;
    let active = root.join("generation");
    let generation: String = store::load(&active)?;
    // Health and the subsequent job requests must go to the very same
    // service incarnation. A reconnect always starts with a new handshake.
    if session.get_or_insert_with(|| generation.clone()) != &generation {
        return Err(reject("worker_restarted"));
    }
    let request = root
        .join("spool")
        .join(format!("{generation}-{}.req", fresh_id()?));
    let reply = request.with_extension("reply");
    publish(&request, frame)?;
    let started = Instant::now();
    let mut delay = Duration::from_millis(1);
    loop {
        if reply.try_exists()? {
            let result = fs::read(&reply)?;
            fs::remove_file(reply)?;
            return Ok(result);
        }
        if started.elapsed() > DEADLINE {
            let _ = fs::remove_file(&request);
            return Err(reject("worker_timeout"));
        }
        if started.elapsed() > Duration::from_millis(100) {
            running(&lock)?;
            if store::load::<String>(&active)? != generation {
                return Err(reject("worker_restarted"));
            }
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(50));
    }
}

pub fn rpc(root: &Path) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut frame = Vec::new();
    let mut session = None;
    loop {
        frame.clear();
        let size = (&mut input)
            .take(MAX_REQUEST + 1)
            .read_until(b'\n', &mut frame)?;
        if size == 0 {
            return Ok(());
        }
        let result = if size as u64 > MAX_REQUEST {
            if !frame.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Err(reject("request_too_large"))
        } else {
            exchange(root, &frame, &mut session)
        };
        match result {
            Ok(bytes) => output.write_all(&bytes)?,
            Err(err) => serde_json::to_writer(&mut output, &error(err))?,
        }
        output.write_all(b"\n")?;
        output.flush()?;
    }
}
