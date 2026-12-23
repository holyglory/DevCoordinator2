//! Installation ownership and admission notices. The upgrade lock covers the
//! open-admission preparation window. Only test-admission.lock and test-drain.json
//! govern test starts, including those from older daemons.
use super::*;
use devcoordinator2_control::test_admission::installer::{self, Observation, Report};
pub(crate) use devcoordinator2_control::test_admission::installer::{Operation, Phase};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const LOCK: &str = "installer-window.lock";
const OWNER: &str = "installer-owner.json";
const NOTICE: &str = "installer-maintenance.json";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub wait_for_idle_seconds: Option<u32>,
    pub max_drain_seconds: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    operation: Operation,
    pid: u32,
    start: u64,
    fd: i32,
    transaction_sha256: Option<String>,
    installed_commit: Option<String>,
    requested_commit: Option<String>,
}

fn read_private<T: serde::de::DeserializeOwned>(
    path: &Path,
    uid: u32,
) -> Result<Option<T>, String> {
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && meta.uid() == uid
                && meta.mode() & 0o077 == 0
                && meta.len() <= 16384 => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err("unverified installer notice".into()),
    }
    read_json_file(path)?
        .map(|v| serde_json::from_value(v).map_err(|_| "invalid installer notice".into()))
        .transpose()
}

fn write_private<T: Serialize>(path: &Path, owner: (u32, u32), data: &T) -> Result<(), String> {
    install::atomic_file(
        path,
        &serde_json::to_vec(data).map_err(|_| "cannot encode installer notice")?,
        0o600,
        Some(owner),
    )
}

fn owner_at(runtime: &Path, uid: u32) -> Option<Owner> {
    use std::os::fd::AsRawFd;
    let owner: Owner = read_private(&runtime.join(OWNER), uid).ok()??;
    for id in [
        &owner.installed_commit,
        &owner.requested_commit,
        &owner.transaction_sha256,
    ]
    .into_iter()
    .flatten()
    {
        install::validate_commit(id).ok()?;
    }
    // A pid alone can already have been reused. Require this process start,
    // the same open lock file and a held exclusive window before attribution.
    let lock = File::from(
        unix_fs::open(
            runtime.join(LOCK),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()?,
    );
    let meta = lock.metadata().ok()?;
    if owner.pid == std::process::id() && owner.fd == lock.as_raw_fd() {
        return None;
    }
    let held = std::fs::metadata(format!("/proc/{}/fd/{}", owner.pid, owner.fd)).ok()?;
    if !meta.is_file()
        || meta.uid() != uid
        || (meta.dev(), meta.ino()) != (held.dev(), held.ino())
        || process_start(owner.pid)?.parse::<u64>().ok()? != owner.start
    {
        return None;
    }
    match unix_fs::flock(&lock, FlockOperation::NonBlockingLockShared) {
        Err(rustix::io::Errno::WOULDBLOCK) => Some(owner),
        Ok(()) => {
            let _ = unix_fs::flock(&lock, FlockOperation::Unlock);
            None
        }
        Err(_) => None,
    }
}

fn conflict(
    runtime: &Path,
    uid: u32,
    installed: Option<&str>,
    requested: Option<&str>,
    owner: Option<Owner>,
) -> String {
    let installed = owner
        .as_ref()
        .and_then(|o| o.installed_commit.as_deref())
        .or(installed);
    // A runtime review plan supplies no candidate and is observation only.
    if requested.is_some() {
        installer::record(
            runtime,
            uid,
            Report {
                installed_commit: installed.map(str::to_owned),
                requested_commit: requested.map(str::to_owned),
                transaction_sha256: owner.as_ref().and_then(|o| o.transaction_sha256.clone()),
                verified_pid: owner.as_ref().map(|o| o.pid),
                observation: owner.as_ref().map_or(Observation::UnknownOwner {}, |o| {
                    Observation::Busy {
                        operation: o.operation,
                        target_commit: o.requested_commit.clone(),
                    }
                }),
            },
        );
    }
    let requested = requested.unwrap_or("unknown");
    let installed = installed.unwrap_or("unknown");
    if let Some(owner) = &owner {
        let operation = serde_json::to_value(owner.operation).unwrap_or_default();
        return format!(
            "installer conflict (installed {}, requested {requested}). {} owned by verified pid {}, target {}, transaction digest {}. Preserve the operation, wait for its result and recheck install maintenance-status. The Telegram agent decides whether to notify the owner.",
            installed,
            operation.as_str().unwrap_or("operation"),
            owner.pid,
            owner.requested_commit.as_deref().unwrap_or("unknown"),
            owner.transaction_sha256.as_deref().unwrap_or("unknown")
        );
    }
    format!(
        "installer conflict (installed {installed}, requested {requested}, owner unverified). Preserve the operation and inspect install maintenance-status and the original transaction before retrying."
    )
}

/// Fail early if another owner could make source or transaction checks
/// misleading. Claim acquisition repeats this check at the mutation boundary.
pub fn check_available(
    config: &HostCutoverConfig,
    runner: &dyn CommandRunner,
    uid: u32,
    requested: &str,
) -> Result<(), String> {
    let runtime = &config.runtime_dir;
    if let Some(owner) = owner_at(runtime, uid) {
        let prior = if owner.installed_commit.is_none() {
            install::read_and_verify_prior_manifest_owned(&config.installed_manifest, runner, uid)
                .ok()
        } else {
            None
        };
        return Err(conflict(
            runtime,
            uid,
            prior.as_ref().map(|m| m.source_commit.as_str()),
            Some(requested),
            Some(owner),
        ));
    }
    if let Some(drain) = read_json_file(&runtime.join(DRAIN_FILE))?
        && lease_is_live(&drain)
    {
        let installed =
            install::read_and_verify_prior_manifest_owned(&config.installed_manifest, runner, uid)
                .ok();
        return Err(legacy_conflict(
            runtime,
            uid,
            &drain,
            installed.as_ref().map(|m| m.source_commit.as_str()),
            Some(requested),
        ));
    }
    Ok(())
}

/// Only used for a confirmed activation after both manifests are verified.
/// Diagnostics carry exact revisions, never the underlying Git error text.
pub fn check_activation_checkout(
    config: &HostCutoverConfig,
    runner: &dyn CommandRunner,
    uid: u32,
    prior: &install::InstallManifest,
    candidate: &install::InstallManifest,
) -> Result<(), String> {
    let checkout =
        install::validate_live_checkout(Path::new(&candidate.source_root), false, runner);
    if matches!(&checkout, Ok(head) if head == &candidate.source_commit) {
        if let Err(error) = config.require_new_transaction() {
            check_available(config, runner, uid, &candidate.source_commit)?;
            if config.transaction_dir.symlink_metadata().is_ok() {
                source_conflict(
                    config,
                    uid,
                    &prior.source_commit,
                    &candidate.source_commit,
                    Observation::ExistingTransaction {},
                );
            }
            return Err(format!(
                "Installed {}, requested {}. No installer owner was verified. {error}",
                prior.source_commit, candidate.source_commit
            ));
        }
        return Ok(());
    }
    // A competing installer can have started while the manifests were read.
    check_available(config, runner, uid, &candidate.source_commit)?;
    source_conflict(
        config,
        uid,
        &prior.source_commit,
        &candidate.source_commit,
        Observation::Checkout {},
    );
    let head = checkout.map_err(|error| {
        format!(
            "Installed {}, requested {}. No installer owner was verified. Preserve local changes and the installed release. {error}",
            prior.source_commit, candidate.source_commit
        )
    })?;
    Err(format!(
        "candidate binaries do not match the current clean main checkout (installed {}, requested {}, checkout {}). No installer owner was verified. Recheck install maintenance-status and qualify the exact current commit.",
        prior.source_commit, candidate.source_commit, head
    ))
}

pub(super) fn source_conflict(
    config: &HostCutoverConfig,
    uid: u32,
    installed: &str,
    requested: &str,
    observation: Observation,
) {
    installer::record(
        &config.runtime_dir,
        uid,
        Report {
            installed_commit: Some(installed.into()),
            requested_commit: Some(requested.into()),
            transaction_sha256: matches!(observation, Observation::ExistingTransaction {})
                .then(|| transaction_digest(&config.transaction_dir)),
            verified_pid: None,
            observation,
        },
    );
}

/// Explicit unlock finishes a window even if an unrelated concurrent fork
/// inherited the open file description and has yet to exec.
pub(crate) struct MaintenanceLock(File);

impl MaintenanceLock {
    pub(crate) fn acquire(file: File) -> Result<Self, rustix::io::Errno> {
        unix_fs::flock(&file, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Self(file))
    }
}

impl Drop for MaintenanceLock {
    fn drop(&mut self) {
        let _ = unix_fs::flock(&self.0, FlockOperation::Unlock);
    }
}

pub(crate) struct Claim {
    _lock: MaintenanceLock,
    owner_path: PathBuf,
}

impl Claim {
    pub(crate) fn acquire(
        runtime: &Path,
        owner: (u32, u32),
        operation: Operation,
        transaction: Option<&Path>,
        installed: Option<&str>,
        requested: Option<&str>,
    ) -> Result<Self, String> {
        use std::os::fd::AsRawFd;
        std::fs::create_dir_all(runtime).map_err(|_| "cannot access installation runtime")?;
        let lock = File::from(
            unix_fs::open(
                runtime.join(LOCK),
                OFlags::RDWR
                    | OFlags::CLOEXEC
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CREATE,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|_| "cannot open installer window")?,
        );
        let meta = lock
            .metadata()
            .map_err(|_| "cannot inspect installer window")?;
        if !meta.is_file() || meta.uid() != owner.0 || meta.mode() & 0o077 != 0 || meta.nlink() != 1
        {
            return Err("unverified installer window".into());
        }
        let lock = MaintenanceLock::acquire(lock).map_err(|_| {
            conflict(
                runtime,
                owner.0,
                installed,
                requested,
                owner_at(runtime, owner.0),
            )
        })?;
        if let Some(drain) = read_json_file(&runtime.join(DRAIN_FILE))?
            && (lease_is_live(&drain)
                || !matches!(operation, Operation::Activation | Operation::Recovery))
        {
            return Err(legacy_conflict(
                runtime, owner.0, &drain, installed, requested,
            ));
        }
        let pid = std::process::id();
        let data = Owner {
            operation,
            pid,
            start: process_start(pid)
                .and_then(|v| v.parse().ok())
                .ok_or("installer process identity is unknown")?,
            fd: lock.0.as_raw_fd(),
            transaction_sha256: transaction.map(transaction_digest),
            installed_commit: installed.map(str::to_owned),
            requested_commit: requested.map(str::to_owned),
        };
        let owner_path = runtime.join(OWNER);
        write_private(&owner_path, owner, &data)?;
        Ok(Self {
            _lock: lock,
            owner_path,
        })
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.owner_path);
    }
}

// A legacy drain can win the race after the window is acquired. Only the
// caller's own verified window can supply its requested release here.
pub(super) fn drain_conflict(runtime: &Path, uid: u32, drain: &Value) -> String {
    let active = owner_at(runtime, uid).filter(|o| o.pid == std::process::id());
    legacy_conflict(
        runtime,
        uid,
        drain,
        active.as_ref().and_then(|o| o.installed_commit.as_deref()),
        active.as_ref().and_then(|o| o.requested_commit.as_deref()),
    )
}

fn legacy_conflict(
    runtime: &Path,
    uid: u32,
    drain: &Value,
    installed: Option<&str>,
    requested: Option<&str>,
) -> String {
    let pid = if lease_is_live(drain) {
        drain["pid"].as_u64()
    } else {
        None
    };
    if requested.is_some() {
        installer::record(
            runtime,
            uid,
            Report {
                installed_commit: installed.map(str::to_owned),
                requested_commit: requested.map(str::to_owned),
                transaction_sha256: None,
                verified_pid: pid.and_then(|pid| pid.try_into().ok()),
                observation: if pid.is_some() {
                    Observation::Drain {}
                } else {
                    Observation::StaleDrain {}
                },
            },
        );
    }
    let reason = if let Some(pid) = pid {
        format!(
            "installation or recovery is in progress. Test drain held by verified pid {pid}, transaction unknown. Preserve it and wait for its result"
        )
    } else {
        "stale or unverified test drain, owner unknown. Preserve the transaction and inspect its recovery evidence".into()
    };
    format!(
        "Installer conflict (installed {}, requested {}). {reason}. Check install maintenance-status before retrying.",
        installed.unwrap_or("unknown"),
        requested.unwrap_or("unknown")
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Notice {
    phase: Phase,
    policy: Policy,
    started_at_ms: u64,
    phase_started_at_ms: u64,
    closed_at_ms: Option<u64>,
    switch_at_ms: Option<u64>,
    reopened_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    last_verified_switch_ms: Option<u64>,
    transaction_sha256: String,
}

impl Notice {
    fn wait_deadline(&self) -> Option<u64> {
        let seconds = match self.phase {
            Phase::WaitingForIdle => self.policy.wait_for_idle_seconds,
            Phase::Draining => self.policy.max_drain_seconds,
            _ => None,
        }?;
        self.phase_started_at_ms
            .checked_add(u64::from(seconds) * 1000)
    }

    fn publish(
        &self,
        path: &Path,
        owner: (u32, u32),
        installed: Option<&str>,
        requested: Option<&str>,
    ) -> Result<(), String> {
        write_private(path, owner, self)?;
        if let Some(runtime) = path.parent() {
            installer::record(
                runtime,
                owner.0,
                Report {
                    installed_commit: installed.map(str::to_owned),
                    requested_commit: requested.map(str::to_owned),
                    transaction_sha256: Some(self.transaction_sha256.clone()),
                    verified_pid: Some(std::process::id()),
                    observation: Observation::Maintenance {
                        phase: self.phase,
                        wait_deadline_at_ms: self.wait_deadline(),
                        estimated_switch_ms: self.last_verified_switch_ms,
                        reopened_at_ms: self.reopened_at_ms,
                        active_count: read_activity_count(runtime).ok(),
                    },
                },
            );
        }
        Ok(())
    }
}

fn now_ms() -> u64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64
}

pub(super) struct Window {
    _claim: Claim,
    path: PathBuf,
    owner: (u32, u32),
    notice: Notice,
    installed: Option<String>,
    requested: String,
    since: Instant,
}

impl Window {
    pub(super) fn new(host: &HostCutover) -> Result<Self, String> {
        let config = &host.config;
        let installed = install::read_and_verify_prior_manifest_owned(
            &config.installed_manifest,
            host.runner.as_ref(),
            host.expected_owner.0,
        )
        .ok();
        let claim = Claim::acquire(
            &config.runtime_dir,
            host.expected_owner,
            Operation::Activation,
            Some(&config.transaction_dir),
            installed.as_ref().map(|m| m.source_commit.as_str()),
            Some(&host.manifest.source_commit),
        )?;
        let path = config.runtime_dir.join(NOTICE);
        let last_verified_switch_ms = read_private::<Notice>(&path, host.expected_owner.0)?
            .and_then(|old| old.last_verified_switch_ms);
        let started_at_ms = now_ms();
        let notice = Notice {
            phase: Phase::Preparing,
            policy: host.policy,
            started_at_ms,
            phase_started_at_ms: started_at_ms,
            closed_at_ms: None,
            switch_at_ms: None,
            reopened_at_ms: None,
            finished_at_ms: None,
            last_verified_switch_ms,
            transaction_sha256: transaction_digest(&config.transaction_dir),
        };
        let installed = installed.map(|m| m.source_commit);
        let requested = host.manifest.source_commit.clone();
        notice.publish(
            &path,
            host.expected_owner,
            installed.as_deref(),
            Some(&requested),
        )?;
        Ok(Self {
            _claim: claim,
            path,
            owner: host.expected_owner,
            notice,
            installed,
            requested,
            since: Instant::now(),
        })
    }

    pub(super) fn phase(&mut self, phase: Phase) -> Result<(), String> {
        let now = now_ms();
        let previous = self.notice.phase;
        match phase {
            Phase::Draining => self.notice.closed_at_ms = Some(now),
            Phase::Switching => self.notice.switch_at_ms = Some(now),
            Phase::Failed | Phase::Reopened | Phase::Recovered | Phase::Postponed => {
                self.notice.finished_at_ms = Some(now);
                if phase == Phase::Reopened && previous == Phase::Switching {
                    self.notice.last_verified_switch_ms =
                        Some(self.since.elapsed().as_millis() as u64);
                }
            }
            _ => {}
        }
        self.since = Instant::now();
        self.notice.phase = phase;
        self.notice.phase_started_at_ms = now;
        self.notice.publish(
            &self.path,
            self.owner,
            match phase {
                Phase::Reopened => Some(self.requested.as_str()),
                Phase::Failed if self.notice.switch_at_ms.is_some() => None,
                _ => self.installed.as_deref(),
            },
            Some(&self.requested),
        )
    }

    pub(super) fn deadline(&self, seconds: Option<u32>) -> Option<Instant> {
        seconds.map(|s| self.since + Duration::from_secs(u64::from(s)))
    }

    pub(super) fn reopened(mut self, success: bool) -> Result<(), String> {
        self.notice.reopened_at_ms = Some(now_ms());
        let phase = if success {
            Phase::Reopened
        } else if self.notice.phase == Phase::Postponed {
            Phase::Postponed
        } else {
            Phase::Failed
        };
        self.phase(phase)
    }
}

fn transaction_digest(transaction: &Path) -> String {
    install::hex(&Sha256::digest(transaction.as_os_str().as_encoded_bytes()))
}

pub(super) fn recovered(
    config: &RecoveryConfig,
    owner: (u32, u32),
    candidate: &str,
) -> Result<(), String> {
    let path = config.runtime_dir.join(NOTICE);
    let transaction = transaction_digest(&config.transaction_dir);
    let now = now_ms();
    if let Some(mut n) = read_private::<Notice>(&path, owner.0)?
        && n.transaction_sha256 == transaction
    {
        n.phase = Phase::Recovered;
        n.phase_started_at_ms = now;
        n.finished_at_ms = Some(now);
        n.reopened_at_ms = Some(now);
        write_private(&path, owner, &n)?;
    }
    // Older and interrupted activations need not have a matching Notice.
    // Report the completed recovery without adopting another window's facts.
    installer::record(
        &config.runtime_dir,
        owner.0,
        Report {
            installed_commit: None,
            requested_commit: Some(candidate.to_owned()),
            transaction_sha256: Some(transaction),
            verified_pid: Some(std::process::id()),
            observation: Observation::Maintenance {
                phase: Phase::Recovered,
                wait_deadline_at_ms: None,
                estimated_switch_ms: None,
                reopened_at_ms: Some(now),
                active_count: read_activity_count(&config.runtime_dir).ok(),
            },
        },
    );
    Ok(())
}

/// A read-only observation. No admission lock, ownership claim, service command
/// or lease cleanup is permitted here.
pub fn status(
    config: &HostCutoverConfig,
    candidate: Option<&Path>,
    runner: &dyn CommandRunner,
    uid: u32,
) -> Result<Value, String> {
    let runtime = &config.runtime_dir;
    let installed =
        install::read_and_verify_prior_manifest_owned(&config.installed_manifest, runner, uid)
            .ok()
            .map(|m| m.source_commit);
    let requested = candidate
        .map(|path| read_and_verify_manifest_owned(path, runner, uid).map(|m| m.source_commit))
        .transpose()?;
    let owner = owner_at(runtime, uid);
    let notice = read_private::<Notice>(&runtime.join(NOTICE), uid)?;
    if let Some(n) = &notice {
        install::validate_commit(&n.transaction_sha256)
            .map_err(|_| "invalid maintenance transaction digest")?;
    }
    let drain = read_json_file(&runtime.join(DRAIN_FILE))?;
    let draining = drain.as_ref().is_some_and(lease_is_live);
    let activity = devcoordinator2_control::test_admission::read_activity(runtime)
        .map_err(|_| "cannot read test activity")?;
    let count = activity.as_ref().map(|a| a.active.len());
    let active = activity
        .as_ref()
        .and_then(|a| a.active_tests())
        .map(|jobs| {
            jobs.into_iter()
                .filter_map(|j| {
                    (j.run_id.len() <= 128
                        && j.run_id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                    .then_some(j.run_id)
                })
                .take(100)
                .collect::<Vec<_>>()
        });
    let now = now_ms();
    let interrupted = (owner.is_none() && runtime.join(OWNER).symlink_metadata().is_ok())
        || notice.as_ref().is_some_and(|n| {
            n.finished_at_ms.is_none()
                && owner.as_ref().is_none_or(|o| {
                    o.operation != Operation::Activation
                        || o.transaction_sha256.as_ref() != Some(&n.transaction_sha256)
                })
        });
    let advice = if owner.is_some() || draining {
        "Wait for the responsible installer. Preserve accepted work and pending deliveries."
    } else if drain.is_some() || interrupted {
        "Owner unverified. Inspect the original transaction and recovery evidence before retrying."
    } else if installed.is_none() {
        "The installed release could not be verified. Inspect its protected manifest and active process before maintenance."
    } else if count == Some(0) {
        "No active tests observed. Check pending deliveries and notify owners before activation. Admission is checked again under lock."
    } else {
        "Keep admission open while preparing. Check running jobs and pending deliveries before scheduling activation."
    };
    let deadline = notice
        .as_ref()
        .filter(|_| !interrupted)
        .and_then(Notice::wait_deadline);
    let prior = notice.as_ref().and_then(|n| n.last_verified_switch_ms);
    let estimate = notice
        .as_ref()
        .filter(|n| !interrupted && n.phase == Phase::Switching)
        .and_then(|n| n.switch_at_ms?.checked_add(prior?));
    let drain_elapsed = notice.as_ref().filter(|_| !interrupted).and_then(|n| {
        let closed = n.closed_at_ms?;
        Some(
            n.switch_at_ms
                .or(n.reopened_at_ms)
                .unwrap_or(now)
                .saturating_sub(closed),
        )
    });
    Ok(serde_json::json!({
        "observed_at_ms":now,"installed_commit":installed,"requested_commit":requested,
        "owner":owner.as_ref().map(|o|serde_json::json!({
            "operation":o.operation,"pid":o.pid,"transaction_sha256":o.transaction_sha256,
            "installed_commit":o.installed_commit,"requested_commit":o.requested_commit,
        })),
        "test_admission_closed":draining,"stale_drain":drain.is_some() && !draining,
        "verified_drain_pid":drain.as_ref().filter(|_|draining).and_then(|d|d["pid"].as_u64()),
        "active_count":count,"active_run_ids":active,"active_ids_complete":count.is_some() && count==active.as_ref().map(Vec::len),
        "maintenance":notice,"interrupted":interrupted,
        "drain_elapsed_ms":drain_elapsed,"wait_deadline_at_ms":deadline,
        "estimate_basis":prior.map(|_|"last_verified_switch"),
        "estimated_switch_ms":prior,
        "estimated_reopening_at_ms":estimate.filter(|at|*at>now),
        "estimate_exceeded":estimate.is_some_and(|at|at<=now),
        "estimated_job_completion_at_ms":Value::Null,
        "next_action":advice,"notification_decision":"telegram_agent"
    }))
}
