//! Build the v2 source identity from the index and the exact working bytes.
//! Git's stat cache, index hints and text filters can all hide real edits.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use sha1::{Digest as _, Sha1};
use sha2::{Digest, Sha256};

use super::{
    COPY_BLOCK_BYTES, lower_hex, open_directory_at, open_directory_path, validate_relative,
};
use crate::ExecutorError;

const MAX_GIT_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
struct IndexEntry<'a> {
    mode: &'a str,
    object: &'a str,
}

pub fn source_digest(worktree_root: &Path) -> Result<String, ExecutorError> {
    let root = worktree_root
        .canonicalize()
        .map_err(|error| ExecutorError::new(format!("cannot resolve worktree root: {error}")))?;
    let directory = open_directory_path(&root, "worktree root")?;
    let index = git_output(&root, &["ls-files", "--stage", "-z"])?;
    let untracked = git_output(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let paths = inventory(&root, &index, &untracked)?;

    let mut digest = Sha256::new();
    digest.update(b"devcoordinator2-source-v2\0index\0");
    digest.update(&index);
    digest.update(b"\0");
    let mut block = vec![0_u8; COPY_BLOCK_BYTES];
    for (relative, entry) in paths {
        if relative == ".devcoordinator" || relative.starts_with(".devcoordinator/") {
            continue;
        }
        validate_relative(relative)?;
        hash_source_path(&directory, relative, entry, &mut digest, &mut block).map_err(
            |error| ExecutorError::new(format!("cannot hash source path {relative:?}: {error}")),
        )?;
    }
    Ok(lower_hex(&digest.finalize()))
}

fn records(bytes: &[u8]) -> Result<impl Iterator<Item = &str>, ExecutorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ExecutorError::new("repository contains a non-UTF-8 source path"))?;
    Ok(text.split_terminator('\0'))
}

// A conflict has several stages but just one working path. Like an untracked
// file, it has no stage-zero blob that could stand in for the working bytes.
fn inventory<'a>(
    root: &Path,
    index: &'a [u8],
    untracked: &'a [u8],
) -> Result<BTreeMap<&'a str, Option<IndexEntry<'a>>>, ExecutorError> {
    let mut paths = BTreeMap::new();
    let mut has_gitlinks = false;
    for row in records(index)? {
        let invalid = || ExecutorError::new("invalid Git index entry");
        let (header, path) = row.split_once('\t').ok_or_else(invalid)?;
        let mut fields = header.split(' ');
        let mode = fields.next().ok_or_else(invalid)?;
        let object = fields.next().ok_or_else(invalid)?;
        let stage = fields.next().ok_or_else(invalid)?;
        if !matches!(object.len(), 40 | 64) || fields.next().is_some() {
            return Err(invalid());
        }
        has_gitlinks |= mode == "160000" && stage == "0";
        paths.insert(path, (stage == "0").then_some(IndexEntry { mode, object }));
    }
    if has_gitlinks {
        // Only Git decides whether a submodule checkout is dirty. A gitlink
        // names a commit, so there is no working blob to compare with it.
        let changed = git_output(root, &["diff-files", "--name-only", "--no-ext-diff", "-z"])?;
        let changed: BTreeSet<_> = records(&changed)?.collect();
        paths.retain(|path, entry| {
            !matches!(entry, Some(IndexEntry { mode: "160000", .. })) || changed.contains(path)
        });
    }
    for path in records(untracked)? {
        if paths.insert(path, None).is_some() {
            return Err(ExecutorError::new(
                "repository source inventory contains duplicate paths",
            ));
        }
    }
    Ok(paths)
}

fn git_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/git");
    command
        .arg("-C")
        .arg(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.directory")
        .env("GIT_CONFIG_VALUE_0", "*");
    command
}

fn git_output(root: &Path, args: &[&str]) -> Result<Vec<u8>, ExecutorError> {
    let output = git_command(root)
        .args(args)
        .output()
        .map_err(|error| ExecutorError::new(format!("cannot inventory source: {error}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(ExecutorError::new(format!(
            "cannot inventory source: {}",
            bounded(&detail, 512)
        )));
    }
    if output.stdout.len() > MAX_GIT_OUTPUT_BYTES {
        return Err(ExecutorError::new(
            "repository source inventory exceeds 16 MiB",
        ));
    }
    Ok(output.stdout)
}

// Walk each validated parent without following links. Repeat the walk from
// the root after reading so a replaced parent cannot hide a changed path.
fn source_entry<'a>(
    root: &File,
    relative: &'a str,
) -> Result<(Option<File>, &'a str, Stat), Errno> {
    let mut parts = relative.trim_end_matches('/').split('/');
    let name = parts.next_back().ok_or(Errno::INVAL)?;
    let mut parent = None;
    for part in parts {
        parent = Some(open_directory_at(parent.as_ref().unwrap_or(root), part)?);
    }
    let stat = fs::statat(
        parent.as_ref().unwrap_or(root),
        name,
        AtFlags::SYMLINK_NOFOLLOW,
    )?;
    Ok((parent, name, stat))
}

fn hash_source_path(
    root: &File,
    relative: &str,
    entry: Option<IndexEntry<'_>>,
    digest: &mut Sha256,
    block: &mut [u8],
) -> io::Result<()> {
    // Tentatively append the existing v2 dirty record. Discard it when the
    // raw blob matches, without reopening the file for a second read.
    let mut dirty = digest.clone();
    dirty.update(relative.as_bytes());
    dirty.update(b"\0");
    let (parent, name, before) = match source_entry(root, relative) {
        Ok(item) => item,
        // A replaced parent makes the indexed descendant absent in this tree.
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
            dirty.update(b"missing\0");
            *digest = dirty;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let parent = parent.as_ref().unwrap_or(root);
    let check = |now: &Stat| {
        if now.st_dev != before.st_dev
            || now.st_ino != before.st_ino
            || now.st_mode != before.st_mode
            || now.st_size != before.st_size
            || now.st_mtime != before.st_mtime
            || now.st_mtime_nsec != before.st_mtime_nsec
            || now.st_ctime != before.st_ctime
            || now.st_ctime_nsec != before.st_ctime_nsec
        {
            return Err(io::Error::other("source changed while hashing"));
        }
        Ok(())
    };
    dirty.update(format!("{:o}\0", before.st_mode & 0o7777));
    let kind = FileType::from_raw_mode(before.st_mode);
    let matches = if kind == FileType::Symlink {
        let target = fs::readlinkat(parent, name, Vec::new())?;
        dirty.update(b"symlink\0");
        let matches = hash_bytes(
            target.as_bytes(),
            target.as_bytes().len() as u64,
            entry.filter(|item| item.mode == "120000"),
            &mut dirty,
            block,
        )?;
        dirty.update(b"\0");
        matches
    } else if kind == FileType::Directory {
        dirty.update(b"gitlink\0");
        false
    } else if kind == FileType::RegularFile {
        // Git records the owner's execute bit. Group bits can reflect an ACL mask.
        let mode = if before.st_mode & 0o100 != 0 {
            "100755"
        } else {
            "100644"
        };
        let file = File::from(fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        check(&fs::fstat(&file)?)?;
        let matches = hash_bytes(
            &file,
            before
                .st_size
                .try_into()
                .map_err(|_| io::Error::other("invalid source size"))?,
            entry.filter(|item| item.mode == mode),
            &mut dirty,
            block,
        )?;
        check(&fs::fstat(&file)?)?;
        matches
    } else {
        return Err(io::Error::other("not a regular file"));
    };
    check(&source_entry(root, relative)?.2)?;
    if !matches {
        *digest = dirty;
    }
    Ok(())
}

fn hash_bytes(
    mut source: impl Read,
    mut remaining: u64,
    entry: Option<IndexEntry<'_>>,
    dirty: &mut Sha256,
    block: &mut [u8],
) -> io::Result<bool> {
    enum Blob {
        Sha1(Sha1),
        Sha256(Sha256),
    }
    let mut blob = entry.map(|item| {
        let header = format!("blob {remaining}\0");
        if item.object.len() == 40 {
            Blob::Sha1(Sha1::new().chain_update(header))
        } else {
            Blob::Sha256(Sha256::new().chain_update(header))
        }
    });
    // Retain the last block until comparison. Most clean files fit in one
    // block and therefore need only the Git hash.
    let last = loop {
        let size = remaining.min(block.len() as u64) as usize;
        let bytes = &mut block[..size];
        source.read_exact(bytes)?;
        match &mut blob {
            Some(Blob::Sha1(hash)) => hash.update(&*bytes),
            Some(Blob::Sha256(hash)) => hash.update(&*bytes),
            None => (),
        }
        remaining -= size as u64;
        if remaining == 0 {
            break bytes;
        }
        dirty.update(bytes);
    };
    let matches = match blob {
        Some(Blob::Sha1(hash)) => Some(lower_hex(&hash.finalize())),
        Some(Blob::Sha256(hash)) => Some(lower_hex(&hash.finalize())),
        None => None,
    };
    if matches.is_some() && matches.as_deref() == entry.map(|item| item.object) {
        return Ok(true);
    }
    dirty.update(last);
    Ok(false)
}

fn bounded(value: &str, maximum: usize) -> String {
    value.chars().take(maximum).collect()
}
