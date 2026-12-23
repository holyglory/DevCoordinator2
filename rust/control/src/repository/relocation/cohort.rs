//! Explicit same-device owner/module/member closure. Module working trees
//! remain distinct from their private Git administration at every boundary.
use super::*;

mod accounting;
mod admission;
mod artifacts;
mod native;
mod observation;
mod proof;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DiscoveredModule {
    pub worktree_relative: PathBuf,
    pub common_relative: PathBuf,
    pub membership_porcelain: Vec<u8>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(super) struct Repair {
    pub base: PathBuf,
    pub expected: PathBuf,
    pub gitfile: bool,
}

#[cfg(target_os = "linux")]
pub(super) struct HashInputs {
    pub owner: PathBuf,
    pub external: Vec<PathBuf>,
    pub repairs: std::collections::BTreeMap<PathBuf, Repair>,
}

#[derive(Clone)]
pub(crate) struct ProjectModule {
    pub common: PathBuf,
    canonical: PathBuf,
    repository_id: String,
    members: Vec<(String, PathBuf, Directory, Directory)>,
    source: Directory,
    common_identity: Directory,
}

const MAX_MEMBERS: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Directory {
    identity: String,
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    attributes: Vec<(Vec<u8>, String)>,
}

impl Directory {
    fn capture(path: &Path) -> Result<Self, ProtocolError> {
        if path.canonicalize().ok().as_deref() != Some(path) {
            return Err(blocked(&format!(
                "module cohort requires exact physical directories without aliases: {}",
                path.display()
            )));
        }
        let directory = crate::storage::fs::open_directory(path)?;
        let metadata = directory
            .metadata()
            .map_err(|_| blocked("module directory identity is unavailable"))?;
        Ok(Self {
            identity: open_directory_identity(&directory, &metadata)?,
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            attributes: copy_transfer::tree::attributes(&directory, None)?,
        })
    }

    fn unchanged(&self, path: &Path) -> Result<(), ProtocolError> {
        if *self != Self::capture(path)? {
            return Err(blocked(
                "module cohort directory or parent was replaced or changed",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Location {
    Original,
    Moved,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Endpoint {
    old: PathBuf,
    new: PathBuf,
    source: Directory,
    old_parent: Directory,
    new_parent: Directory,
    contained: bool,
}

impl Endpoint {
    fn external(old: PathBuf, new: PathBuf) -> Result<Self, ProtocolError> {
        validate_absolute_path(&old).map_err(|_| inventory_error())?;
        validate_absolute_path(&new).map_err(|_| inventory_error())?;
        if old == new
            || old.starts_with(&new)
            || new.starts_with(&old)
            || !crate::storage::fs::absent(&new)?
        {
            return Err(blocked(
                "module cohort endpoints overlap or the destination already exists",
            ));
        }
        let source = Directory::capture(&old)?;
        let old_parent = Directory::capture(old.parent().ok_or_else(inventory_error)?)?;
        let new_parent = Directory::capture(new.parent().ok_or_else(inventory_error)?)?;
        if source.device != old_parent.device || source.device != new_parent.device {
            return Err(blocked(
                "module cohort supports only physical same-device renames",
            ));
        }
        Ok(Self {
            old,
            new,
            source,
            old_parent,
            new_parent,
            contained: false,
        })
    }

    fn contained(old: PathBuf, new: PathBuf) -> Result<Self, ProtocolError> {
        let source = Directory::capture(&old)?;
        let parent = Directory::capture(old.parent().ok_or_else(inventory_error)?)?;
        if source.device != parent.device || !crate::storage::fs::absent(&new)? {
            return Err(blocked(
                "contained module crosses a filesystem or destination boundary",
            ));
        }
        Ok(Self {
            old,
            new,
            source,
            old_parent: parent.clone(),
            new_parent: parent,
            contained: true,
        })
    }

    fn location(&self) -> Result<Location, ProtocolError> {
        let old_absent = crate::storage::fs::absent(&self.old)?;
        let new_absent = crate::storage::fs::absent(&self.new)?;
        let old_parent = self.old.parent().ok_or_else(inventory_error)?;
        let new_parent = self.new.parent().ok_or_else(inventory_error)?;
        // A contained module's parents move with its owning checkout. Every
        // external endpoint instead retains both original prepared parents.
        if !self.contained {
            self.old_parent.unchanged(old_parent)?;
            self.new_parent.unchanged(new_parent)?;
        }
        match (old_absent, new_absent) {
            (false, true) => {
                self.source.unchanged(&self.old)?;
                self.old_parent.unchanged(old_parent)?;
                Ok(Location::Original)
            }
            (true, false) => {
                self.source.unchanged(&self.new)?;
                self.new_parent.unchanged(new_parent)?;
                Ok(Location::Moved)
            }
            _ => Err(blocked(
                "module cohort endpoint is reused, duplicated or absent; preserve every captured location",
            )),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Membership {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
    pub bare: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Member {
    membership: Membership,
    private_relative: PathBuf,
    private: Directory,
    endpoint: Option<Endpoint>,
    binding: Option<Binding>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Binding {
    repository_id: String,
    checkout_id: String,
    native_worktree_id: Option<String>,
    prior_revision: Option<u64>,
    prior_record_sha256: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Module {
    source_relative: PathBuf,
    common_relative: PathBuf,
    source: Directory,
    common: Directory,
    members: Vec<Member>,
    repository_id: Option<String>,
    source_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Plan {
    schema: u32,
    owner: Endpoint,
    modules: Vec<Module>,
    artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Artifact {
    id: String,
    revision: u64,
    record_sha256: String,
    old: PathBuf,
    new: PathBuf,
    directory: Directory,
    associations: Vec<(String, u64, String, String)>,
    #[serde(default)]
    stale_identity: bool,
}

fn inventory_error() -> ProtocolError {
    blocked("external module membership inventory is incomplete or ambiguous")
}

fn normalized(base: &Path, value: &Path) -> Result<PathBuf, ProtocolError> {
    use std::path::Component;
    let mut result = if value.is_absolute() {
        PathBuf::from("/")
    } else {
        base.to_owned()
    };
    if !result.is_absolute() {
        return Err(inventory_error());
    }
    for component in value.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => result.push(name),
            Component::ParentDir if result.parent().is_some() && result.pop() => {}
            _ => return Err(blocked("module Git pointer escapes its physical root")),
        }
    }
    Ok(result)
}

#[cfg(not(target_os = "linux"))]
fn control_file(_: &std::fs::File, _: &Path) -> Result<Vec<u8>, ProtocolError> {
    Err(blocked("module control file inspection requires Linux"))
}

#[cfg(target_os = "linux")]
fn control_file(directory: &std::fs::File, relative: &Path) -> Result<Vec<u8>, ProtocolError> {
    use rustix::fs::{self as unix, Mode, OFlags};
    let mut file = std::fs::File::from(
        unix::openat2(
            directory,
            relative,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            unix::ResolveFlags::BENEATH
                | unix::ResolveFlags::NO_SYMLINKS
                | unix::ResolveFlags::NO_XDEV,
        )
        .map_err(|_| blocked("module control file is unavailable without aliases or mounts"))?,
    );
    let before = file.metadata().map_err(|_| inventory_error())?;
    if !before.is_file() || before.len() > 4096 || before.nlink() != 1 {
        return Err(blocked(
            "module control file is not a bounded unaliased regular file",
        ));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| inventory_error())?;
    let after = file.metadata().map_err(|_| inventory_error())?;
    let snapshot = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.mode(),
            m.uid(),
            m.gid(),
            m.nlink(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if snapshot(&before) != snapshot(&after) || bytes.len() as u64 != before.len() {
        return Err(blocked(
            "module control file changed during native observation",
        ));
    }
    Ok(bytes)
}

fn pointer(
    directory: &std::fs::File,
    file: &Path,
    base: &Path,
    gitfile: bool,
) -> Result<PathBuf, ProtocolError> {
    let bytes = control_file(directory, file)?;
    let value = if gitfile {
        bytes
            .strip_prefix(b"gitdir: ")
            .ok_or_else(inventory_error)?
    } else {
        &bytes
    };
    let value = value.strip_suffix(b"\n").unwrap_or(value);
    if value.is_empty() || value.iter().any(|byte| matches!(byte, 0 | b'\n' | b'\r')) {
        return Err(inventory_error());
    }
    let value = std::str::from_utf8(value).map_err(|_| inventory_error())?;
    normalized(base, Path::new(value))
}

pub(super) fn memberships(bytes: &[u8]) -> Result<Vec<Membership>, ProtocolError> {
    if bytes.len() > 4 * 1024 * 1024 || !bytes.ends_with(b"\0\0") {
        return Err(inventory_error());
    }
    let mut result = Vec::new();
    let mut current: Option<Membership> = None;
    let mut fields = std::collections::BTreeSet::new();
    let mut paths = std::collections::BTreeSet::new();
    for field in bytes.split(|byte| *byte == 0) {
        if field.is_empty() {
            if let Some(row) = current.take() {
                if result.len() >= MAX_MEMBERS
                    || !paths.insert(row.path.clone())
                    || (row.detached && row.branch.is_some())
                    || (row.bare && (row.head.is_some() || row.branch.is_some()))
                {
                    return Err(inventory_error());
                }
                result.push(row);
                fields.clear();
            }
            continue;
        }
        if let Some(path) = field.strip_prefix(b"worktree ") {
            if current.is_some() {
                return Err(inventory_error());
            }
            let path = std::str::from_utf8(path).map_err(|_| inventory_error())?;
            validate_absolute_path(Path::new(path)).map_err(|_| inventory_error())?;
            if path.len() > 4096
                || path.as_bytes().contains(&b'\n')
                || path.as_bytes().contains(&b'\r')
            {
                return Err(inventory_error());
            }
            current = Some(Membership {
                path: PathBuf::from(path),
                head: None,
                branch: None,
                detached: false,
                locked: false,
                prunable: false,
                bare: false,
            });
            continue;
        }
        let row = current.as_mut().ok_or_else(inventory_error)?;
        let name = field.split(|byte| *byte == b' ').next().unwrap_or_default();
        if !fields.insert(name.to_vec()) {
            return Err(inventory_error());
        }
        match name {
            b"HEAD" => {
                let value = field.strip_prefix(b"HEAD ").ok_or_else(inventory_error)?;
                if !matches!(value.len(), 40 | 64) || !value.iter().all(u8::is_ascii_hexdigit) {
                    return Err(inventory_error());
                }
                if value.iter().any(|byte| *byte != b'0') {
                    row.head = Some(
                        std::str::from_utf8(value)
                            .map_err(|_| inventory_error())?
                            .to_owned(),
                    );
                }
            }
            b"branch" => {
                let value = field
                    .strip_prefix(b"branch refs/heads/")
                    .ok_or_else(inventory_error)?;
                if value.is_empty() || value.len() > 1024 {
                    return Err(inventory_error());
                }
                row.branch = Some(
                    std::str::from_utf8(value)
                        .map_err(|_| inventory_error())?
                        .to_owned(),
                );
            }
            b"detached" if field == b"detached" => row.detached = true,
            b"bare" if field == b"bare" => row.bare = true,
            b"locked" => row.locked = true,
            b"prunable" => row.prunable = true,
            _ => return Err(inventory_error()),
        }
    }
    if result.is_empty() || current.is_some() {
        return Err(inventory_error());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_inventory_requires_complete_unique_records_and_retains_no_freeform_reasons() {
        let first = format!(
            "worktree /fixture/module-admin\0HEAD {}\0detached\0\0",
            "a".repeat(40)
        );
        let second = format!(
            "worktree /fixture/historical\0HEAD {}\0branch refs/heads/retained\0prunable fixture-reason-not-for-metadata\0\0",
            "b".repeat(40)
        );
        let valid = format!("{first}{second}");
        let parsed = memberships(valid.as_bytes()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[1].prunable);
        assert!(
            !serde_json::to_string(&parsed)
                .unwrap()
                .contains("fixture-reason")
        );
        for invalid in [
            valid.trim_end_matches('\0').to_owned(),
            format!("{first}{first}"),
            format!(
                "worktree /fixture/member\0HEAD {}\0HEAD {}\0\0",
                "a".repeat(40),
                "b".repeat(40)
            ),
            "worktree /fixture/member\0branch refs/heads/main\0detached\0\0".into(),
            format!(
                "worktree /fixture/member\0bare\0HEAD {}\0\0",
                "a".repeat(40)
            ),
            "worktree /fixture/member\0unknown native value\0\0".into(),
            "worktree relative/member\0detached\0\0".into(),
            (0..=MAX_MEMBERS)
                .map(|index| format!("worktree /fixture/member-{index}\0detached\0\0"))
                .collect(),
        ] {
            let error = memberships(invalid.as_bytes()).unwrap_err();
            assert_eq!(error.code, ErrorCode::ConfigurationConflict);
            assert!(error.detail.is_empty());
        }
    }
}
