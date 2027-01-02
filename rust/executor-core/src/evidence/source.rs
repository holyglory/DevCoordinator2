//! Build the v2 source identity from the index and the exact working bytes.
//! Git's stat cache, index hints and text filters can all hide real edits.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, mpsc};
use std::thread;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use rustix::process::{Resource, getrlimit};
use sha1::{Digest as _, Sha1};
use sha2::{Digest, Sha256};

use super::{
    COPY_BLOCK_BYTES, lower_hex, open_directory_at, open_directory_path, validate_relative,
};
use crate::ExecutorError;

const MAX_GIT_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SOURCE_READERS: usize = 4;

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

    hash_paths(&directory, paths, &mut digest)?;
    Ok(lower_hex(&digest.finalize()))
}

fn hash_paths(
    directory: &File,
    mut paths: BTreeMap<&str, Option<IndexEntry<'_>>>,
    digest: &mut Sha256,
) -> Result<(), ExecutorError> {
    paths.retain(|path, _| *path != ".devcoordinator" && !path.starts_with(".devcoordinator/"));
    for relative in paths.keys() {
        validate_relative(relative)?;
    }
    // Each reader takes the next path in order, discarding matching blobs.
    // Send only dirty records, with no queue of open files behind each one.
    let readers = thread::available_parallelism()
        .map_or(1, |n| n.get().min(MAX_SOURCE_READERS))
        .min(paths.len());
    let paths = &Mutex::new(Some(paths.into_iter()));
    let scan = || {
        let mut block = vec![0_u8; COPY_BLOCK_BYTES];
        std::iter::from_fn(|| paths.lock().unwrap().as_mut()?.next()).filter_map(
            move |(relative, entry)| {
                let result = read_source_path(directory, relative, entry, &mut block);
                if result.is_err() {
                    // Finish earlier paths but do not start new work after a refusal.
                    paths.lock().unwrap().take();
                }
                result.transpose().map(|record| (relative, record))
            },
        )
    };
    let mut block = vec![0_u8; COPY_BLOCK_BYTES];
    let mut append = |(relative, result): (&str, io::Result<SourceRecord>)| {
        result
            .and_then(|record| record.append(directory, relative, digest, &mut block))
            .map_err(|error| {
                ExecutorError::new(format!("cannot hash source path {relative:?}: {error}"))
            })
    };
    thread::scope(|scope| {
        let mut streams = Vec::new();
        // Each stream can hold a dirty file while its reader walks another
        // path. Use the serial path for small descriptor budgets.
        if readers > 1 && getrlimit(Resource::Nofile).current.is_none_or(|n| n >= 32) {
            for _ in 0..readers {
                let (send, receive) = mpsc::sync_channel(0);
                let worker = move || {
                    for record in scan() {
                        if send.send(record).is_err() {
                            break;
                        }
                    }
                };
                if thread::Builder::new().spawn_scoped(scope, worker).is_err() {
                    break;
                }
                streams.push(receive.into_iter().peekable());
            }
        }
        if streams.is_empty() {
            return scan().try_for_each(append);
        }
        // Every stream is already sorted. Merge their heads to preserve the
        // exact v2 order regardless of file size or worker completion order.
        while let Some((_, stream)) = streams
            .iter_mut()
            .filter_map(|stream| {
                let relative = stream.peek()?.0;
                Some((relative, stream))
            })
            .min_by_key(|(relative, _)| *relative)
        {
            append(stream.next().unwrap())?;
        }
        Ok(())
    })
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

fn check(before: &Stat, now: &Stat) -> io::Result<()> {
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
}

enum SourceRecord {
    Missing,
    Changed(Stat, Contents),
}

enum Contents {
    Gitlink,
    Symlink(std::ffi::CString),
    Regular(File),
}

impl SourceRecord {
    fn append(
        self,
        root: &File,
        relative: &str,
        digest: &mut Sha256,
        block: &mut [u8],
    ) -> io::Result<()> {
        digest.update(relative.as_bytes());
        digest.update(b"\0");
        let (before, contents) = match self {
            Self::Missing => {
                digest.update(b"missing\0");
                return Ok(());
            }
            Self::Changed(before, contents) => (before, contents),
        };
        digest.update(format!("{:o}\0", before.st_mode & 0o7777));
        match contents {
            Contents::Gitlink => digest.update(b"gitlink\0"),
            Contents::Symlink(target) => {
                digest.update(b"symlink\0");
                digest.update(target.as_bytes());
                digest.update(b"\0");
            }
            Contents::Regular(file) => {
                // Read a nonmatching blob again on the same descriptor, with
                // the original identity spanning both passes and the wait.
                check(&before, &fs::fstat(&file)?)?;
                read_blocks(&file, file_size(&before)?, block, |bytes| {
                    digest.update(bytes)
                })?;
                check(&before, &fs::fstat(&file)?)?;
            }
        }
        check(&before, &source_entry(root, relative)?.2)
    }
}

fn file_size(before: &Stat) -> io::Result<u64> {
    before
        .st_size
        .try_into()
        .map_err(|_| io::Error::other("invalid source size"))
}

fn read_source_path(
    root: &File,
    relative: &str,
    entry: Option<IndexEntry<'_>>,
    block: &mut [u8],
) -> io::Result<Option<SourceRecord>> {
    let (parent, name, before) = match source_entry(root, relative) {
        Ok(item) => item,
        // A replaced parent makes the indexed descendant absent in this tree.
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(Some(SourceRecord::Missing)),
        Err(error) => return Err(error.into()),
    };
    let parent = parent.as_ref().unwrap_or(root);
    let kind = FileType::from_raw_mode(before.st_mode);
    let contents = if kind == FileType::Symlink {
        let target = fs::readlinkat(parent, name, Vec::new())?;
        if let Some(item) = entry.filter(|item| item.mode == "120000")
            && matches_blob(
                target.as_bytes(),
                target.as_bytes().len() as u64,
                item,
                block,
            )?
        {
            None
        } else {
            Some(Contents::Symlink(target))
        }
    } else if kind == FileType::Directory {
        Some(Contents::Gitlink)
    } else if kind == FileType::RegularFile {
        // Git records the owner's execute bit. Group bits can reflect an ACL mask.
        let mode = if before.st_mode & 0o100 != 0 {
            "100755"
        } else {
            "100644"
        };
        let mut file = File::from(fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        check(&before, &fs::fstat(&file)?)?;
        if let Some(item) = entry.filter(|item| item.mode == mode) {
            let matches = matches_blob(&file, file_size(&before)?, item, block)?;
            check(&before, &fs::fstat(&file)?)?;
            if matches {
                None
            } else {
                file.rewind()?;
                Some(Contents::Regular(file))
            }
        } else {
            Some(Contents::Regular(file))
        }
    } else {
        return Err(io::Error::other("not a regular file"));
    };
    check(&before, &source_entry(root, relative)?.2)?;
    Ok(contents.map(|value| SourceRecord::Changed(before, value)))
}

fn matches_blob(
    source: impl Read,
    size: u64,
    entry: IndexEntry<'_>,
    block: &mut [u8],
) -> io::Result<bool> {
    let header = format!("blob {size}\0");
    let actual = if entry.object.len() == 40 {
        let mut hash = Sha1::new().chain_update(header);
        read_blocks(source, size, block, |bytes| hash.update(bytes))?;
        lower_hex(&hash.finalize())
    } else {
        let mut hash = Sha256::new().chain_update(header);
        read_blocks(source, size, block, |bytes| hash.update(bytes))?;
        lower_hex(&hash.finalize())
    };
    Ok(actual == entry.object)
}

fn read_blocks(
    mut source: impl Read,
    mut remaining: u64,
    block: &mut [u8],
    mut update: impl FnMut(&[u8]),
) -> io::Result<()> {
    while remaining > 0 {
        let size = remaining.min(block.len() as u64) as usize;
        let bytes = &mut block[..size];
        source.read_exact(bytes)?;
        update(bytes);
        remaining -= size as u64;
    }
    Ok(())
}

fn bounded(value: &str, maximum: usize) -> String {
    value.chars().take(maximum).collect()
}
