//! Private, best-effort handoff from the installer to the agent. A switch can
//! stop the daemon between observations. Keep both histories independently so
//! a later phase cannot overwrite the reason another operation was refused.
//! Neither admission nor installer ownership depends on these files.
use super::{RuntimeDirectory, atomic_write_json, random_hex};
use rustix::fs::{self, FlockOperation, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub(crate) const CHANNELS: [&str; 2] = ["installer.conflict", "installer.maintenance"];
const FILES: [&str; 2] = ["installer-conflict.json", "installer-phase.json"];
const MAX_BYTES: u64 = 16 * 1024;
const MAX_ENTRIES: usize = 16;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Activation,
    Recovery,
    EdgeRepair,
    TlsRenewal,
    RuntimeReview,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preparing,
    WaitingForIdle,
    Draining,
    Switching,
    Postponed,
    Failed,
    Reopened,
    Recovered,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observation {
    Busy {
        operation: Operation,
        target_commit: Option<String>,
    },
    // Empty structs reject extra fields on internally tagged input.
    UnknownOwner {},
    Drain {},
    StaleDrain {},
    ExistingTransaction {},
    Checkout {},
    Gateway {},
    Maintenance {
        phase: Phase,
        wait_deadline_at_ms: Option<u64>,
        estimated_switch_ms: Option<u64>,
        reopened_at_ms: Option<u64>,
        active_count: Option<usize>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub installed_commit: Option<String>,
    pub requested_commit: Option<String>,
    pub transaction_sha256: Option<String>,
    pub verified_pid: Option<u32>,
    pub observation: Observation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) observed_at_ms: u64,
    pub(crate) report: Report,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    schema: u8,
    boot: String,
    entries: Vec<Entry>,
}

fn hexadecimal(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Report {
    fn channel(&self) -> usize {
        usize::from(matches!(self.observation, Observation::Maintenance { .. }))
    }

    fn valid(&self) -> bool {
        let commit = |id: &String| matches!(id.len(), 40 | 64) && hexadecimal(id);
        let verified = self.verified_pid.is_some_and(|p| p > 0);
        self.installed_commit.as_ref().is_none_or(commit)
            && self.requested_commit.as_ref().is_none_or(commit)
            && self
                .transaction_sha256
                .as_deref()
                .is_none_or(|d| d.len() == 64 && hexadecimal(d))
            && match &self.observation {
                Observation::Busy { target_commit, .. } => {
                    verified && target_commit.as_ref().is_none_or(commit)
                }
                Observation::Maintenance {
                    phase,
                    wait_deadline_at_ms,
                    reopened_at_ms,
                    ..
                } => {
                    verified
                        && self.transaction_sha256.is_some()
                        && (wait_deadline_at_ms.is_none()
                            || matches!(phase, Phase::WaitingForIdle | Phase::Draining))
                        && (!matches!(phase, Phase::Recovered | Phase::Reopened)
                            || reopened_at_ms.is_some())
                        && (*phase != Phase::Reopened
                            || (self.requested_commit.is_some()
                                && self.installed_commit == self.requested_commit))
                }
                Observation::Drain {} => verified,
                _ => self.verified_pid.is_none(),
            }
    }
}

fn directory(path: &Path, uid: u32) -> Option<RuntimeDirectory> {
    let dir = RuntimeDirectory::open(path, false).ok()?;
    let meta = dir.descriptor.metadata().ok()?;
    (meta.uid() == uid && meta.mode() & 0o022 == 0).then_some(dir)
}

fn load(dir: &RuntimeDirectory, uid: u32, channel: usize, create: bool) -> Option<History> {
    let file = match fs::openat(
        &dir.descriptor,
        FILES[channel],
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => Some(File::from(fd)),
        Err(rustix::io::Errno::NOENT) if create => None,
        Err(_) => return None,
    };
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let empty = || History {
        schema: 1,
        boot: boot.trim().into(),
        entries: vec![],
    };
    let Some(file) = file else {
        return Some(empty());
    };
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
        || metadata.len() > MAX_BYTES
    {
        return None;
    }
    let mut bytes = vec![];
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != metadata.len() {
        return None;
    }
    let history: History = serde_json::from_slice(&bytes).ok()?;
    if history.schema != 1
        || history.entries.len() > MAX_ENTRIES
        || !history.entries.iter().all(|e| {
            e.id.len() == 32
                && hexadecimal(&e.id)
                && e.report.channel() == channel
                && e.report.valid()
        })
    {
        return None;
    }
    Some(if history.boot == boot.trim() {
        history
    } else {
        empty()
    })
}

pub(crate) fn read(runtime: &Path, uid: u32, channel: usize) -> Option<Vec<Entry>> {
    Some(load(&directory(runtime, uid)?, uid, channel, false)?.entries)
}

/// A refusal or a successful activation must keep its original result even
/// when the observer is unavailable. Never wait for another writer or a bot.
pub fn record(runtime: &Path, uid: u32, report: Report) {
    let Some(dir) = directory(runtime, uid) else {
        return;
    };
    // Phase writers already own the installation window. Only refusals
    // compete with one another, independently of the two admission locks.
    let channel = report.channel();
    if !report.valid()
        || (channel == 0
            && fs::flock(&dir.descriptor, FlockOperation::NonBlockingLockExclusive).is_err())
    {
        return;
    }
    let Some(mut history) = load(&dir, uid, channel, true) else {
        return;
    };
    let observed_at_ms =
        (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    if history
        .entries
        .iter()
        .rev()
        .take(if channel == 0 { MAX_ENTRIES } else { 1 })
        .any(|entry| {
            entry.report == report && observed_at_ms.abs_diff(entry.observed_at_ms) < 60_000
        })
    {
        return;
    }
    if history.entries.len() == MAX_ENTRIES {
        history.entries.remove(0);
    }
    let Ok(id) = random_hex(16) else { return };
    history.entries.push(Entry {
        id,
        observed_at_ms,
        report,
    });
    let Ok(document) = serde_json::to_value(&history) else {
        return;
    };
    if document.to_string().len() < MAX_BYTES as usize {
        let _ = atomic_write_json(&dir, FILES[channel], &document, 0o600);
    }
}

#[cfg(test)]
#[test]
fn private_history_is_bounded_and_rejects_replaced_or_unverified_reports() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path();
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o700)).unwrap();
    let uid = rustix::process::geteuid().as_raw();
    let path = runtime.join(FILES[0]);
    let publish = |i| {
        record(
            runtime,
            uid,
            Report {
                installed_commit: None,
                requested_commit: Some(format!("{i:040x}")),
                transaction_sha256: None,
                verified_pid: None,
                observation: Observation::UnknownOwner {},
            },
        )
    };
    for i in 0..MAX_ENTRIES + 3 {
        publish(i);
    }
    let entries = read(runtime, uid, 0).unwrap();
    assert_eq!(entries.len(), MAX_ENTRIES);
    assert_eq!(
        entries[0].report.requested_commit,
        Some(format!("{:040x}", 3))
    );
    let original = fs::read(&path).unwrap();
    assert!((original.len() as u64) < MAX_BYTES);
    assert!(read(runtime, uid.wrapping_add(1), 0).is_none());
    let mut invalid: serde_json::Value = serde_json::from_slice(&original).unwrap();
    invalid["boot"] = serde_json::json!("old-boot");
    fs::write(&path, invalid.to_string()).unwrap();
    assert!(read(runtime, uid, 0).unwrap().is_empty());
    for bad in ["/private/fixture", "not-a-commit"] {
        let mut invalid: serde_json::Value = serde_json::from_slice(&original).unwrap();
        invalid["entries"][0]["report"]["requested_commit"] = serde_json::json!(bad);
        fs::write(&path, invalid.to_string()).unwrap();
        assert!(read(runtime, uid, 0).is_none());
    }
    let mut invalid: serde_json::Value = serde_json::from_slice(&original).unwrap();
    invalid["entries"][0]["report"]["observation"]["log"] = serde_json::json!("/private/log");
    fs::write(&path, invalid.to_string()).unwrap();
    assert!(read(runtime, uid, 0).is_none());
    fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
    assert!(read(runtime, uid, 0).is_none());
    fs::write(&path, &original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read(runtime, uid, 0).is_none());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let protected = runtime.join("preserve");
    fs::hard_link(&path, &protected).unwrap();
    assert!(read(runtime, uid, 0).is_none());
    fs::remove_file(&path).unwrap();
    symlink(&protected, &path).unwrap();
    publish(20);
    assert!(read(runtime, uid, 0).is_none());
    assert!(path.is_symlink());
    assert_eq!(fs::read(&protected).unwrap(), original);
}
