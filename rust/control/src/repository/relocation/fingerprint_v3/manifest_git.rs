//! Closed Git metadata recorded as file payload by a completed source check.
//! No checkout, origin, working-directory pointer or separately registered
//! repository is adopted. The ordinary source fingerprint still visits each byte.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::UNIX_EPOCH;

use devcoordinator2_api::project::relocation::RetainedGitInputManifest as Request;

#[derive(serde::Deserialize)]
struct Manifest {
    schema_version: u32,
    component_files: BTreeMap<String, Entry>,
}
#[derive(serde::Deserialize)]
struct Entry {
    path: PathBuf,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Verified {
    administrations: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, (u64, String)>,
    history_digest: String,
    manifest_digest: String,
}

fn invalid() -> ProtocolError {
    blocked(
        "retained Git input is not the exact file-only, terminal-run payload in its original manifest",
    )
}
fn relative(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        && p.components().collect::<PathBuf>().as_os_str() == p.as_os_str()
}
fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn stamp(value: &str) -> Result<i64, ProtocolError> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(|t| t.unix_timestamp())
        .map_err(|_| invalid())
}

struct SourceCheck {
    device: u64,
    owner: (u32, u32),
    start: i64,
    finish: i64,
}
impl SourceCheck {
    fn metadata(&self, meta: &std::fs::Metadata) -> Result<(), ProtocolError> {
        let birth = meta
            .created()
            .ok()
            .and_then(|date| date.duration_since(UNIX_EPOCH).ok())
            .and_then(|duration| i64::try_from(duration.as_secs()).ok())
            .ok_or_else(invalid)?;
        if meta.dev() != self.device
            || (meta.uid(), meta.gid()) != self.owner
            || birth < self.start
            || birth > self.finish
            || (!meta.is_dir() && (!meta.is_file() || meta.nlink() != 1))
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn open(&self, p: &Path, max: u64) -> Result<Vec<u8>, ProtocolError> {
        if p.canonicalize().ok().as_deref() != Some(p) {
            return Err(invalid());
        }
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)
            .map_err(|_| invalid())?;
        let m = f.metadata().map_err(|_| invalid())?;
        self.metadata(&m)?;
        if !m.is_file() || m.len() > max {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        (&mut f)
            .take(max + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        let closing = f.metadata().map_err(|_| invalid())?;
        let current = std::fs::symlink_metadata(p).map_err(|_| invalid())?;
        if (m.dev(), m.ino()) != (current.dev(), current.ino())
            || !current.is_file()
            || bytes.len() as u64 != m.len()
            || m.ctime() != closing.ctime()
            || m.ctime_nsec() != closing.ctime_nsec()
        {
            return Err(invalid());
        }
        Ok(bytes)
    }
}

impl Verified {
    pub(super) fn capture(
        root: &Path,
        original: &Path,
        request: &Request,
        owner: (u32, u32),
        budget: &Budget,
    ) -> Result<Self, ProtocolError> {
        if !relative(&request.manifest)
            || !hash(&request.manifest_sha256)
            || request.inputs.is_empty()
            || request.inputs.len() > 32
            || request.manifest.parent().and_then(Path::file_name)
                != Some(std::ffi::OsStr::new(&request.run_id))
        {
            return Err(invalid());
        }
        let history = crate::test_state::TestRunStore
            .read_history(root)
            .map_err(|_| invalid())?;
        let mut matching = history.iter().filter(|r| r.run_id == request.run_id);
        let run = matching.next().ok_or_else(invalid)?;
        if matching.next().is_some()
            || run.status != devcoordinator2_api::results::TestStatus::Passed
            || run.exit_code != Some(0)
        {
            return Err(invalid());
        }
        let evidence = crate::test_state::TestRunStore
            .read_evidence(root)
            .map_err(|_| invalid())?;
        let mut matching = evidence.iter().filter(|e| e.run_id == request.run_id);
        let receipt = matching.next().ok_or_else(invalid)?;
        if matching.next().is_some()
            || receipt.test != run.test
            || receipt.proof != devcoordinator2_executor_protocol::ProofKind::Complete
            || receipt.status != devcoordinator2_executor_protocol::RunStatus::Passed
            || !hash(&receipt.source_digest)
            || !hash(&receipt.config_digest)
            || receipt.checks.is_empty()
            || receipt.checks.iter().any(|c| {
                c.status != devcoordinator2_executor_protocol::LeafStatus::Passed
                    || c.exit.code != Some(0)
                    || c.exit.signal.is_some()
            })
        {
            return Err(invalid());
        }
        let check = SourceCheck {
            device: std::fs::symlink_metadata(root)
                .map_err(|_| invalid())?
                .dev(),
            owner,
            start: stamp(&run.started_at)?,
            finish: stamp(run.finished_at.as_deref().ok_or_else(invalid)?)?,
        };
        if check.finish < check.start {
            return Err(invalid());
        }
        let bytes = check.open(&root.join(&request.manifest), 16 * 1024 * 1024)?;
        if lower_hex(&Sha256::digest(&bytes)) != request.manifest_sha256 {
            return Err(invalid());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if manifest.schema_version != 1 || manifest.component_files.len() > 65536 {
            return Err(invalid());
        }
        let mut administrations = BTreeSet::new();
        for input in &request.inputs {
            if !relative(input)
                || !input.starts_with(request.manifest.parent().unwrap())
                || input == request.manifest.parent().unwrap()
                || input.components().any(|c| c.as_os_str() == ".git")
            {
                return Err(invalid());
            }
            let directory = root.join(input);
            if directory.canonicalize().ok().as_deref() != Some(&directory) {
                return Err(invalid());
            }
            check.metadata(&directory.symlink_metadata().map_err(|_| invalid())?)?;
            let mut children = std::fs::read_dir(&directory).map_err(|_| invalid())?;
            if children
                .next()
                .transpose()
                .map_err(|_| invalid())?
                .map(|e| e.file_name())
                .as_deref()
                != Some(std::ffi::OsStr::new(".git"))
                || children.next().is_some()
                || !administrations.insert(input.join(".git"))
            {
                return Err(invalid());
            }
        }
        let mut files = BTreeMap::new();
        for item in manifest.component_files.values() {
            let Ok(path) = item.path.strip_prefix(original) else {
                continue;
            };
            if administrations.iter().any(|admin| path.starts_with(admin)) {
                if !relative(path)
                    || !hash(&item.sha256)
                    || files
                        .insert(path.to_owned(), (item.bytes, item.sha256.clone()))
                        .is_some()
                {
                    return Err(invalid());
                }
            }
        }
        if files.is_empty() || files.len() > 8192 {
            return Err(invalid());
        }
        let mut observed = BTreeSet::new();
        let mut directories = 0;
        for admin in &administrations {
            let banned = [
                "index",
                "commondir",
                "gitdir",
                "worktrees",
                "modules",
                "objects/info/alternates",
                "objects/info/http-alternates",
            ];
            if banned
                .iter()
                .any(|f| !crate::storage::fs::absent(&root.join(admin).join(f)).unwrap_or(false))
            {
                return Err(invalid());
            }
            let config = check.open(&root.join(admin).join("config"), 64 * 1024)?;
            let config = std::str::from_utf8(&config).map_err(|_| invalid())?;
            let mut section = String::new();
            for line in config.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if line.starts_with('[') && line.ends_with(']') {
                    section = line.to_ascii_lowercase();
                    continue;
                }
                let (key, value) = line.split_once('=').ok_or_else(invalid)?;
                let key = key.trim().to_ascii_lowercase();
                let accepted = match section.as_str() {
                    "[core]" => {
                        matches!(
                            key.as_str(),
                            "repositoryformatversion" | "filemode" | "logallrefupdates"
                        ) || key == "bare" && value.trim() == "false"
                    }
                    s if s.starts_with("[remote \"") => matches!(key.as_str(), "url" | "fetch"),
                    s if s.starts_with("[branch \"") => matches!(key.as_str(), "remote" | "merge"),
                    _ => false,
                };
                if !accepted {
                    return Err(invalid());
                }
            }
            if !files.contains_key(&admin.join("HEAD"))
                || !files.contains_key(&admin.join("config"))
            {
                return Err(invalid());
            }
            let mut pending = vec![admin.clone()];
            while let Some(dir) = pending.pop() {
                budget.check()?;
                directories += 1;
                if directories > 8192 {
                    return Err(invalid());
                }
                let full = root.join(&dir);
                let meta = std::fs::symlink_metadata(&full).map_err(|_| invalid())?;
                check.metadata(&meta)?;
                if !meta.is_dir() || full.canonicalize().ok().as_deref() != Some(&full) {
                    return Err(invalid());
                }
                for e in std::fs::read_dir(&full).map_err(|_| invalid())? {
                    let e = e.map_err(|_| invalid())?;
                    let path = dir.join(e.file_name());
                    let m = std::fs::symlink_metadata(e.path()).map_err(|_| invalid())?;
                    check.metadata(&m)?;
                    if e.file_name().to_string_lossy().ends_with(".lock") || e.file_name() == ".git"
                    {
                        return Err(invalid());
                    }
                    if m.is_dir() {
                        pending.push(path);
                        continue;
                    }
                    if !m.is_file()
                        || files.get(&path).is_none_or(|(size, _)| *size != m.len())
                        || !observed.insert(path)
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        if observed.len() != files.len() {
            return Err(invalid());
        }
        Ok(Self {
            administrations,
            files,
            history_digest: lower_hex(&Sha256::digest(
                serde_json::to_vec(&(run, receipt)).map_err(|_| invalid())?,
            )),
            manifest_digest: request.manifest_sha256.clone(),
        })
    }
    pub(super) fn directory(&self, relative: &Path) -> bool {
        self.administrations.contains(relative)
    }
    pub(super) fn expected(&self, relative: &Path) -> Option<&str> {
        self.files.get(relative).map(|pair| pair.1.as_str())
    }
    pub(super) fn bind(&self, digest: &mut Sha256) {
        digest.update(b"\0retained-file-manifest-git-input-v1\0");
        digest.update(self.history_digest.as_bytes());
        digest.update(self.manifest_digest.as_bytes());
    }
}
