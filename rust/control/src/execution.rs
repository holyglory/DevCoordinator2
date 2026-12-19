//! Direct execution hosts. Only this installation's explicit registrations are
//! polled. SSH is always launched under the account owning the connection.
use crate::{
    access::Caller,
    capacity::CapacityBroker,
    database::{Database, DatabaseError, OptionalExtension, params},
    repository::Registry,
    storage::hash,
    usage::user_record,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use devcoordinator2_api::{ErrorCode, ProtocolError, execution as api};
use devcoordinator2_worker::{Health, Job, MetricsSampler, archive, digest_file, fresh_id, now};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{Notify, watch},
};

mod polling;
#[cfg(test)]
mod tests;
mod transfer;
pub(crate) mod transport;

type Result<T> = std::result::Result<T, ProtocolError>;
fn bad(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}
fn conflict(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, message)
}
fn denied() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "This operation requires the authorized local account.",
    )
}
fn db(e: DatabaseError) -> ProtocolError {
    match e {
        DatabaseError::Domain(e) => e,
        _ => ProtocolError::new(
            ErrorCode::InternalError,
            "Execution records are temporarily unavailable.",
        ),
    }
}
fn storage(_: io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::InternalError,
        "Could not open private execution storage.",
    )
}

fn execution_contract() -> api::ExecutionContract {
    api::ExecutionContract::default()
}

fn refusal_for(problem: Option<&str>, phase: Option<&str>) -> Option<api::Refusal> {
    let problem = problem?;
    let (code, message, action, retryable) = match problem {
        "output_collection_failed" if phase == Some("outputs_incomplete") => (
            "outputs_incomplete",
            "The worker kept the workspace because it could not verify every declared output or confirm whether the command started.",
            "Read execution.result or use execution-download. Check for existing work before retrying, recover needed files over authorized SSH, then release only with the verified result hash.",
            false,
        ),
        "verification_failed" | "wrong_result_digest" | "wrong_source_digest" => (
            "integrity_verification_failed",
            "The worker result did not pass integrity verification.",
            "Inspect the status and worker health, then retry after the source and result digests are consistent.",
            true,
        ),
        "identity_changed" => (
            "worker_identity_changed",
            "The selected worker identity changed during execution.",
            "Inspect execution.list and verify the worker before retrying.",
            true,
        ),
        "unreachable"
        | "worker_unavailable"
        | "worker_offline"
        | "worker_timeout"
        | "transfer_interrupted" => (
            "worker_unavailable",
            "The selected worker could not be reached long enough to advance this execution.",
            "Inspect execution.list, restore the worker connection, and retry while preserving this status.",
            true,
        ),
        "output_files_unsupported" => (
            "output_files_unsupported",
            "This worker cannot collect exact regular files.",
            "Keep this job and restore a worker advertising health.exact_output_files. Collection will continue automatically.",
            true,
        ),
        "version_mismatch" => (
            "worker_version_mismatch",
            "The selected worker does not speak the required execution protocol.",
            "Install a matching worker version, then inspect execution.list before retrying.",
            false,
        ),
        "coordinator_required" => (
            "coordinator_required",
            "The local destination is not running a coordinator-capable worker.",
            "Start the coordinator worker and inspect execution.list before retrying.",
            false,
        ),
        "registration_conflict" => (
            "worker_registration_conflict",
            "The selected worker registration changed while this execution was advancing.",
            "Inspect execution.list and submit again only after the destination identity is stable.",
            true,
        ),
        "request_refused" | "invalid_job" | "spawn_failed" => (
            "worker_refused_request",
            "The worker refused or could not launch this execution request.",
            "Inspect execution status and the host contract, then correct the command or destination before retrying.",
            false,
        ),
        "launch_failed"
        | "supervisor_unavailable"
        | "supervisor_interrupted"
        | "worker_restarted" => (
            "worker_restarted",
            "The worker could not confirm what happened to the command. It may have run.",
            "Check execution.status and any available execution.result. Inspect the workspace for existing work before deciding whether to retry.",
            false,
        ),
        "output_collection_failed" => (
            "outputs_incomplete",
            "The declared output bundle is incomplete, but available logs and result metadata are preserved.",
            "Read execution.result or the execution-download helper before releasing with the verified result hash.",
            false,
        ),
        _ => (
            "execution_problem",
            "The execution has a recorded problem.",
            "Inspect execution status and execution.list before deciding whether to retry or release.",
            false,
        ),
    };
    Some(api::Refusal {
        code: code.into(),
        message: message.into(),
        action: action.into(),
        retryable,
    })
}

fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir)
}
fn safe_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn valid_target(s: &str) -> bool {
    let (user, host) = s.split_once('@').map_or((None, s), |(u, h)| (Some(u), h));
    user.is_none_or(safe_name)
        && !host.is_empty()
        && host.len() <= 253
        && (host.parse::<std::net::IpAddr>().is_ok() || host.split('.').all(safe_name))
}
#[derive(Clone)]
struct Destination {
    target: String,
    uid: u32,
    windows: bool,
    worker_id: Option<String>,
}
fn account_command(uid: u32, exe: &Path) -> io::Result<Command> {
    let me = rustix::process::geteuid().as_raw();
    if uid == 0 || (me != 0 && me != uid) {
        return Err(io::Error::other("invalid execution account"));
    }
    let user = user_record(uid)?;
    let home = PathBuf::from(user.home);
    let mut c = if me == uid {
        Command::new(exe)
    } else {
        let mut cmd = Command::new("/usr/bin/setpriv");
        cmd.args([
            "--reuid",
            &uid.to_string(),
            "--regid",
            &user.gid.to_string(),
            "--init-groups",
            "--",
        ])
        .arg(exe);
        cmd
    };
    c.current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let config = home.join(".devcoordinator2/ssh_config");
    if exe == Path::new("/usr/bin/ssh") && config.is_file() {
        c.arg("-F").arg(config);
    }
    Ok(c)
}

#[derive(Clone)]
pub struct Execution {
    database: Database,
    registry: Registry,
    capacity: CapacityBroker,
    root: PathBuf,
    signal: Arc<Notify>,
    admissions: Arc<Mutex<()>>,
    sampler: Arc<Mutex<Option<MetricsSampler>>>,
}

impl Execution {
    pub(crate) fn new(
        database: Database,
        registry: Registry,
        capacity: CapacityBroker,
        state: &Path,
    ) -> Self {
        Self {
            database,
            registry,
            capacity,
            root: state.join("execution"),
            signal: Arc::new(Notify::new()),
            admissions: Arc::new(Mutex::new(())),
            sampler: Arc::new(Mutex::new(None)),
        }
    }

    fn account(&self) -> Result<u32> {
        self.database.read(|c|Ok(c.query_row("SELECT COALESCE((SELECT owner_uid FROM execution_hosts WHERE name='local'),execution_uid) FROM agent_runtime_settings WHERE singleton=1",[],|r|r.get(0))?)).map_err(db)
    }

    fn local_health(&self) -> Result<Health> {
        let mut sampler = self
            .sampler
            .lock()
            .map_err(|_| conflict("Machine sampling unavailable."))?;
        let metrics = sampler
            .get_or_insert_with(|| MetricsSampler::new(&self.root))
            .sample();
        drop(sampler);
        let projects = self
            .database
            .read(|c| {
                let mut query = c.prepare("SELECT name FROM projects ORDER BY name LIMIT 500")?;
                Ok(query
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<crate::database::Result<Vec<_>>>()?)
            })
            .map_err(db)?;
        Ok(Health {
            version: devcoordinator2_worker::VERSION,
            coordinator: true,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            queue: self.capacity.execution_queue()?,
            projects,
            metrics,
            sampled_at: now(),
            ..Default::default()
        })
    }

    pub(crate) fn broker(&self, p: api::Broker, caller: &Caller) -> Result<api::Admission> {
        if caller.is_console() || caller.uid == 0 || caller.uid != self.account()? {
            return Err(denied());
        }
        let _guard = self
            .admissions
            .lock()
            .map_err(|_| conflict("Capacity reconciliation unavailable."))?;
        match p {
            api::Broker::Sync { active } => {
                self.capacity.sync_incoming(active)?;
                Ok(api::Admission {
                    granted: true,
                    health: Some(self.local_health()?),
                })
            }
            api::Broker::Admit { item } => Ok(api::Admission {
                granted: self.capacity.admit_incoming(item)?,
                health: None,
            }),
        }
    }

    pub(crate) fn list(&self) -> Result<api::Inventory> {
        let mut hosts=self.database.read(|c|{
            let mut q=c.prepare("SELECT name,target,sampled_at,health::text,problem,pending_pause FROM execution_hosts ORDER BY name<>'local',lower(name)")?;
            let rows=q.query_map([],|r|{
                let raw:Option<String>=r.get(3)?;
                let health:Option<Health>=raw.and_then(|s|serde_json::from_str(&s).ok());
                let last_seen:Option<u64>=r.get(2)?;
                let pending:Option<bool>=r.get(5)?;
                let problem:Option<String>=r.get(4)?;
                Ok(api::Host{
                    name:r.get(0)?,target:r.get(1)?,last_seen,
                    online:health.is_some() && problem.is_none() && last_seen.is_some_and(|s|now().saturating_sub(s)<45),
                    paused:pending.unwrap_or_else(||health.as_ref().is_some_and(|v|!v.accepting)),health,problem
                })
            })?.collect::<crate::database::Result<Vec<_>>>()?;
            Ok(rows)
        }).map_err(db)?;
        if hosts.first().is_none_or(|h| h.name != "local") {
            hosts.insert(
                0,
                api::Host {
                    name: "local".into(),
                    ..Default::default()
                },
            );
        }
        let local = &mut hosts[0];
        if !local.online {
            local.health = Some(self.local_health()?);
            local.online = true;
            local.last_seen = Some(now());
            local.paused = true;
            local.problem = Some("worker_unavailable".into());
        }
        Ok(api::Inventory {
            contract: execution_contract(),
            hosts,
        })
    }

    pub(crate) fn tailscale(&self) -> Result<api::Devices> {
        let output = std::process::Command::new("/usr/bin/timeout")
            .env_clear()
            .args(["4", "/usr/bin/tailscale", "status", "--json"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| bad("Tailscale is unavailable."))?;
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| bad("Tailscale is unavailable."))?;
        let peers = value
            .get("Peer")
            .and_then(|v| v.as_object())
            .filter(|_| output.status.success())
            .ok_or_else(|| bad("Cannot list Tailscale peers."))?;
        let mut devices = peers
            .values()
            .filter_map(|v| {
                let name = v["HostName"].as_str()?.to_owned();
                let dns = v["DNSName"].as_str().unwrap_or("").trim_end_matches('.');
                let target = if valid_target(dns) {
                    dns
                } else {
                    v["TailscaleIPs"][0].as_str()?
                };
                valid_target(target).then(|| api::Device {
                    name,
                    target: target.into(),
                    os: v["OS"].as_str().unwrap_or_default().into(),
                    online: v["Online"].as_bool().unwrap_or(false),
                })
            })
            .collect::<Vec<_>>();
        devices.sort_by_key(|v| v.name.to_lowercase());
        Ok(api::Devices { devices })
    }

    pub(crate) fn configure(&self, p: api::Configure, caller: &Caller) -> Result<api::Inventory> {
        let uid = if caller.is_console() || caller.uid == 0 {
            self.account()?
        } else {
            caller.uid
        };
        self.database.transaction(|tx|{
            match p {
                api::Configure::Add{name,target}=>{
                    if name.eq_ignore_ascii_case("local") || !safe_name(&name) || !valid_target(&target) {return Err(bad("Use a unique server name and SSH alias or user@hostname.").into())}
                    if tx.execute("INSERT INTO execution_hosts(name,target,owner_uid) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",params![name,target,uid])?!=1{
                        return Err(conflict("The SSH target or server name is already registered.").into())
                    }
                }
                api::Configure::Pause{name,paused}=>{
                    if tx.execute("UPDATE execution_hosts SET pending_pause=$2 WHERE name=$1",params![name,paused])?==0{return Err(bad("Server not found.").into())}
                }
                api::Configure::Remove{name}=>{
                    if name=="local"{return Err(bad("The local Coordinator cannot be removed.").into())}
                    tx.query_row("SELECT name FROM execution_hosts WHERE name=$1 FOR UPDATE",[&name],|_|Ok(())).optional()?.ok_or_else(||bad("Server not found."))?;
                    if tx.query_row("SELECT EXISTS(SELECT 1 FROM execution_jobs WHERE host=$1 AND phase NOT IN ('released','rejected'))",[&name],|r|r.get::<_,bool>(0))?{
                        return Err(conflict("This server still has unfinished jobs or results awaiting collection.").into())
                    }
                    tx.execute("DELETE FROM execution_hosts WHERE name=$1",[&name])?;
                }
            };
            Ok(())
        }).map_err(db)?;
        self.signal.notify_one();
        self.list()
    }
}

fn require_local(caller: &Caller) -> Result<()> {
    if caller.is_console() || caller.uid == 0 {
        Err(denied())
    } else {
        Ok(())
    }
}

impl Execution {
    pub(crate) fn submit(&self, p: api::Submit, caller: &Caller) -> Result<api::Status> {
        require_local(caller)?;
        if !archive::valid_outputs(&p.outputs, &p.output_files) {
            return Err(bad(
                "Use relative paths. Each output_files entry must be unique, absent from outputs and never a parent of another declaration.",
            ));
        }
        if p.title.trim().is_empty()
            || p.title.len() > 180
            || p.title.chars().any(char::is_control)
            || p.command.first().is_none_or(String::is_empty)
            || p.command.iter().any(|a| a.contains('\0'))
            || p.inputs.iter().any(|v| !archive::valid_relative(v))
            || p.reservation_seconds > 3600
            || p.idempotency_key.trim().is_empty()
            || p.idempotency_key.len() > 256
            || p.demand.exclusive.len() > 32
            || p.demand
                .exclusive
                .iter()
                .any(|x| x.trim().is_empty() || x.len() > 128 || x.chars().any(char::is_control))
        {
            return Err(bad(
                "Check the job title, command, paths, resource names and reservation duration.",
            ));
        }
        let key =
            hash(format!("{}:{}:{}", caller.uid, p.repository_id, p.idempotency_key).as_bytes());
        let fingerprint =
            hash(&serde_json::to_vec(&p).map_err(|_| bad("Invalid execution request."))?);
        let matching = |id: String, known: String| {
            if known != fingerprint {
                return Err(conflict(
                    "Request key already used for a different execution.",
                ));
            }
            self.status(&id, caller)
        };
        if let Some((id, sha)) = self
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT id,request_sha FROM execution_jobs WHERE request_key=$1",
                    [&key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
            })
            .map_err(db)?
        {
            return matching(id, sha);
        }
        let source = Path::new(&p.path);
        let (registered, uid, _) = self
            .registry
            .registered_execution_source_for(source, Some((caller.uid, caller.gid)))?;
        if registered.repository_id != p.repository_id {
            return Err(denied());
        }
        let (origin,worker_id,owner_uid,exact)=self.database.read(|c|Ok(c.query_row(
            "SELECT l.worker_id,h.worker_id,h.owner_uid,COALESCE(h.health->'exact_output_files'='true'::jsonb,false)
             FROM execution_hosts l JOIN execution_hosts h ON h.name=$1
             WHERE l.name='local' AND l.worker_id IS NOT NULL AND h.worker_id IS NOT NULL",
            [&p.host],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,u32>(2)?,r.get::<_,bool>(3)?))).optional()?)).map_err(db)?
            .ok_or_else(||conflict("Wait for the local and selected workers to confirm their identities."))?;
        if owner_uid != caller.uid {
            return Err(denied());
        }
        if !p.output_files.is_empty() && !exact {
            return Err(conflict(
                "No job was submitted. Check execution.list for health.exact_output_files on this worker. Upgrade it or use an authorized exact-file transfer before retrying.",
            ));
        }
        let id = fresh_id().map_err(storage)?;
        private_dir(&self.root).map_err(storage)?;
        let stage = tempfile::Builder::new()
            .prefix("staging-")
            .tempdir_in(&self.root)
            .map_err(storage)?;
        let path = stage.path().join("source.tar.gz");
        let archive = fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(storage)?;
        let cli = std::env::current_exe().map_err(storage)?;
        #[cfg(test)]
        let cli = std::env::var_os("DEVCOORDINATOR2_TEST_CLI")
            .map(PathBuf::from)
            .unwrap_or(cli);
        let mut command = account_command(uid, &cli).map_err(storage)?.into_std();
        command
            .current_dir(source)
            .arg("--internal-execution-snapshot")
            .args(&p.inputs)
            .stdout(archive.try_clone().map_err(storage)?);
        if !command.status().map_err(storage)?.success() {
            return Err(bad(
                "Could not snapshot the registered checkout. Check tracked files and explicit inputs for unsupported paths or links.",
            ));
        }
        archive.sync_all().map_err(storage)?;
        let job = Job {
            id: id.clone(),
            origin,
            project: registered.display_name,
            title: p.title,
            command: p.command,
            demand: p.demand,
            native: p.native,
            outputs: p.outputs,
            output_files: p.output_files,
            hold_for_review: p.hold_for_review,
            source_sha256: digest_file(&path).map_err(storage)?,
            source_bytes: archive.metadata().map_err(storage)?.len(),
            reservation_seconds: p.reservation_seconds,
        };
        let row = serde_json::to_string(&job).map_err(|_| bad("Invalid execution job."))?;
        if row.len() > 1 << 20 {
            return Err(bad("Job definition exceeds the worker frame budget."));
        }
        let dir = self.root.join(&id);
        fs::rename(stage.path(), &dir).map_err(storage)?;
        fs::File::open(&self.root)
            .and_then(|d| d.sync_all())
            .map_err(storage)?;
        // An uncertain commit may still own the snapshot. Only remove the
        // redundant, unpublished copy after an explicit conflict result.
        let (chosen,known)=self.database.transaction(|tx|{
            let same=tx.query_row("SELECT true FROM execution_hosts WHERE name=$1 AND worker_id=$2 FOR UPDATE",params![p.host,worker_id],|r|r.get::<_,bool>(0)).optional()?;
            if same!=Some(true){return Err(conflict("The destination changed during submission.").into())}
            tx.execute("INSERT INTO execution_jobs (id,request_key,request_sha,owner_uid,host,job,phase,created_at) VALUES($1,$2,$3,$4,$5,$6::jsonb,'uploading',$7) ON CONFLICT(request_key) DO NOTHING",params![id,key,fingerprint,uid,p.host,row,now()])?;
            Ok(tx.query_row("SELECT id,request_sha FROM execution_jobs WHERE request_key=$1",[&key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?)
        }).map_err(db)?;
        if id != chosen {
            let _ = fs::remove_dir_all(&dir);
        }
        self.signal.notify_one();
        matching(chosen, known)
    }

    pub(crate) fn status(&self, id: &str, caller: &Caller) -> Result<api::Status> {
        require_local(caller)?;
        self.database
            .read(|c| {
                Ok(c.query_row(
                "SELECT id,host,phase,problem,exit_code,result_sha256,job->>'source_sha256',attempts
                 FROM execution_jobs WHERE id=$1 AND owner_uid=$2",
                params![id,caller.uid], |r| {
                    let phase: String = r.get(2)?;
                    let problem: Option<String> = r.get(3)?;
                    Ok(api::Status {
                        refusal: refusal_for(problem.as_deref(), Some(&phase)),
                        id:r.get(0)?,host:r.get(1)?,phase,problem,exit_code:r.get(4)?,
                        result_sha256:r.get(5)?,source_sha256:r.get(6)?,attempts:r.get(7)?,
                    })
                }).optional()?)
            })
            .map_err(db)?
            .ok_or_else(|| bad("Execution not found."))
    }

    pub(crate) fn commit(&self, id: &str, caller: &Caller) -> Result<api::Status> {
        require_local(caller)?;
        let changed=self.database.call(|c|Ok(c.execute("UPDATE execution_jobs SET commit_requested=true,retry_at=0 WHERE id=$1 AND owner_uid=$2 AND phase='reserved'",params![id,caller.uid])?)).map_err(db)?;
        if changed == 0 {
            return Err(conflict(
                "This execution does not have an active reservation.",
            ));
        }
        self.signal.notify_one();
        self.status(id, caller)
    }

    pub(crate) fn release(&self, p: api::Release, caller: &Caller) -> Result<api::Status> {
        require_local(caller)?;
        let changed=self.database.call(|c|Ok(c.execute(
            "UPDATE execution_jobs SET phase='release_requested', retry_at=0 WHERE id=$1 AND owner_uid=$2
                AND phase IN ('outputs_incomplete','review_pending') AND result_sha256=$3",
            params![p.id,caller.uid,p.result_sha256])?)).map_err(db)?;
        if changed == 0 {
            return Err(conflict(
                "Release requires a job held for recovery or review and its exact verified archive digest.",
            ));
        }
        self.signal.notify_one();
        self.status(&p.id, caller)
    }

    pub(crate) fn result(&self, p: api::Read, caller: &Caller) -> Result<api::ResultChunk> {
        let status = self.status(&p.id, caller)?;
        let sha256 = status
            .result_sha256
            .ok_or_else(|| conflict("Execution result is not yet verified."))?;
        let mut file =
            fs::File::open(self.root.join(&status.id).join("result.tar.gz")).map_err(storage)?;
        let total = file.metadata().map_err(storage)?.len();
        if p.offset > total {
            return Err(bad("Offset beyond result."));
        }
        file.seek(SeekFrom::Start(p.offset)).map_err(storage)?;
        let mut data = Vec::new();
        file.take(128 * 1024)
            .read_to_end(&mut data)
            .map_err(storage)?;
        Ok(api::ResultChunk {
            sha256,
            total,
            offset: p.offset,
            data: STANDARD.encode(data),
        })
    }
}

/// A helper launched under the exact registered account. Never read a repository
/// path as the privileged daemon. Explicit inputs replace the default Git list.
pub fn write_snapshot(mut inputs: Vec<String>) -> io::Result<()> {
    if rustix::process::geteuid().is_root() {
        return Err(io::Error::other("non-root account required"));
    }
    if inputs.is_empty() {
        let files = std::process::Command::new("/usr/bin/git")
            .args(["ls-files", "-z", "--cached", "--deduplicate"])
            .stderr(Stdio::null())
            .output()?;
        if !files.status.success() {
            return Err(io::Error::other("source listing failed"));
        }
        for entry in files.stdout.split(|b| *b == 0).filter(|b| !b.is_empty()) {
            let file = std::str::from_utf8(entry).map_err(io::Error::other)?;
            if Path::new(file).try_exists()? {
                inputs.push(file.into());
            }
        }
    }
    inputs.sort();
    inputs.dedup();
    if inputs.is_empty()
        || inputs.iter().any(|s| {
            !archive::valid_relative(s) || s.split('/').any(|p| p.eq_ignore_ascii_case(".git"))
        })
    {
        return Err(io::Error::other("invalid snapshot paths"));
    }
    archive::pack_to_writer(Path::new("."), &inputs, io::stdout().lock())
}

/// Transfer private evidence to a caller-owned file. Never emit log contents or
/// a partially written destination, even if a chunk is missing or corrupted.
pub async fn download(
    rpc: &impl crate::artifact_materialize::V2Call,
    id: &str,
    destination: &Path,
) -> Result<devcoordinator2_api::ResponseEnvelope> {
    use devcoordinator2_api::ResponseEnvelope;
    use serde_json::json;
    use std::io::Write;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(storage)?;
    let mut offset = 0;
    let mut expected = None;
    let invalid = || conflict("Execution result failed integrity verification.");
    loop {
        let reply = rpc
            .call("execution.result", json!({"id":id,"offset":offset}))
            .await?;
        let ResponseEnvelope::Success { data, .. } = reply else {
            return Ok(reply);
        };
        let part: api::ResultChunk = serde_json::from_value(data).map_err(|_| invalid())?;
        let fingerprint = (part.total, part.sha256);
        let bytes = STANDARD.decode(part.data).map_err(|_| invalid())?;
        if expected.as_ref().is_some_and(|x| x != &fingerprint)
            || part.offset != offset
            || bytes.is_empty()
            || bytes.len() as u64 > part.total.saturating_sub(offset)
        {
            return Err(invalid());
        }
        file.write_all(&bytes).map_err(storage)?;
        offset += bytes.len() as u64;
        if offset == part.total {
            file.as_file().sync_all().map_err(storage)?;
            if digest_file(file.path()).map_err(storage)? != fingerprint.1 {
                return Err(invalid());
            }
            file.persist_noclobber(destination)
                .map_err(|_| conflict("Choose a new, writable destination file."))?;
            return ResponseEnvelope::success(
                "execution-download",
                json!({"id":id,"sha256":fingerprint.1,"bytes":offset}),
            );
        }
        expected = Some(fingerprint);
    }
}
