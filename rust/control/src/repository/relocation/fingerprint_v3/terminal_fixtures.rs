//! Bind the complete owned contents of explicitly named terminal test Git fixtures.
//! Native Git directories, worktree files and all non-repaired references retain their original identities.
use super::*;
use crate::test_state::{PLAN_FILE, SUMMARY_FILE, TestRunStore};
use devcoordinator2_api::results::{TestStatus, TestSummary};
use devcoordinator2_executor_protocol::{ExecutionPlan, RunStatus};
use std::collections::{BTreeMap, BTreeSet};

const SCRATCH: &str = ".devcoordinator/test/current/scratch";
fn invalid() -> ProtocolError {
    blocked("terminal Git fixture history, identity or local references are not proven")
}

#[derive(PartialEq, Eq)]
pub(super) struct Verified {
    owner: (u32, u32),
    // All keys and values are relative to the selected source. The directory identity is independently preserved by the streamed walk.
    fixtures: BTreeMap<PathBuf, Option<PathBuf>>,
}

pub(super) struct Link {
    pub(super) target: PathBuf,
    pub(super) metadata: Stat,
    pub(super) rebind: bool,
}

fn relative(value: &str) -> Result<PathBuf, ProtocolError> {
    if value.len() > 1024
        || value.split('/').count() < 2
        || value.split('/').any(|name| {
            name.is_empty()
                || name == "."
                || name == ".."
                || name == ".git"
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
    {
        return Err(invalid());
    }
    Ok(Path::new(SCRATCH).join(value))
}

impl Verified {
    pub(super) fn capture(
        source: &Path,
        owner: (u32, u32),
        set: &api::TerminalGitFixtures,
        initial: bool,
    ) -> Result<Self, ProtocolError> {
        if set.repositories.is_empty()
            || set.repositories.len() > 128
            || !safe_identifier(&set.run_id)
            || owner.0 == 0
        {
            return Err(invalid());
        }
        let store = TestRunStore;
        let current = store
            .open_current(source)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        if store.owner(&current).map_err(|_| invalid())? != owner {
            return Err(invalid());
        }
        let read = |name| super::super::terminal_ipc::read_regular(&current, name, owner);
        let summary: TestSummary =
            serde_json::from_slice(&read(SUMMARY_FILE)?).map_err(|_| invalid())?;
        let plan = ExecutionPlan::from_json(&read(PLAN_FILE)?).map_err(|_| invalid())?;
        let report = store
            .read_report(&current)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        let history = store
            .find_history(source, &set.run_id)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        let original = Path::new(&plan.worktree_root);
        if summary.run_id != set.run_id
            || plan.run_id != set.run_id
            || report.run_id != set.run_id
            || summary.status == TestStatus::Running
            || report.status == RunStatus::Running
            || (summary.status == TestStatus::Passed) != (report.status == RunStatus::Passed)
            || !original.is_absolute()
            || (initial && original != source)
            || Path::new(&plan.current_dir) != original.join(".devcoordinator/test/current")
            || Path::new(&plan.log_dir)
                != original
                    .join(".devcoordinator/test/logs/runs")
                    .join(&set.run_id)
            || summary.finished_at.is_none()
            || summary.execution_uid.unwrap_or(summary.caller_uid) != owner.0
            || history.status != summary.status
            || history.supervised_input_id != summary.supervised_input_id
            || history.test != summary.test
            || history.started_at != summary.started_at
            || history.finished_at != summary.finished_at
            || report.test != summary.test
            || plan.test != summary.test
            || report.config_digest != plan.config_digest
            || !crate::test_state::terminal_report::input_matches(&plan, &summary, &report)
            || report.source_digest != plan.source_digest
        {
            return Err(invalid());
        }
        let checks: BTreeSet<_> = plan.checks.iter().map(|c| c.name.as_str()).collect();
        let mut fixtures = BTreeMap::new();
        for item in &set.repositories {
            let path = relative(&item.path)?;
            if !item
                .path
                .split('/')
                .next()
                .is_some_and(|name| checks.contains(name))
                || fixtures
                    .insert(path, item.origin.as_deref().map(relative).transpose()?)
                    .is_some()
            {
                return Err(invalid());
            }
        }
        let second = |stamp: &str| {
            time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
                .map(|instant| instant.unix_timestamp())
                .map_err(|_| invalid())
        };
        let started = second(&summary.started_at)?;
        let finished = second(summary.finished_at.as_deref().ok_or_else(invalid)?)?;
        for (root, origin) in &fixtures {
            if let Some(target) = origin
                && (!fixtures.contains_key(target) || !root.starts_with(target) || root == target)
            {
                return Err(invalid());
            }
            let admin = source.join(root).join(".git");
            // No-follow opens through every component. Never ask Git to execute local configuration.
            let git = crate::storage::fs::open_directory(&admin)?;
            let worktree = crate::storage::fs::open_directory(&source.join(root))?;
            // These inode birth times cannot be set by restoring historical file timestamps.
            // Legacy summaries record whole seconds, so compare at that same precision.
            for fd in [&git, &worktree] {
                let stat = unix::statx(fd, "", AtFlags::EMPTY_PATH, unix::StatxFlags::BTIME)
                    .map_err(|_| invalid())?;
                if stat.stx_mask & unix::StatxFlags::BTIME.bits() == 0
                    || !(started..=finished).contains(&stat.stx_btime.tv_sec)
                {
                    return Err(invalid());
                }
            }
            let bytes = super::super::terminal_ipc::read_regular(&git, "HEAD", owner)?;
            let head = std::str::from_utf8(&bytes)
                .map_err(|_| invalid())?
                .strip_suffix('\n')
                .ok_or_else(invalid)?;
            let branch = head.strip_prefix("ref: refs/heads/").is_some_and(|v| {
                !v.is_empty()
                    && v.len() <= 255
                    && !v.contains("..")
                    && v.split('/').all(|part| {
                        !part.is_empty()
                            && !part.starts_with('.')
                            && !part.ends_with('.')
                            && !part.ends_with(".lock")
                            && part.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
                            })
                    })
            });
            let detached =
                matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit());
            if !(branch || detached) {
                return Err(invalid());
            }
            for dir in ["refs", "objects"] {
                crate::storage::fs::open_directory(&admin.join(dir))?;
            }
            for name in ["HEAD", "config"] {
                let m =
                    unix::statat(&git, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid())?;
                if FileType::from_raw_mode(m.st_mode) != FileType::RegularFile
                    || m.st_nlink != 1
                    || (m.st_uid, m.st_gid) != owner
                {
                    return Err(invalid());
                }
            }
        }
        Ok(Self { owner, fixtures })
    }

    fn root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.ancestors()
            .find(|ancestor| self.fixtures.contains_key(*ancestor))
    }
    pub(super) fn unexpected_admin(&self, path: &Path) -> bool {
        self.root(path)
            .is_some_and(|root| path != root.join(".git"))
    }
    pub(super) fn is_config(&self, path: &Path) -> bool {
        self.root(path)
            .is_some_and(|root| path == root.join(".git/config"))
    }

    pub(super) fn entry(
        &self,
        path: &Path,
        metadata: &Stat,
        kind: FileType,
    ) -> Result<bool, ProtocolError> {
        let Some(root) = self.root(path) else {
            return Ok(false);
        };
        let child = path.strip_prefix(root).map_err(|_| invalid())?;
        if metadata.st_uid != self.owner.0
            || (kind == FileType::RegularFile && metadata.st_nlink != 1)
        {
            return Err(invalid());
        }
        if child.file_name().is_some_and(|name| name == ".gitmodules") {
            return Err(invalid());
        }
        let Ok(admin) = child.strip_prefix(".git") else {
            return Ok(false);
        };
        if (metadata.st_uid, metadata.st_gid) != self.owner
            || !matches!(kind, FileType::Directory | FileType::RegularFile)
            || admin.components().any(|c| c.as_os_str() == ".git")
            || admin
                .components()
                .any(|c| c.as_os_str().as_bytes().ends_with(b".lock"))
        {
            return Err(invalid());
        }
        if admin.as_os_str().is_empty() {
            return if kind == FileType::Directory {
                Ok(true)
            } else {
                Err(invalid())
            };
        }
        if [
            "commondir",
            "gitdir",
            "worktrees",
            "modules",
            "config.worktree",
            "shallow",
            "objects/info/alternates",
            "objects/info/http-alternates",
            "info/grafts",
        ]
        .iter()
        .any(|p| admin.starts_with(p))
            || (admin.starts_with("hooks")
                && kind == FileType::RegularFile
                && !admin.as_os_str().as_bytes().ends_with(b".sample"))
        {
            return Err(invalid());
        }
        Ok(false)
    }

    /// Inodes of replacement symlinks may differ. Bind their original ownership, xattrs, relative destination and the retained target directory's inode instead.
    pub(super) fn internal_link(
        &self,
        source: &Path,
        child: &Path,
        dir: &File,
        name: &OsString,
    ) -> Result<Option<Link>, ProtocolError> {
        if self.root(child).is_none() {
            return Ok(None);
        }
        let link = unix::readlinkat(dir, name, Vec::new()).map_err(|_| invalid())?;
        let target = Path::new(std::ffi::OsStr::from_bytes(link.as_bytes()));
        if !target.is_absolute()
            || target
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(invalid());
        }
        let (bound, rebind) = match target.strip_prefix(source) {
            Ok(relative) if relative.starts_with(SCRATCH) && self.root(relative).is_some() => {
                (relative, true)
            }
            Ok(_) => return Err(invalid()),
            Err(_) => (target, false),
        };
        let fd = crate::storage::fs::open_directory(target)?;
        Ok(Some(Link {
            target: bound.to_owned(),
            metadata: unix::fstat(fd).map_err(|_| invalid())?,
            rebind,
        }))
    }

    pub(super) fn bind_config(
        &self,
        source: &Path,
        child: &Path,
        dir: &File,
        name: &OsString,
        before: &Stat,
        digest: &mut Sha256,
    ) -> Result<(), ProtocolError> {
        let root = self.root(child).ok_or_else(invalid)?;
        let expected = self.fixtures.get(root).ok_or_else(invalid)?.as_ref();
        if before.st_size < 1 || before.st_size > 65536 {
            return Err(invalid());
        }
        let mut file = open_file(dir, name, before)?;
        let attrs = super::super::copy_transfer::tree::attributes(&file, None)?;
        let mut data = Vec::new();
        (&mut file)
            .take(65537)
            .read_to_end(&mut data)
            .map_err(|_| invalid())?;
        if data.len() as i64 != before.st_size
            || !same_snapshot(before, &unix::fstat(&file).map_err(|_| invalid())?)
        {
            return Err(invalid());
        }
        let normalized = normalized_config(&data, source, expected.map(PathBuf::as_path))?;
        digest.update(b"\0terminal-fixture-git-config\0");
        digest.update(serde_json::to_vec(&attrs).map_err(|_| invalid())?);
        digest.update((normalized.len() as u64).to_be_bytes());
        digest.update(normalized);
        Ok(())
    }
}

/// The default Git init/clone grammar has no includes, external command, object store or alternative URL. Preserve exact formatting except for the verified local origin prefix.
fn normalized_config(
    bytes: &[u8],
    source: &Path,
    origin: Option<&Path>,
) -> Result<Vec<u8>, ProtocolError> {
    let raw = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let mut section = "";
    let mut keys = BTreeSet::new();
    let mut result = Vec::new();
    let mut seen_origin = false;
    for line in raw.split_inclusive('\n') {
        let text = line.trim();
        if text.is_empty() {
            result.extend_from_slice(line.as_bytes());
            continue;
        }
        if text.starts_with('[') {
            section = text
                .strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .ok_or_else(invalid)?;
            let branch = section
                .strip_prefix("branch \"")
                .and_then(|v| v.strip_suffix('"'))
                .is_some_and(|v| {
                    !v.is_empty()
                        && v.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'/'))
                });
            if !matches!(section, "core" | "user" | "remote \"origin\"") && !branch {
                return Err(invalid());
            }
        } else {
            let (key, value) = text.split_once('=').ok_or_else(invalid)?;
            let key = key.trim();
            let value = value.trim();
            if !keys.insert((section, key))
                || value.is_empty()
                || value.contains(['\\', '\0', '\r', '\"', '#', ';'])
            {
                return Err(invalid());
            }
            match (section, key) {
                ("core", "repositoryformatversion") if value == "0" => {}
                ("core", "bare") if value == "false" => {}
                ("core", "filemode" | "logallrefupdates") if matches!(value, "true" | "false") => {}
                ("user", "name" | "email") => {}
                ("remote \"origin\"", "fetch")
                    if origin.is_some() && value == "+refs/heads/*:refs/remotes/origin/*" => {}
                ("remote \"origin\"", "url") => {
                    let target = origin.ok_or_else(invalid)?;
                    if Path::new(value) != source.join(target)
                        || value.as_bytes() != source.join(target).as_os_str().as_bytes()
                    {
                        return Err(invalid());
                    }
                    let at = line.rfind(value).ok_or_else(invalid)?;
                    result.extend_from_slice(&line.as_bytes()[..at]);
                    result.extend_from_slice(target.as_os_str().as_bytes());
                    result.extend_from_slice(&line.as_bytes()[at + value.len()..]);
                    seen_origin = true;
                    continue;
                }
                (s, "remote")
                    if s.starts_with("branch ") && origin.is_some() && value == "origin" => {}
                (s, "merge")
                    if s.starts_with("branch ")
                        && origin.is_some()
                        && Some(value)
                            == s.strip_prefix("branch \"")
                                .and_then(|v| v.strip_suffix('"'))
                                .map(|v| format!("refs/heads/{v}"))
                                .as_deref() => {}
                _ => return Err(invalid()),
            }
        }
        result.extend_from_slice(line.as_bytes());
    }
    if seen_origin != origin.is_some()
        || !keys.contains(&("core", "bare"))
        || !keys.contains(&("core", "repositoryformatversion"))
    {
        return Err(invalid());
    }
    Ok(result)
}
