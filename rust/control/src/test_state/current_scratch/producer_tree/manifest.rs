//! All traversal uses pinned directory descriptors. Source symlinks are inspected as bytes.
use super::*;
use rustix::fs::{Dir, StatxFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Component, PathBuf};

const MAX_ENTRIES: usize = 40_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

pub(super) struct Scope {
    roots: [PathBuf; 2],
    mount: u64,
    device: u64,
    owner: u32,
    cutoff_ms: u64,
    pytest: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Entry {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    size: i64,
    mtime_ns: String,
    ctime_ns: String,
    content: String,
}
impl Entry {
    fn new(st: &Stat, content: String, root: bool) -> Self {
        Self {
            dev: st.st_dev,
            ino: st.st_ino,
            mode: st.st_mode,
            uid: st.st_uid,
            gid: st.st_gid,
            nlink: st.st_nlink,
            size: st.st_size,
            mtime_ns: (i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec))
                .to_string(),
            // Moving the selected top directory between its two pinned parents advances its ctime.
            ctime_ns: if root {
                String::new()
            } else {
                (i128::from(st.st_ctime) * 1_000_000_000 + i128::from(st.st_ctime_nsec)).to_string()
            },
            content,
        }
    }
    fn kind(&self) -> FileType {
        FileType::from_raw_mode(self.mode)
    }
}
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Manifest {
    entries: BTreeMap<String, Entry>,
    pub(super) bytes: u64,
}
fn changed() -> TestStateError {
    TestStateError::Invalid("reviewed scratch tree changed or contains an unsupported entry".into())
}
fn mount_id(parent: &File, name: &str) -> Result<u64, TestStateError> {
    let s = unix_fs::statx(parent, name, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)
        .map_err(|e| errno("inspect scratch mount", e))?;
    if s.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(changed());
    }
    Ok(s.stx_mnt_id)
}
fn names(dir: &File) -> Result<Vec<String>, TestStateError> {
    let mut list = Vec::new();
    for entry in Dir::read_from(dir).map_err(|e| errno("walk reviewed scratch", e))? {
        let entry = entry.map_err(|e| errno("inspect reviewed scratch entry", e))?;
        let name = entry.file_name().to_str().map_err(|_| changed())?;
        if name == "." || name == ".." {
            continue;
        }
        if name.chars().any(char::is_control)
            || matches!(
                name,
                ".git" | ".svn" | ".hg" | ".ssh" | ".gnupg" | ".env" | ".npmrc" | ".devcoordinator"
            )
            || crate::storage::fs::protected_metadata_name(std::ffi::OsStr::new(name))
            || name.starts_with(".env.")
            || list.len() >= MAX_ENTRIES
        {
            return Err(changed());
        }
        list.push(name.to_owned())
    }
    Ok(list)
}
fn file_digest(parent: &File, name: &str, st: &Stat) -> Result<String, TestStateError> {
    let fd = unix_fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|e| errno("open reviewed scratch output", e))?;
    let file = File::from(fd);
    if stat_key(&unix_fs::fstat(&file).map_err(|e| errno("inspect opened output", e))?)
        != stat_key(st)
    {
        return Err(changed());
    }
    let mut hash = Sha256::new();
    let mut stream = (&file).take(st.st_size as u64 + 1);
    let mut buffer = [0; 32 * 1024];
    let mut count = 0_u64;
    loop {
        let n = stream
            .read(&mut buffer)
            .map_err(|e| filesystem("measure reviewed scratch content", e))?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        count += n as u64;
    }
    if count != st.st_size as u64
        || stat_key(&unix_fs::fstat(&file).map_err(|e| errno("recheck scratch content", e))?)
            != stat_key(st)
    {
        return Err(changed());
    }
    Ok(crate::storage::hex(&hash.finalize()))
}
impl Scope {
    pub(super) fn new(
        review: &Assessment,
        request: &RetireAgedCurrentScratch,
        owner: u32,
        cutoff_ms: u64,
        scratch: &File,
    ) -> Result<Self, TestStateError> {
        let roots = [&review.origin, &request.path].map(|r| {
            Path::new(r)
                .join(".devcoordinator/test/current/scratch")
                .join(&review.name)
        });
        Ok(Self {
            roots,
            mount: mount_id(scratch, ".")?,
            device: review.device,
            owner,
            cutoff_ms,
            pytest: review.name.starts_with("pytest-of-"),
        })
    }
    pub(super) fn scan(&self, dir: &File) -> Result<Manifest, TestStateError> {
        let mut seal = Manifest {
            entries: BTreeMap::new(),
            bytes: 0,
        };
        if mount_id(dir, ".")? != self.mount {
            return Err(changed());
        }
        let root = stat(dir, ".")?;
        seal.entries
            .insert(String::new(), Entry::new(&root, String::new(), true));
        self.walk(dir, "", 0, &mut seal)?;
        let mut links = HashMap::<u64, u64>::new();
        for entry in seal
            .entries
            .values()
            .filter(|e| e.kind() == FileType::RegularFile)
        {
            *links.entry(entry.ino).or_default() += 1
        }
        for (path, entry) in &seal.entries {
            if entry.kind() == FileType::RegularFile && links[&entry.ino] != entry.nlink {
                return Err(changed());
            }
            if entry.kind() == FileType::Symlink && !self.link_in_tree(path, &entry.content, &seal)
            {
                return Err(changed());
            }
        }
        let top = seal
            .entries
            .iter()
            .filter(|(p, _)| !p.is_empty() && !p.contains('/'));
        if self.pytest {
            if !seal.entries.contains_key("pytest-current")
                || !top
                    .clone()
                    .any(|(p, e)| p != "pytest-current" && e.kind() == FileType::Directory)
            {
                return Err(changed());
            }
            for (p, e) in top {
                if !(p == "pytest-current" && e.kind() == FileType::Symlink
                    || e.kind() == FileType::Directory
                        && p.strip_prefix("pytest-").is_some_and(|s| {
                            !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
                        }))
                {
                    return Err(changed());
                }
            }
        } else if top.into_iter().any(|(p, e)| {
            !matches!(p.as_str(), "jobs" | "submissions") || e.kind() != FileType::Directory
        }) {
            return Err(changed());
        }
        Ok(seal)
    }
    fn walk(
        &self,
        dir: &File,
        prefix: &str,
        depth: usize,
        seal: &mut Manifest,
    ) -> Result<(), TestStateError> {
        if depth > 64 {
            return Err(changed());
        }
        for name in names(dir)? {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let st = stat(dir, &name)?;
            if path.len() > 4096
                || seal.entries.len() >= MAX_ENTRIES
                || st.st_uid != self.owner
                || st.st_dev != self.device
                || mount_id(dir, &name)? != self.mount
            {
                return Err(changed());
            }
            let kind = FileType::from_raw_mode(st.st_mode);
            if kind != FileType::Directory
                && !nanos(st.st_mtime, st.st_mtime_nsec)
                    .is_some_and(|v| v / 1_000_000 < self.cutoff_ms)
            {
                return Err(changed());
            }
            let content = match kind {
                FileType::Directory => String::new(),
                FileType::RegularFile => {
                    seal.bytes = seal
                        .bytes
                        .checked_add(u64::try_from(st.st_size).map_err(|_| changed())?)
                        .filter(|n| *n <= MAX_BYTES)
                        .ok_or_else(changed)?;
                    file_digest(dir, &name, &st)?
                }
                FileType::Symlink if st.st_nlink == 1 => {
                    unix_fs::readlinkat(dir, name.as_str(), Vec::new())
                        .map_err(|e| errno("read sealed scratch link", e))?
                        .into_string()
                        .map_err(|_| changed())?
                }
                _ => return Err(changed()),
            };
            seal.entries
                .insert(path.clone(), Entry::new(&st, content, false));
            if kind == FileType::Directory {
                let child = open_child(dir, &name)?.ok_or_else(changed)?;
                if directory_key(&child)? != (st.st_dev, st.st_ino, self.owner) {
                    return Err(changed());
                }
                self.walk(&child, &path, depth + 1, seal)?;
            }
            if stat_key(&st) != stat_key(&stat(dir, &name)?) {
                return Err(changed());
            }
        }
        Ok(())
    }
    fn link_in_tree(&self, path: &str, raw: &str, seal: &Manifest) -> bool {
        let link = Path::new(raw);
        let mut at = PathBuf::new();
        let target = if link.is_absolute() {
            let Some(t) = self.roots.iter().find_map(|r| link.strip_prefix(r).ok()) else {
                return false;
            };
            t
        } else {
            at = Path::new(path).parent().unwrap_or(Path::new("")).to_owned();
            link
        };
        for component in target.components() {
            // Reject traversal through another link, including a link followed by '..'.
            if !at
                .to_str()
                .and_then(|p| seal.entries.get(p))
                .is_some_and(|e| e.kind() == FileType::Directory)
            {
                return false;
            }
            match component {
                Component::Normal(c) => at.push(c),
                Component::CurDir => {}
                Component::ParentDir if at.pop() => {}
                _ => return false,
            }
        }
        at.to_str()
            .and_then(|p| seal.entries.get(p))
            .is_some_and(|e| matches!(e.kind(), FileType::Directory | FileType::RegularFile))
    }
}
impl Manifest {
    pub(super) fn digest(&self) -> String {
        let mut hash = Sha256::new();
        // Ordered UTF-8 paths, one compact JSON [path, metadata] record followed by LF.
        for record in &self.entries {
            hash.update(serde_json::to_vec(&record).expect("scratch entry serializes"));
            hash.update(b"\n")
        }
        crate::storage::hex(&hash.finalize())
    }
    pub(super) fn remove(&self, dir: &File) -> Result<(), TestStateError> {
        let mut unlinked = HashMap::<u64, u64>::new();
        self.remove_children(dir, "", &mut unlinked)?;
        Ok(())
    }
    fn remove_children(
        &self,
        dir: &File,
        prefix: &str,
        unlinked: &mut HashMap<u64, u64>,
    ) -> Result<(), TestStateError> {
        let selected = names(dir)?;
        // A missing entry is also a custody change. Test the direct children before unlinking.
        let parent_prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let expected_count = self
            .entries
            .range(parent_prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&parent_prefix))
            .filter(|(path, _)| {
                let name = &path[parent_prefix.len()..];
                !name.is_empty() && !name.contains('/')
            })
            .count();
        if selected.len() != expected_count
            || selected
                .iter()
                .any(|name| !self.entries.contains_key(&format!("{parent_prefix}{name}")))
        {
            return Err(changed());
        }
        for name in selected {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let expected = self.entries.get(&path).ok_or_else(changed)?;
            let st = stat(dir, &name)?;
            let kind = expected.kind();
            if (st.st_dev, st.st_ino, st.st_mode, st.st_uid, st.st_gid)
                != (
                    expected.dev,
                    expected.ino,
                    expected.mode,
                    expected.uid,
                    expected.gid,
                )
            {
                return Err(changed());
            }
            if kind == FileType::Directory {
                let child = open_child(dir, &name)?.ok_or_else(changed)?;
                if directory_key(&child)? != (st.st_dev, st.st_ino, st.st_uid) {
                    return Err(changed());
                }
                self.remove_children(&child, &path, unlinked)?;
                if stat(dir, &name)?.st_ino != expected.ino {
                    return Err(changed());
                }
                unix_fs::unlinkat(dir, name.as_str(), AtFlags::REMOVEDIR)
                    .map_err(|e| errno("retire sealed scratch directory", e))?;
            } else {
                let mut actual = Entry::new(
                    &st,
                    match kind {
                        FileType::RegularFile => file_digest(dir, &name, &st)?,
                        FileType::Symlink => unix_fs::readlinkat(dir, name.as_str(), Vec::new())
                            .map_err(|e| errno("recheck sealed scratch link", e))?
                            .into_string()
                            .map_err(|_| changed())?,
                        _ => return Err(changed()),
                    },
                    false,
                );
                let prior = unlinked.get(&expected.ino).copied().unwrap_or(0);
                if prior > 0 {
                    actual.nlink = actual.nlink.checked_add(prior).ok_or_else(changed)?;
                    actual.ctime_ns.clone_from(&expected.ctime_ns)
                }
                if &actual != expected {
                    return Err(changed());
                }
                unix_fs::unlinkat(dir, name.as_str(), AtFlags::empty())
                    .map_err(|e| errno("retire sealed scratch entry", e))?;
                *unlinked.entry(expected.ino).or_default() += 1;
            }
        }
        Ok(())
    }
}
