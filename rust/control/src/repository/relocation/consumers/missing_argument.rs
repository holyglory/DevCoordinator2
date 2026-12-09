//! Prove a failed pathname lookup stays absent across both sides of a rename.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{FileType, Mode, OFlags, fstat, fstatfs, openat, readlinkat};
use rustix::io::Errno;
use sha2::{Digest, Sha256};

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|c| c.as_os_str().to_owned())
        .collect()
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    let stat = std::fs::metadata(path).ok()?;
    Some((stat.dev(), stat.ino()))
}

/// Walk the kernel lookup order, including parents *after* symlinks. Pin the
/// link itself while reading its payload. The receipt exposes only a digest.
pub(super) fn prove(path: &Path, old: &Path, new: &Path) -> Option<String> {
    if !matches!(std::fs::metadata(path), Err(error) if error.raw_os_error() == Some(libc::ENOENT))
    {
        return None;
    }
    let mut pending = components(path);
    if pending.pop_front()?.as_os_str() != "/" {
        return None;
    }
    let endpoints = [identity(old), identity(new)];
    let parents = [
        (identity(old.parent()?)?, old.file_name()?),
        (identity(new.parent()?)?, new.file_name()?),
    ];
    let root = rustix::fs::open("/", OFlags::PATH | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let mut directories = vec![root];
    let mut location = Path::new("/").to_owned();
    let mut proof = Sha256::new();
    let mut links = 0;
    for _ in 0..1024 {
        let name = pending.pop_front()?;
        let component = Path::new(&name).components().next()?;
        if component == Component::CurDir {
            continue;
        }
        if component == Component::ParentDir {
            if directories.len() > 1 {
                directories.pop();
                location.pop();
            }
            continue;
        }
        let parent = directories.last()?;
        let candidate = location.join(&name);
        if candidate.starts_with(old) || candidate.starts_with(new) {
            return None;
        }
        let bytes = candidate.as_os_str().as_bytes();
        proof.update(bytes.len().to_le_bytes());
        proof.update(bytes);
        let fd = match openat(
            parent,
            &name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                let parent = fstat(parent).ok()?;
                if old.starts_with(&candidate)
                    || new.starts_with(&candidate)
                    || parents.iter().any(|(identity, leaf)| {
                        *identity == (parent.st_dev, parent.st_ino) && *leaf == name
                    })
                {
                    return None;
                }
                return Some(super::lower_hex(&proof.finalize()));
            }
            Err(_) => return None,
        };
        let stat = fstat(&fd).ok()?;
        if endpoints.contains(&Some((stat.st_dev, stat.st_ino))) {
            return None;
        }
        proof.update(stat.st_uid.to_le_bytes());
        proof.update(stat.st_gid.to_le_bytes());
        proof.update(stat.st_dev.to_le_bytes());
        proof.update(stat.st_ino.to_le_bytes());
        proof.update(stat.st_mode.to_le_bytes());
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                directories.push(fd);
                location = candidate;
            }
            FileType::Symlink => {
                links += 1;
                // procfs magic links may refer to a file description which is
                // no longer reachable through its displayed path.
                if links > 40 || fstatfs(&fd).ok()?.f_type == libc::PROC_SUPER_MAGIC {
                    return None;
                }
                let target = OsString::from_vec(readlinkat(&fd, "", Vec::new()).ok()?.into_bytes());
                let target = Path::new(&target);
                let mut next = components(target);
                if target.is_absolute() {
                    directories.truncate(1);
                    location = Path::new("/").to_owned();
                    next.pop_front();
                }
                next.append(&mut pending);
                pending = next;
            }
            _ => return None,
        }
    }
    None
}
