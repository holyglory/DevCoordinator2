//! Complete private transfer evidence. Native identities bind retirement;
//! logical digests compare independent filesystems without trusting inodes.
use super::*;
#[cfg(target_os = "linux")]
use rustix::fs::{self as unix, AtFlags, Dir, Mode, OFlags};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(target_os = "linux")]
use std::{
    collections::BTreeMap,
    ffi::CString,
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) path: Vec<u8>,
    pub(super) identity: String,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    size: u64,
    links: u64,
    group: Option<Vec<u8>>,
    content: String,
    attributes: Vec<(Vec<u8>, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Manifest {
    pub entries: Vec<Entry>,
}

#[cfg(target_os = "linux")]
struct Budget {
    entries: u64,
    bytes: u64,
    deadline: Instant,
    contents: bool,
}

#[cfg(target_os = "linux")]
fn flags(directory: bool) -> OFlags {
    let mut flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOATIME;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    flags
}

#[cfg(target_os = "linux")]
fn open_root(path: &Path) -> Result<File, ProtocolError> {
    let root = crate::storage::fs::open_directory(path)?;
    unix::openat(&root, ".", flags(true), Mode::empty())
        .map(File::from)
        .map_err(|_| blocked("copy source cannot be opened without following links"))
}

#[cfg(target_os = "linux")]
fn names(directory: &File) -> Result<Vec<OsString>, ProtocolError> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory).map_err(|_| blocked("copy directory cannot be read"))? {
        let entry = entry.map_err(|_| blocked("copy directory changed during observation"))?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name.to_vec()));
        }
        if names.len() > 1_000_000 {
            return Err(blocked("copy evidence file-count bound exceeded"));
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(target_os = "linux")]
fn native_identity(file: &File) -> Result<String, ProtocolError> {
    let metadata = file
        .metadata()
        .map_err(|_| blocked("copy object metadata unavailable"))?;
    Ok(format!(
        "linux-handle-v1:{:x}:{:x}:{}",
        metadata.dev(),
        metadata.ino(),
        super::super::directory_handle(file)?
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn attributes(
    _: &File,
    _: Option<(&File, &std::ffi::OsStr)>,
) -> Result<Vec<(Vec<u8>, String)>, ProtocolError> {
    Err(blocked("verified copy attribute inspection requires Linux"))
}

#[cfg(target_os = "linux")]
pub(crate) fn attributes(
    file: &File,
    symlink: Option<(&File, &std::ffi::OsStr)>,
) -> Result<Vec<(Vec<u8>, String)>, ProtocolError> {
    let path = symlink
        .map(|(parent, name)| {
            let mut path = format!("/proc/self/fd/{}/", parent.as_raw_fd()).into_bytes();
            path.extend_from_slice(name.as_bytes());
            CString::new(path).map_err(|_| blocked("copy attribute path is invalid"))
        })
        .transpose()?;
    // The directory components are an already-open nofollow parent FD, and
    // l*xattr does not follow the final symlink. No untrusted intermediate path
    // component is resolved here.
    let list = |buffer: *mut libc::c_char, size: usize| unsafe {
        if let Some(path) = &path {
            libc::llistxattr(path.as_ptr(), buffer, size)
        } else {
            libc::flistxattr(file.as_raw_fd(), buffer, size)
        }
    };
    let size = list(std::ptr::null_mut(), 0);
    if size < 0 {
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::ENOTSUP)) {
            return Ok(Vec::new());
        }
        return Err(blocked(
            "complete copy ACL and extended-attribute evidence is unavailable",
        ));
    }
    if size > 1_048_576 {
        return Err(blocked("copy attribute evidence exceeds its bound"));
    }
    let mut buffer = vec![0_u8; size as usize];
    if list(buffer.as_mut_ptr().cast(), buffer.len()) != size {
        return Err(blocked("copy attributes changed during observation"));
    }
    let mut result = Vec::new();
    for name in buffer
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let key = CString::new(name).map_err(|_| blocked("copy attribute name is invalid"))?;
        let get = |buffer: *mut libc::c_void, size: usize| unsafe {
            if let Some(path) = &path {
                libc::lgetxattr(path.as_ptr(), key.as_ptr(), buffer, size)
            } else {
                libc::fgetxattr(file.as_raw_fd(), key.as_ptr(), buffer, size)
            }
        };
        let length = get(std::ptr::null_mut(), 0);
        if !(0..=1_048_576).contains(&length) {
            return Err(blocked(
                "copy attribute evidence is unavailable or oversized",
            ));
        }
        let mut bytes = vec![0_u8; length as usize];
        if get(bytes.as_mut_ptr().cast(), bytes.len()) != length {
            return Err(blocked("copy attribute changed during observation"));
        }
        result.push((name.to_vec(), hex(&Sha256::digest(&bytes))));
    }
    result.sort();
    Ok(result)
}

#[cfg(target_os = "linux")]
fn stable(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.mode() == after.mode()
        && before.uid() == after.uid()
        && before.gid() == after.gid()
        && before.len() == after.len()
        && before.nlink() == after.nlink()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

#[cfg(target_os = "linux")]
fn inspect(
    file: &File,
    relative: &Path,
    link: Option<(&File, &std::ffi::OsStr)>,
    budget: &mut Budget,
) -> Result<Entry, ProtocolError> {
    if budget.entries >= 1_000_000 || Instant::now() >= budget.deadline {
        return Err(blocked("copy evidence reached its traversal bound"));
    }
    budget.entries += 1;
    let before = file
        .metadata()
        .map_err(|_| blocked("copy metadata unavailable"))?;
    let content = if before.is_file() && budget.contents {
        let mut hash = Sha256::new();
        let mut reader = file;
        let mut buffer = [0_u8; 131_072];
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(|_| blocked("copy file cannot be read completely"))?;
            if count == 0 {
                break;
            }
            budget.bytes = budget
                .bytes
                .checked_add(count as u64)
                .ok_or_else(|| blocked("copy byte bound exceeded"))?;
            if budget.bytes > 1_099_511_627_776 || Instant::now() >= budget.deadline {
                return Err(blocked("copy evidence reached its byte or time bound"));
            }
            hash.update(&buffer[..count]);
        }
        hex(&hash.finalize())
    } else if before.is_file() {
        String::new()
    } else if before.file_type().is_symlink() {
        let (parent, name) = link.ok_or_else(|| blocked("copy symlink parent is unavailable"))?;
        let value = unix::readlinkat(parent, name, Vec::new())
            .map_err(|_| blocked("copy symlink cannot be observed"))?;
        hex(&Sha256::digest(value.to_bytes()))
    } else if before.is_dir() {
        String::new()
    } else {
        return Err(blocked(
            "copy contains a socket, FIFO, device or unsupported file kind",
        ));
    };
    let attributes = attributes(file, link)?;
    let identity = native_identity(file)?;
    if !stable(
        &before,
        &file
            .metadata()
            .map_err(|_| blocked("copy object disappeared"))?,
    ) {
        return Err(blocked(
            "copy object changed during complete evidence observation",
        ));
    }
    Ok(Entry {
        path: relative.as_os_str().as_bytes().to_vec(),
        identity,
        mode: before.mode(),
        uid: before.uid(),
        gid: before.gid(),
        modified: (before.mtime(), before.mtime_nsec()),
        size: if before.is_dir() { 0 } else { before.len() },
        links: if before.is_dir() { 0 } else { before.nlink() },
        group: None,
        content,
        attributes,
    })
}

#[cfg(target_os = "linux")]
fn walk(
    directory: &File,
    relative: &Path,
    device: u64,
    depth: usize,
    git: bool,
    entries: &mut Vec<Entry>,
    budget: &mut Budget,
) -> Result<(), ProtocolError> {
    if depth > 128 {
        return Err(blocked("copy directory depth exceeds its bound"));
    }
    let before = directory
        .metadata()
        .map_err(|_| blocked("copy directory metadata unavailable"))?;
    let listed = names(directory)?;
    entries.push(inspect(directory, relative, None, budget)?);
    for name in &listed {
        let stat = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("copy entry changed during observation"))?;
        if stat.st_dev != device {
            return Err(blocked("copy contains a different mounted filesystem"));
        }
        let kind = stat.st_mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFDIR | libc::S_IFREG | libc::S_IFLNK) {
            return Err(blocked(
                "copy contains a socket, FIFO, device or unsupported file kind",
            ));
        }
        let child = relative.join(name);
        if git && name.as_bytes().ends_with(b".lock") {
            return Err(blocked("a Git lock still uses this checkout"));
        }
        if name == ".git"
            && child != Path::new(".git")
            && !(kind == libc::S_IFREG && stat.st_size == 0)
        {
            return Err(blocked(
                "nested Git repositories require their own relocation",
            ));
        }
        let flags = if kind == libc::S_IFLNK {
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC
        } else {
            flags(kind == libc::S_IFDIR)
        };
        let file = File::from(
            unix::openat(directory, name, flags, Mode::empty())
                .map_err(|_| blocked("copy entry cannot be opened without following links"))?,
        );
        let opened = file
            .metadata()
            .map_err(|_| blocked("copy entry metadata unavailable"))?;
        if opened.dev() != stat.st_dev || opened.ino() != stat.st_ino {
            return Err(blocked("copy entry was replaced during observation"));
        }
        if opened.is_dir() {
            walk(
                &file,
                &child,
                device,
                depth + 1,
                git || child == Path::new(".git"),
                entries,
                budget,
            )?;
        } else {
            entries.push(inspect(
                &file,
                &child,
                (kind == libc::S_IFLNK).then_some((directory, name.as_os_str())),
                budget,
            )?);
        }
        let after = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("copy entry disappeared during observation"))?;
        if after.st_dev != stat.st_dev || after.st_ino != stat.st_ino {
            return Err(blocked("copy entry was replaced during observation"));
        }
    }
    if listed != names(directory)?
        || !stable(
            &before,
            &directory
                .metadata()
                .map_err(|_| blocked("copy directory disappeared"))?,
        )
    {
        return Err(blocked(
            "copy directory changed during evidence observation",
        ));
    }
    Ok(())
}

pub(super) fn observe(path: &Path) -> Result<Manifest, ProtocolError> {
    observe_with(path, true, false)
}

pub(super) fn observe_git(path: &Path) -> Result<Manifest, ProtocolError> {
    observe_with(path, true, true)
}

pub(super) fn observe_metadata(path: &Path) -> Result<Manifest, ProtocolError> {
    observe_with(path, false, false)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn synchronize(_: &Path) -> Result<(), ProtocolError> {
    Err(blocked("verified copy synchronization requires Linux"))
}

#[cfg(target_os = "linux")]
pub(super) fn synchronize(path: &Path) -> Result<(), ProtocolError> {
    fn visit(directory: &File, depth: usize, remaining: &mut u64) -> Result<(), ProtocolError> {
        if depth > 128 {
            return Err(blocked("copy synchronization depth exceeded"));
        }
        for name in names(directory)? {
            *remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| blocked("copy synchronization entry bound exceeded"))?;
            let metadata = unix::statat(directory, &name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("copy synchronization entry unavailable"))?;
            let kind = metadata.st_mode & libc::S_IFMT;
            if kind == libc::S_IFLNK {
                continue;
            }
            if kind != libc::S_IFDIR && kind != libc::S_IFREG {
                return Err(blocked(
                    "copy synchronization encountered an unsupported file",
                ));
            }
            let child = File::from(
                unix::openat(
                    directory,
                    &name,
                    flags(kind == libc::S_IFDIR),
                    Mode::empty(),
                )
                .map_err(|_| blocked("copy synchronization entry cannot be opened"))?,
            );
            let opened = child
                .metadata()
                .map_err(|_| blocked("copy synchronization identity unavailable"))?;
            if opened.dev() != metadata.st_dev || opened.ino() != metadata.st_ino {
                return Err(blocked("copy synchronization entry was replaced"));
            }
            if opened.is_dir() {
                visit(&child, depth + 1, remaining)?;
            } else {
                child
                    .sync_all()
                    .map_err(|_| blocked("verified copied file could not be synchronized"))?;
            }
        }
        directory
            .sync_all()
            .map_err(|_| blocked("verified copied directory could not be synchronized"))
    }
    visit(&open_root(path)?, 0, &mut 1_000_000)
}

#[cfg(not(target_os = "linux"))]
fn observe_with(_: &Path, _: bool, _: bool) -> Result<Manifest, ProtocolError> {
    Err(blocked("verified copy inspection requires Linux"))
}

#[cfg(target_os = "linux")]
fn observe_with(path: &Path, contents: bool, git: bool) -> Result<Manifest, ProtocolError> {
    let root = open_root(path)?;
    let device = root
        .metadata()
        .map_err(|_| blocked("copy root metadata unavailable"))?
        .dev();
    let mut entries = Vec::new();
    let mut budget = Budget {
        entries: 0,
        bytes: 0,
        deadline: Instant::now() + Duration::from_secs(1800),
        contents,
    };
    walk(
        &root,
        Path::new(""),
        device,
        0,
        git,
        &mut entries,
        &mut budget,
    )?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let mut groups = BTreeMap::<String, Vec<usize>>::new();
    for (index, entry) in entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.links > 0)
    {
        groups
            .entry(entry.identity.clone())
            .or_default()
            .push(index);
    }
    for group in groups.values() {
        let first = entries[group[0]].path.clone();
        for index in group {
            if entries[*index].links != group.len() as u64 {
                return Err(blocked(
                    "copy has an external hardlink alias; preserve it until its ownership is resolved",
                ));
            }
            if group.len() > 1 {
                entries[*index].group = Some(first.clone());
            }
        }
    }
    Ok(Manifest { entries })
}

impl Manifest {
    #[cfg(not(target_os = "linux"))]
    pub(super) fn directory_identities(
        &self,
        _: &Path,
    ) -> Result<crate::storage::lifecycle::DirectoryIdentities, ProtocolError> {
        Err(blocked("verified copy directory inspection requires Linux"))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn directory_identities(
        &self,
        root: &Path,
    ) -> Result<crate::storage::lifecycle::DirectoryIdentities, ProtocolError> {
        self.entries
            .iter()
            .filter(|entry| entry.mode & libc::S_IFMT == libc::S_IFDIR)
            .map(|entry| {
                let relative = PathBuf::from(OsString::from_vec(entry.path.clone()));
                if relative
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)))
                {
                    return Err(blocked("copy manifest directory path is invalid"));
                }
                let mut fields = entry.identity.split(':');
                if fields.next() != Some("linux-handle-v1") {
                    return Err(blocked("copy manifest native identity is invalid"));
                }
                let device = u64::from_str_radix(
                    fields
                        .next()
                        .ok_or_else(|| blocked("copy manifest device missing"))?,
                    16,
                )
                .map_err(|_| blocked("copy manifest device is invalid"))?;
                let inode = u64::from_str_radix(
                    fields
                        .next()
                        .ok_or_else(|| blocked("copy manifest inode missing"))?,
                    16,
                )
                .map_err(|_| blocked("copy manifest inode is invalid"))?;
                Ok((root.join(relative), (device, inode)))
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn objects(&self) -> Result<BTreeSet<(u64, u64)>, ProtocolError> {
        self.entries
            .iter()
            .map(|entry| {
                let mut fields = entry.identity.split(':');
                if fields.next() != Some("linux-handle-v1") {
                    return Err(blocked("copy native object proof is invalid"));
                }
                let device = u64::from_str_radix(
                    fields
                        .next()
                        .ok_or_else(|| blocked("copy native device proof missing"))?,
                    16,
                )
                .map_err(|_| blocked("copy native device proof is invalid"))?;
                let inode = u64::from_str_radix(
                    fields
                        .next()
                        .ok_or_else(|| blocked("copy native inode proof missing"))?,
                    16,
                )
                .map_err(|_| blocked("copy native inode proof is invalid"))?;
                Ok((device, inode))
            })
            .collect()
    }

    pub(super) fn digest(&self) -> Result<String, ProtocolError> {
        Ok(hex(&Sha256::digest(serde_json::to_vec(self).map_err(
            |_| blocked("copy manifest cannot be encoded"),
        )?)))
    }

    pub(super) fn logical_digest(
        &self,
        pointers: &BTreeSet<Vec<u8>>,
    ) -> Result<String, ProtocolError> {
        let parents = pointers
            .iter()
            .map(|path| {
                PathBuf::from(OsString::from_vec(path.clone()))
                    .parent()
                    .unwrap_or(Path::new(""))
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            })
            .collect::<BTreeSet<_>>();
        let mut normalized = self.clone();
        for entry in &mut normalized.entries {
            entry.identity.clear();
            if pointers.contains(&entry.path) {
                entry.content.clear();
                entry.size = 0;
                entry.modified = (0, 0);
            }
            if parents.contains(&entry.path) {
                entry.modified = (0, 0);
            }
        }
        normalized.digest()
    }
}

#[cfg(target_os = "linux")]
fn parent_below(root: &File, relative: &Path) -> Result<Option<File>, ProtocolError> {
    let mut current = root
        .try_clone()
        .map_err(|_| blocked("copy retirement root cannot be retained"))?;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(blocked("copy retirement path is invalid"));
        };
        current = match unix::openat(&current, name, flags(true), Mode::empty()) {
            Ok(file) => File::from(file),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err(blocked("copy retirement parent was replaced")),
        };
    }
    Ok(Some(current))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn retire(_: &Path, _: &Manifest) -> Result<(), ProtocolError> {
    Err(blocked("verified copy retirement requires Linux"))
}

#[cfg(target_os = "linux")]
pub(super) fn retire(path: &Path, expected: &Manifest) -> Result<(), ProtocolError> {
    let root = open_root(path)?;
    let root_identity = native_identity(&root)?;
    if expected
        .entries
        .first()
        .is_none_or(|entry| entry.path != b"" || entry.identity != root_identity)
    {
        return Err(blocked("copy retirement root is not the original source"));
    }
    let by_path = expected
        .entries
        .iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut budget = Budget {
        entries: 0,
        bytes: 0,
        deadline: Instant::now() + Duration::from_secs(1800),
        contents: true,
    };
    for entry in expected
        .entries
        .iter()
        .rev()
        .filter(|entry| !entry.path.is_empty())
    {
        let relative = PathBuf::from(OsString::from_vec(entry.path.clone()));
        let Some(parent) = parent_below(&root, relative.parent().unwrap_or(Path::new("")))? else {
            continue;
        };
        let parent_relative = relative
            .parent()
            .unwrap_or(Path::new(""))
            .as_os_str()
            .as_bytes();
        if by_path.get(parent_relative).is_none_or(|expected| {
            native_identity(&parent).ok().as_deref() != Some(expected.identity.as_str())
        }) {
            return Err(blocked("copy retirement parent identity changed"));
        }
        let name = relative
            .file_name()
            .ok_or_else(|| blocked("copy retirement entry is invalid"))?;
        let stat = match unix::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => continue,
            Err(_) => return Err(blocked("copy retirement entry cannot be verified")),
        };
        let directory = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
        let symlink = stat.st_mode & libc::S_IFMT == libc::S_IFLNK;
        if !directory && !symlink && stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(blocked(
                "copy retirement entry changed to an unsupported file kind",
            ));
        }
        let file = File::from(
            unix::openat(
                &parent,
                name,
                if symlink {
                    OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC
                } else {
                    flags(directory)
                },
                Mode::empty(),
            )
            .map_err(|_| blocked("copy retirement entry cannot be opened"))?,
        );
        if directory {
            if native_identity(&file)? != entry.identity || !names(&file)?.is_empty() {
                return Err(blocked(
                    "copy retirement directory changed or contains unplanned data",
                ));
            }
        } else {
            let mut observed = inspect(
                &file,
                &relative,
                symlink.then_some((&parent, name)),
                &mut budget,
            )?;
            // Unlinking an earlier member legitimately reduces the link count;
            // the pinned native identity still binds every remaining alias.
            observed.links = entry.links;
            observed.group = entry.group.clone();
            if observed != *entry {
                return Err(blocked(
                    "copy retirement entry changed; remaining source was preserved",
                ));
            }
        }
        unix::unlinkat(
            &parent,
            name,
            if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )
        .map_err(|_| blocked("copy source retirement was interrupted"))?;
        parent
            .sync_all()
            .map_err(|_| blocked("copy source retirement could not be synchronized"))?;
        #[cfg(test)]
        super::test_fault::after_unlink(path)?;
    }
    if !names(&root)?.is_empty() {
        return Err(blocked("copy retirement root contains unplanned data"));
    }
    Ok(())
}
