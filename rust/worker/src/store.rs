//! The resident worker owns queue transitions. The supervisor only publishes
//! its immutable receipt. The request id binds retries to one exact job.
use base64::{Engine, engine::general_purpose::STANDARD};
use devcoordinator2_worker::{
    Demand, Job, QueueItem, Reply, Request, archive, digest_file, fresh_id, now,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const CHUNK: usize = 1 << 20;
pub const RECORD: &str = "record.json";
pub const SOURCE: &str = "source.tar.gz";
pub const RESULT: &str = "result.tar.gz";
pub const RECEIPT: &str = "receipt.json";

#[derive(Debug)]
pub struct Rejection(pub &'static str);

impl std::fmt::Display for Rejection {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.0)
    }
}
impl std::error::Error for Rejection {}

pub fn reject(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, Rejection(reason))
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    let meta = path.symlink_metadata()?;
    if archive::is_link(&meta) || !meta.is_dir() {
        return Err(reject("invalid_worker_directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(reject("worker_directory_must_be_private"));
        }
    }
    Ok(())
}

/// The supervisor starts in a separate process with only the job directory.
/// A missing opt-in keeps the native profile. A malformed opt-in must not
/// silently send temporary files back to the host's default disk.
pub fn native_job_temp(job_dir: &Path) -> io::Result<bool> {
    const SETTING: &[u8] = b"per-job\n";
    // Store::dir places each job under worker-data/jobs/<digest>.
    let root = job_dir
        .ancestors()
        .nth(2)
        .ok_or_else(|| reject("missing_parent"))?;
    let marker = match archive::open_file(root, "job-temp") {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = marker.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o7777 != 0o600 {
            return Err(reject("invalid_job_temp"));
        }
    }
    let mut bytes = Vec::new();
    marker
        .take(SETTING.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes != SETTING {
        return Err(reject("invalid_job_temp"));
    }
    Ok(true)
}

pub fn options() -> OpenOptions {
    let mut opts = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000);
    }
    opts
}

pub fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub fn load<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| reject("missing_parent"))?;
    let temp = parent.join(format!("{}.tmp", fresh_id()?));
    let mut file = options().create_new(true).write(true).open(&temp)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    sync_dir(parent)
}

fn hash(value: &impl Serialize) -> String {
    Sha256::digest(serde_json::to_vec(value).expect("serializable job"))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Serialize, Deserialize)]
struct Config {
    id: String,
    paused: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Completion {
    pub sha256: String,
    pub bytes: u64,
    pub exit_code: Option<i32>,
    pub failed: bool,
    pub measured: Demand,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub job: Job,
    pub phase: String,
    pub since: u64,
    demand: Demand,
    pub expired: bool,
    result: Option<Completion>,
}

impl Record {
    fn transition(&mut self, phase: &str) {
        self.phase = phase.to_owned();
        self.since = now();
    }

    pub fn timed_out(&self) -> bool {
        self.phase == "reserved"
            && now()
                >= self
                    .since
                    .saturating_add(self.job.reservation_seconds.into())
    }

    fn history(&self, root: &Path) -> PathBuf {
        root.join("history").join(hash(&(
            &self.job.project,
            &self.job.command,
            self.job.native,
        )))
    }

    fn apply_history(&mut self, root: &Path) -> io::Result<()> {
        let path = self.history(root);
        if path.try_exists()? {
            let previous: Demand = load(&path)?;
            if self.demand.cores == 0 {
                self.demand.cores = previous.cores;
            }
            if self.demand.memory_mb == 0 {
                self.demand.memory_mb = previous.memory_mb;
            }
            if self.demand.disk_mb == 0 {
                self.demand.disk_mb = previous.disk_mb;
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Released {
    id_hash: String,
    request_hash: String,
    digest: String,
}

impl Released {
    // A corrupted or misplaced receipt must never authorize removal.
    fn reclaim(&self, dir: &Path) -> io::Result<()> {
        if dir.file_name() != Some(self.id_hash.as_ref()) || self.digest.len() != 64 {
            return Err(reject("inconsistent_ack"));
        }
        if dir.join(RECORD).try_exists()? {
            let record: Record = load(&dir.join(RECORD))?;
            if self.request_hash != hash(&record.job)
                || record.result.is_none_or(|r| r.sha256 != self.digest)
            {
                return Err(reject("inconsistent_ack"));
            }
        }
        if dir.try_exists()? {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }
}

pub struct Store {
    pub root: PathBuf,
    config: Config,
    pub jobs: BTreeMap<String, Record>,
}

fn validate(job: &Job) -> io::Result<()> {
    if [&job.id, &job.origin, &job.project, &job.title]
        .iter()
        .any(|s| s.trim().is_empty() || s.len() > 512 || s.chars().any(char::is_control))
        || job.command.first().is_none_or(String::is_empty)
        || job.command.iter().any(|arg| arg.contains('\0'))
        || !archive::valid_outputs(&job.outputs, &job.output_files)
        || job.source_bytes == 0
        || job.source_sha256.len() != 64
        || !job.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || job.reservation_seconds > 3600
    {
        return Err(reject("invalid_job"));
    }
    Ok(())
}

impl Store {
    pub fn open(root: PathBuf) -> io::Result<Self> {
        for name in ["jobs", "released", "history"] {
            private_dir(&root.join(name))?;
        }
        let path = root.join("config.json");
        if !path.try_exists()? {
            save(
                &path,
                &Config {
                    id: fresh_id()?,
                    paused: false,
                },
            )?;
        }
        let mut store = Store {
            config: load(&path)?,
            root,
            jobs: BTreeMap::new(),
        };
        for entry in fs::read_dir(store.root.join("jobs"))? {
            let entry = entry?;
            let dir = entry.path();
            let key = entry.file_name();
            if !entry.file_type()?.is_dir() || archive::is_link(&dir.symlink_metadata()?) {
                return Err(reject("invalid_job_directory"));
            }
            let tombstone = store.root.join("released").join(&key);
            if tombstone.try_exists()? {
                // Receipt survived a crash during cleanup. Never resurrect it.
                let done: Released = load(&tombstone)?;
                done.reclaim(&dir)?;
                continue;
            }
            if !dir.join(RECORD).try_exists()? {
                continue;
            } // interrupted Begin
            let record: Record = load(&dir.join(RECORD))?;
            if dir != store.dir(&record.job.id) {
                return Err(reject("inconsistent_job_storage"));
            }
            store.jobs.insert(record.job.id.clone(), record);
        }
        Ok(store)
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.root.join("jobs").join(hash(&id))
    }

    pub fn worker_id(&self) -> &str {
        &self.config.id
    }
    pub fn accepting(&self) -> bool {
        !self.config.paused
    }

    pub fn pause(&mut self, paused: bool) -> io::Result<()> {
        let config = Config {
            id: self.config.id.clone(),
            paused,
        };
        save(&self.root.join("config.json"), &config)?;
        self.config = config;
        Ok(())
    }

    pub fn queue(&self) -> Vec<QueueItem> {
        let mut items: Vec<_> = self
            .jobs
            .values()
            .filter(|r| matches!(r.phase.as_str(), "waiting" | "running" | "reserved"))
            .map(|r| QueueItem {
                id: r.job.id.clone(),
                origin: r.job.origin.clone(),
                project: r.job.project.clone(),
                title: r.job.title.clone(),
                local: r.job.origin == self.config.id,
                phase: r.phase.clone(),
                reason: String::new(),
                since: r.since,
                demand: r.demand.clone(),
            })
            .collect();
        items.sort_by_key(|r| r.since);
        items
    }

    fn persist(&mut self, record: Record) -> io::Result<()> {
        save(&self.dir(&record.job.id).join(RECORD), &record)?;
        self.jobs.insert(record.job.id.clone(), record);
        Ok(())
    }

    pub fn admit(&mut self, id: &str) -> io::Result<()> {
        let mut record = self.jobs[id].clone();
        if record.phase != "waiting" {
            return Err(reject("not_waiting"));
        }
        record.transition(if record.job.reservation_seconds == 0 {
            "running"
        } else {
            "reserved"
        });
        self.persist(record)
    }

    pub fn expire(&mut self, id: &str) -> io::Result<()> {
        let mut record = self.jobs[id].clone();
        record.expired = true;
        record.transition("running"); // supervisor packages failure without launching
        self.persist(record)
    }

    pub fn finish(&mut self, id: &str, result: Completion) -> io::Result<()> {
        let mut record = self.jobs[id].clone();
        if !result.failed {
            save(&record.history(&self.root), &result.measured)?;
        }
        record.transition(if result.failed { "failed" } else { "complete" });
        record.result = Some(result);
        self.persist(record)
    }

    fn begin(&mut self, job: Job) -> io::Result<()> {
        validate(&job)?;
        if let Some(record) = self.jobs.get(&job.id) {
            if record.job != job {
                return Err(reject("different_job"));
            }
            return Ok(());
        }
        let dir = self.dir(&job.id);
        private_dir(&dir)?;
        sync_dir(&self.root.join("jobs"))?;
        options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(SOURCE))?
            .sync_all()?;
        self.persist(Record {
            demand: job.demand.clone(),
            job,
            phase: "uploading".into(),
            since: now(),
            expired: false,
            result: None,
        })
    }

    fn upload(&self, id: &str, offset: u64, data: String) -> io::Result<()> {
        let record = &self.jobs[id];
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| reject("invalid_base64"))?;
        let mut file = options()
            .read(true)
            .write(true)
            .open(self.dir(id).join(SOURCE))?;
        let current = file.metadata()?.len();
        if bytes.is_empty()
            || bytes.len() > CHUNK
            || offset > current
            || offset.saturating_add(bytes.len() as u64) > record.job.source_bytes
        {
            return Err(reject("invalid_chunk"));
        }
        // A lost reply or short write can leave a complete or partial prefix.
        // Verify retained bytes before appending only the missing suffix.
        let overlap = (current - offset).min(bytes.len() as u64) as usize;
        file.seek(SeekFrom::Start(offset))?;
        let mut retained = vec![0; overlap];
        file.read_exact(&mut retained)?;
        if retained != bytes[..overlap] {
            return Err(reject("different_chunk"));
        }
        if overlap != bytes.len() {
            if record.phase != "uploading" {
                return Err(reject("upload_closed"));
            }
            file.write_all(&bytes[overlap..])?;
            file.sync_all()?;
        }
        Ok(())
    }

    fn submit(&mut self, id: &str) -> io::Result<()> {
        let mut record = self.jobs[id].clone();
        if record.phase != "uploading" {
            return Ok(());
        }
        let path = self.dir(id).join(SOURCE);
        if path.metadata()?.len() != record.job.source_bytes {
            return Err(reject("upload_incomplete"));
        }
        if !digest_file(&path)?.eq_ignore_ascii_case(&record.job.source_sha256) {
            // Only a corrupt, never-submitted upload may be restarted.
            options()
                .write(true)
                .truncate(true)
                .open(path)?
                .sync_all()?;
            return Err(reject("wrong_source_digest"));
        }
        record.apply_history(&self.root)?;
        record.transition("waiting");
        self.persist(record)
    }

    fn commit(&mut self, id: &str) -> io::Result<()> {
        let mut record = self.jobs[id].clone();
        if record.timed_out() {
            self.expire(id)?;
            return Err(reject("reservation_expired"));
        }
        if record.expired {
            return Err(reject("reservation_expired"));
        }
        if record.phase == "reserved" {
            record.transition("running");
            self.persist(record)?;
        } else if record.job.reservation_seconds == 0
            || matches!(record.phase.as_str(), "uploading" | "waiting")
        {
            return Err(reject("not_reserved"));
        }
        Ok(())
    }

    pub fn handle(&mut self, request: Request) -> io::Result<Reply> {
        let id = match &request {
            Request::Begin { job } => &job.id,
            Request::Submit { id }
            | Request::Commit { id }
            | Request::Write { id, .. }
            | Request::Status { id }
            | Request::Read { id, .. }
            | Request::Ack { id, .. } => id,
            _ => return Err(reject("not_job_request")),
        }
        .clone();
        let dir = self.dir(&id);
        let tombstone = self.root.join("released").join(hash(&id));
        if tombstone.try_exists()? {
            let done: Released = load(&tombstone)?;
            match &request {
                Request::Begin { job } if hash(job) != done.request_hash => {
                    return Err(reject("different_job"));
                }
                Request::Ack { sha256, .. } if sha256 != &done.digest => {
                    return Err(reject("wrong_result_digest"));
                }
                Request::Write { .. } | Request::Read { .. } => {
                    return Err(reject("already_released"));
                }
                _ => {}
            }
            done.reclaim(&dir)?;
            return Ok(Reply {
                phase: "released".into(),
                result_sha256: done.digest,
                ..Reply::default()
            });
        }
        if !matches!(request, Request::Begin { .. }) && !self.jobs.contains_key(&id) {
            return Err(reject("unknown_job"));
        }
        let mut read = None;
        match request {
            Request::Begin { job } => self.begin(job)?,
            Request::Write { offset, data, .. } => self.upload(&id, offset, data)?,
            Request::Submit { .. } => self.submit(&id)?,
            Request::Commit { .. } => self.commit(&id)?,
            Request::Status { .. } => {}
            Request::Read { offset, .. } => read = Some(offset),
            Request::Ack { sha256, .. } => {
                let record = &self.jobs[&id];
                let result = record
                    .result
                    .as_ref()
                    .ok_or_else(|| reject("result_unavailable"))?;
                if result.sha256 != sha256 {
                    return Err(reject("wrong_result_digest"));
                }
                let released = Released {
                    id_hash: hash(&id),
                    request_hash: hash(&record.job),
                    digest: sha256.clone(),
                };
                save(&tombstone, &released)?;
                self.jobs.remove(&id);
                released.reclaim(&dir)?;
                return Ok(Reply {
                    phase: "released".into(),
                    result_sha256: sha256,
                    ..Reply::default()
                });
            }
            _ => unreachable!(),
        }
        let record = &self.jobs[&id];
        let mut reply = Reply {
            phase: record.phase.clone(),
            offset: dir.join(SOURCE).metadata()?.len(),
            ..Reply::default()
        };
        if let Some(result) = &record.result {
            reply.result_sha256 = result.sha256.clone();
            reply.result_bytes = result.bytes;
            reply.exit_code = result.exit_code;
            if let Some(offset) = read {
                if offset > result.bytes {
                    return Err(reject("invalid_offset"));
                }
                let mut file = options().read(true).open(dir.join(RESULT))?;
                file.seek(SeekFrom::Start(offset))?;
                let mut bytes = vec![0; (result.bytes - offset).min(CHUNK as u64) as usize];
                file.read_exact(&mut bytes)?;
                reply.offset = offset + bytes.len() as u64;
                reply.data = STANDARD.encode(bytes);
            }
        } else if read.is_some() {
            return Err(reject("result_unavailable"));
        }
        Ok(reply)
    }
}
