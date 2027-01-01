//! Directory-fd traversal shared by measurement, revalidation and removal.
use super::{Measurement, TreeScope};
use crate::storage::checkout_sources::{SourceFile, SourceScope};
use crate::storage::{blocked, unavailable};
use devcoordinator2_api::ProtocolError;
use rustix::fs::{self as unix, AtFlags, Dir, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const MAX_ENTRIES: usize = 1_000_000;
const MAX_DEPTH: usize = 128;

impl TreeScope {
    fn check_entry_count(self, entries: usize) -> Result<(), ProtocolError> {
        let limit = match self {
            Self::Ordinary => MAX_ENTRIES,
            // A single compiler target can contain several generations of
            // incremental objects. Charge each name, including every hard link.
            Self::ManagedBuild => 4_000_000,
        };
        if entries > limit {
            return Err(blocked("directory_entry_limit"));
        }
        Ok(())
    }
}

#[path = "fs_hardlinks_linux.rs"]
mod hardlinks;
pub(crate) use hardlinks::{measure_closed_links, remove_generated_tree};

/// uv puts an empty .git file in its source-distribution cache to stop Git discovery.
/// Verify the cache tag and the enclosing directory through open directory handles.
fn uv_git_sentinel(directory: &File, name: &std::ffi::OsStr, stat: &unix::Stat) -> bool {
    if !super::inert_empty_git_marker(name, stat.st_mode, stat.st_size as u64) {
        return false;
    }
    let Ok(path) = std::fs::read_link(format!("/proc/self/fd/{}", directory.as_raw_fd())) else {
        return false;
    };
    let Some(dirname) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(version) = dirname.strip_prefix("sdists-v") else {
        return false;
    };
    if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let Ok(cache) = unix::openat(directory, "..", flags | OFlags::DIRECTORY, Mode::empty()) else {
        return false;
    };
    let (Ok(child), Ok(current)) = (
        unix::statat(&cache, dirname, AtFlags::SYMLINK_NOFOLLOW),
        directory.metadata(),
    ) else {
        return false;
    };
    if (child.st_dev, child.st_ino) != (current.dev(), current.ino()) {
        return false;
    }
    let Ok(tag) = unix::openat(
        &cache,
        "CACHEDIR.TAG",
        flags | OFlags::NONBLOCK,
        Mode::empty(),
    ) else {
        return false;
    };
    let mut tag = File::from(tag);
    if !tag
        .metadata()
        .is_ok_and(|m| m.is_file() && m.dev() == stat.st_dev)
    {
        return false;
    }
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let mut prefix = [0; SIGNATURE.len()];
    tag.read_exact(&mut prefix).is_ok() && prefix == SIGNATURE
}

#[path = "fs_snapshot_linux.rs"]
mod checkout_content;
pub(crate) use checkout_content::checkout_snapshot_with_sources;
pub use checkout_content::{
    CheckoutIndexCursor, CheckoutSnapshot, CheckoutSnapshotCursor, checkout_index_fingerprint,
    checkout_snapshot,
};

pub fn open_directory(path: &Path) -> Result<File, ProtocolError> {
    open_directory_if_present(path)?.ok_or_else(|| blocked("directory_identity_unavailable"))
}

fn open_directory_if_present(path: &Path) -> Result<Option<File>, ProtocolError> {
    if !path.is_absolute() {
        return Err(blocked("path_not_absolute"));
    }
    if path
        .components()
        .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return Err(blocked("path_traversal"));
    }
    let mut fd = File::from(
        unix::open(
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| unavailable("root_directory_unavailable"))?,
    );
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                let opened = unix::openat(
                    &fd,
                    name,
                    OFlags::RDONLY
                        | OFlags::DIRECTORY
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC
                        | OFlags::NONBLOCK,
                    Mode::empty(),
                );
                fd = match opened {
                    Ok(fd) => File::from(fd),
                    Err(rustix::io::Errno::NOENT) => return Ok(None),
                    Err(_) => return Err(blocked("directory_identity_unavailable")),
                };
            }
            _ => return Err(blocked("path_traversal")),
        }
    }
    Ok(Some(fd))
}

pub fn identity(path: &Path) -> Result<(u64, u64), ProtocolError> {
    let m = open_directory(path)?
        .metadata()
        .map_err(|_| unavailable("directory_metadata_unavailable"))?;
    Ok((m.dev(), m.ino()))
}

/// A missing entry or ancestor in a no-follow walk proves absence. Permission
/// errors and substituted symlinks never mean removed.
pub fn absent(path: &Path) -> Result<bool, ProtocolError> {
    let parent = path
        .parent()
        .ok_or_else(|| blocked("invalid_storage_path"))?;
    let name = path
        .file_name()
        .ok_or_else(|| blocked("invalid_storage_path"))?;
    let Some(fd) = open_directory_if_present(parent)? else {
        return Ok(true);
    };
    match unix::statat(&fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(false),
        Err(rustix::io::Errno::NOENT) => Ok(true),
        Err(_) => Err(unavailable("removal_observation_unavailable")),
    }
}

// Keep the directory budget with its reader across yields and child walks.
struct DirectoryEntries {
    reader: Dir,
    count: usize,
}

impl DirectoryEntries {
    fn new(dir: &File) -> Result<Self, ProtocolError> {
        Ok(Self {
            reader: Dir::read_from(dir).map_err(|_| unavailable("directory_read_failed"))?,
            count: 0,
        })
    }

    fn next_name(&mut self) -> Result<Option<OsString>, ProtocolError> {
        use std::os::unix::ffi::OsStringExt;
        for entry in &mut self.reader {
            let entry = entry.map_err(|_| unavailable("directory_read_failed"))?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            if self.count >= MAX_ENTRIES {
                return Err(blocked("directory_entry_limit"));
            }
            self.count += 1;
            return Ok(Some(OsString::from_vec(bytes.to_vec())));
        }
        Ok(None)
    }
}

fn names(dir: &File) -> Result<Vec<OsString>, ProtocolError> {
    let mut result = Vec::new();
    let mut entries = DirectoryEntries::new(dir)?;
    while let Some(name) = entries.next_name()? {
        if result.len().is_multiple_of(256) {
            crate::storage::registration::check_time()?;
        }
        result.push(name);
    }
    result.sort();
    Ok(result)
}

fn entry_digest(parent: u64, name: &[u8], stat: &unix::Stat) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"storage-directory-v1\0");
    digest.update(parent.to_be_bytes());
    // Include inode, owner, mode, size, link count, mtime and ctime. Restoring
    // the old mtime after a write does not restore the inode's change time.
    for field in hardlinks::snapshot(stat) {
        digest.update(field.to_be_bytes());
    }
    digest.update(name);
    digest.finalize().into()
}

fn observe_entry(value: &mut Measurement, parent: u64, name: &[u8], stat: &unix::Stat) {
    // The incremental walk reads filesystem order and the full walk sorts
    // names. Sum the name-bound SHA-256 values modulo 2^256 so both produce
    // one order-independent result with constant extra memory per walk.
    if let Some(total) = &mut value.directory_baseline {
        let mut carry = 0u16;
        for (byte, added) in total.iter_mut().zip(entry_digest(parent, name, stat)) {
            let sum = u16::from(*byte) + u16::from(added) + carry;
            *byte = sum as u8;
            carry = sum >> 8;
        }
    }
}

fn measure_root(fd: &File) -> Result<Measurement, ProtocolError> {
    let stat = unix::fstat(fd).map_err(|_| unavailable("directory_metadata_unavailable"))?;
    Ok(Measurement {
        device: stat.st_dev,
        inode: stat.st_ino,
        bytes: u64::try_from(stat.st_blocks)
            .map_err(|_| unavailable("invalid_allocated_size"))?
            .saturating_mul(512),
        newest_modified_ns: 0,
        entries: 0,
        nested_git: false,
        protected_metadata: false,
        multiply_linked: false,
        directory_baseline: Some(entry_digest(0, b"", &stat)),
    })
}

pub fn measure(path: &Path) -> Result<Measurement, ProtocolError> {
    measure_tree(path, TreeScope::Ordinary)
}

pub(crate) fn measure_tree(path: &Path, scope: TreeScope) -> Result<Measurement, ProtocolError> {
    let fd = open_directory(path)?;
    let mut value = measure_root(&fd)?;
    let mut seen = HashSet::from([(value.device, value.inode)]);
    walk_measure(&fd, 0, &mut value, &mut seen, scope)?;
    Ok(value)
}

/// A scan-owned, fd-relative traversal. A scheduler may retain this cursor
/// between turns without rescanning earlier directory entries.
pub struct MeasurementCursor {
    scope: TreeScope,
    stack: Vec<(File, DirectoryEntries, usize, u64)>,
    seen: HashSet<(u64, u64)>,
    value: Measurement,
    links: Option<hardlinks::LinkClosure>,
}

impl MeasurementCursor {
    pub fn new(path: &Path) -> Result<Self, ProtocolError> {
        Self::for_tree(path, TreeScope::Ordinary)
    }

    pub(crate) fn for_tree(path: &Path, scope: TreeScope) -> Result<Self, ProtocolError> {
        let directory = open_directory(path)?;
        let value = measure_root(&directory)?;
        let entries = DirectoryEntries::new(&directory)?;
        Ok(Self {
            scope,
            stack: vec![(directory, entries, 0, value.inode)],
            seen: HashSet::from([(value.device, value.inode)]),
            links: None,
            value,
        })
    }

    pub fn step(
        &mut self,
        max_entries: usize,
        budget: std::time::Duration,
    ) -> Result<Option<Measurement>, ProtocolError> {
        crate::storage::registration::check_time()?;
        let started = std::time::Instant::now();
        let mut visited = 0;
        while visited < max_entries.max(1) && (visited == 0 || started.elapsed() < budget) {
            let Some((directory, entries, depth, parent)) = self.stack.last_mut() else {
                if let Some(proof) = &self.links {
                    proof.validate()?;
                }
                return Ok(Some(self.value.clone()));
            };
            let Some(name) = entries.next_name()? else {
                self.stack.pop();
                continue;
            };
            visited += 1;
            self.value.entries += 1;
            self.scope.check_entry_count(self.value.entries)?;
            self.value.protected_metadata |= super::protected_metadata_name(&name);
            let stat = unix::statat(&*directory, &name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("directory_changed"))?;
            self.value.nested_git |= name == ".git" && !uv_git_sentinel(directory, &name, &stat);
            if stat.st_dev != self.value.device {
                return Err(blocked("unexpected_filesystem"));
            }
            observe_entry(&mut self.value, *parent, name.as_encoded_bytes(), &stat);
            self.value.newest_modified_ns = self
                .value
                .newest_modified_ns
                .max(i128::from(stat.st_mtime) * 1_000_000_000 + i128::from(stat.st_mtime_nsec));
            let kind = unix::FileType::from_raw_mode(stat.st_mode);
            if let Some(proof) = &mut self.links {
                proof.record_name(directory, &name, &stat)?;
            }
            match kind {
                unix::FileType::Directory => {
                    let child_depth = *depth + 1;
                    if child_depth > MAX_DEPTH {
                        return Err(blocked("directory_depth_limit"));
                    }
                    let child = File::from(
                        unix::openat2(
                            &*directory,
                            &name,
                            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                            Mode::empty(),
                            unix::ResolveFlags::BENEATH
                                | unix::ResolveFlags::NO_SYMLINKS
                                | unix::ResolveFlags::NO_XDEV,
                        )
                        .map_err(|_| blocked("directory_changed"))?,
                    );
                    let own = child
                        .metadata()
                        .map_err(|_| unavailable("directory_metadata_unavailable"))?;
                    if self.seen.insert((own.dev(), own.ino())) {
                        self.value.bytes = self
                            .value
                            .bytes
                            .saturating_add(own.blocks().saturating_mul(512));
                    }
                    let entries = DirectoryEntries::new(&child)?;
                    if let Some(proof) = &mut self.links {
                        proof.directory(&child, &stat)?;
                    }
                    self.stack.push((child, entries, child_depth, own.ino()));
                }
                unix::FileType::RegularFile | unix::FileType::Symlink => {
                    if let Some(proof) = &mut self.links {
                        proof.entry(&stat)?;
                    }
                    self.value.multiply_linked |=
                        stat.st_nlink > 1 && kind == unix::FileType::RegularFile;
                    if self.seen.insert((stat.st_dev, stat.st_ino)) {
                        self.value.bytes = self.value.bytes.saturating_add(
                            u64::try_from(stat.st_blocks)
                                .map_err(|_| unavailable("invalid_allocated_size"))?
                                .saturating_mul(512),
                        );
                    }
                }
                _ => return Err(blocked("special_file")),
            }
        }
        Ok(if self.stack.is_empty() {
            if let Some(proof) = &self.links {
                proof.validate()?;
            }
            Some(self.value.clone())
        } else {
            None
        })
    }
}

fn walk_measure(
    dir: &File,
    depth: usize,
    out: &mut Measurement,
    seen: &mut HashSet<(u64, u64)>,
    scope: TreeScope,
) -> Result<(), ProtocolError> {
    if depth > MAX_DEPTH {
        return Err(blocked("directory_depth_limit"));
    }
    let own = dir
        .metadata()
        .map_err(|_| unavailable("directory_metadata_unavailable"))?;
    if own.dev() != out.device {
        return Err(blocked("unexpected_filesystem"));
    }
    if seen.insert((own.dev(), own.ino())) {
        out.bytes = out.bytes.saturating_add(own.blocks().saturating_mul(512));
    }
    for name in names(dir)? {
        if out.entries.is_multiple_of(256) {
            crate::storage::registration::check_time()?;
        }
        out.entries += 1;
        scope.check_entry_count(out.entries)?;
        out.protected_metadata |= super::protected_metadata_name(&name);
        let st = unix::statat(dir, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("directory_changed"))?;
        out.nested_git |= name == ".git" && !uv_git_sentinel(dir, &name, &st);
        if st.st_dev != out.device {
            return Err(blocked("unexpected_filesystem"));
        }
        observe_entry(out, own.ino(), name.as_encoded_bytes(), &st);
        out.newest_modified_ns = out
            .newest_modified_ns
            .max(i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec));
        match unix::FileType::from_raw_mode(st.st_mode) {
            unix::FileType::Directory => {
                let child = File::from(
                    unix::openat2(
                        dir,
                        &name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                        unix::ResolveFlags::BENEATH
                            | unix::ResolveFlags::NO_SYMLINKS
                            | unix::ResolveFlags::NO_XDEV,
                    )
                    .map_err(|_| blocked("directory_changed"))?,
                );
                walk_measure(&child, depth + 1, out, seen, scope)?;
            }
            unix::FileType::RegularFile | unix::FileType::Symlink => {
                out.multiply_linked |= st.st_nlink > 1
                    && unix::FileType::from_raw_mode(st.st_mode) == unix::FileType::RegularFile;
                if seen.insert((st.st_dev, st.st_ino)) {
                    out.bytes = out.bytes.saturating_add(
                        u64::try_from(st.st_blocks)
                            .map_err(|_| unavailable("invalid_allocated_size"))?
                            .saturating_mul(512),
                    );
                }
            }
            _ => return Err(blocked("special_file")),
        }
    }
    Ok(())
}

/// Mount IDs, not device numbers, detect nested bind mounts on the same disk.
pub fn mount_targets() -> Result<Vec<PathBuf>, ProtocolError> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|_| unavailable("mount_inventory_unavailable"))?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_whitespace().nth(4))
        .map(|s| PathBuf::from(unescape_mount(s)))
        .collect())
}

pub fn unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn remove_tree(
    path: &Path,
    expected: (u64, u64),
    allow_git: bool,
    preserve_metadata: bool,
) -> Result<(), ProtocolError> {
    remove_tree_checked(
        path,
        expected,
        allow_git,
        preserve_metadata,
        RemovalGuards::default(),
    )
}

pub(crate) fn remove_checkout_tree(
    path: &Path,
    expected: (u64, u64),
    sources: &SourceScope,
    attempted: &mut bool,
) -> Result<(), ProtocolError> {
    remove_tree_checked(
        path,
        expected,
        true,
        true,
        RemovalGuards {
            sources: Some(sources),
            attempted: Some(attempted),
            ..RemovalGuards::default()
        },
    )
}

#[derive(Default)]
struct RemovalGuards<'a> {
    native_parent: Option<(u64, u64)>,
    links: Option<&'a mut hardlinks::GeneratedUnlinkGuard>,
    sources: Option<&'a SourceScope>,
    attempted: Option<&'a mut bool>,
}

// A pre-unlink refusal is a hold even after an intent was recorded.
// Mark the first actual attempt, including the first of several hardlinks.
fn before_unlink(marker: &mut Option<&mut bool>) {
    if let Some(attempted) = marker.take() {
        *attempted = true;
    }
}

pub fn validate_native_snapshot(path: &Path) -> Result<(), ProtocolError> {
    native_snapshot_entries(&open_directory(path)?)?;
    Ok(())
}

fn native_snapshot_entries(dir: &File) -> Result<Vec<OsString>, ProtocolError> {
    let entries = names(dir)?;
    let postgres = entries.iter().any(|name| name == "authority-before.pgdump");
    if !entries
        .iter()
        .any(|name| name == "installation-snapshot.json")
        || entries
            .iter()
            .any(|name| name == "authority-before.sqlite3")
            == postgres
    {
        return Err(blocked("backup_unverified"));
    }
    let header = File::from(
        unix::openat(
            dir,
            "installation-snapshot.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| blocked("backup_unverified"))?,
    );
    if !header
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 64 * 1024)
    {
        return Err(blocked("backup_unverified"));
    }
    let mut encoded = Vec::new();
    header
        .take(64 * 1024 + 1)
        .read_to_end(&mut encoded)
        .map_err(|_| blocked("backup_unverified"))?;
    let header: serde_json::Value =
        serde_json::from_slice(&encoded).map_err(|_| blocked("backup_unverified"))?;
    if !matches!(
        (
            postgres,
            header.get("schema").and_then(serde_json::Value::as_u64)
        ),
        (true, Some(3)) | (false, Some(1 | 2))
    ) {
        return Err(blocked("backup_unverified"));
    }
    let device = dir
        .metadata()
        .map_err(|_| unavailable("directory_metadata_unavailable"))?
        .dev();
    for name in &entries {
        if !matches!(
            name.to_str(),
            Some(
                "installation-snapshot.json"
                    | "authority-before.sqlite3"
                    | "authority-before.sqlite3-wal"
                    | "authority-before.sqlite3-shm"
                    | "authority-before.pgdump"
            )
        ) {
            return Err(blocked("native_backup_contents_changed"));
        }
        if postgres
            && name
                .to_str()
                .is_some_and(|name| name.starts_with("authority-before.sqlite3"))
        {
            return Err(blocked("native_backup_contents_changed"));
        }
        let st = unix::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("directory_changed"))?;
        if unix::FileType::from_raw_mode(st.st_mode) != unix::FileType::RegularFile
            || st.st_dev != device
            || st.st_nlink != 1
        {
            return Err(blocked("native_backup_contents_changed"));
        }
    }
    Ok(entries)
}

pub fn remove_native_snapshot(
    path: &Path,
    expected: (u64, u64),
    expected_parent: (u64, u64),
) -> Result<(), ProtocolError> {
    remove_tree_checked(
        path,
        expected,
        false,
        true,
        RemovalGuards {
            native_parent: Some(expected_parent),
            ..RemovalGuards::default()
        },
    )
}

fn remove_tree_checked(
    path: &Path,
    expected: (u64, u64),
    allow_git: bool,
    preserve_metadata: bool,
    mut guards: RemovalGuards<'_>,
) -> Result<(), ProtocolError> {
    if path.parent().is_none() || path == Path::new("/") {
        return Err(blocked("protected_root"));
    }
    if mount_targets()?
        .iter()
        .any(|p| p == path || p.starts_with(path))
    {
        return Err(blocked("mounted_path"));
    }
    let parent = open_directory(path.parent().ok_or_else(|| blocked("protected_root"))?)?;
    if let Some(expected_parent) = guards.native_parent {
        let parent_metadata = parent
            .metadata()
            .map_err(|_| unavailable("directory_metadata_unavailable"))?;
        if (parent_metadata.dev(), parent_metadata.ino()) != expected_parent {
            return Err(blocked("configured_root_identity_changed"));
        }
    }
    let name = path.file_name().ok_or_else(|| blocked("protected_root"))?;
    let child = File::from(
        unix::openat(
            &parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| blocked("directory_changed"))?,
    );
    let st = child
        .metadata()
        .map_err(|_| unavailable("directory_metadata_unavailable"))?;
    if (st.dev(), st.ino()) != expected {
        return Err(blocked("identity_changed"));
    }
    if guards.native_parent.is_some() {
        // Delete only this fixed native file set. Newly added entries are never
        // traversed or removed; they make the final directory removal fail.
        for entry in native_snapshot_entries(&child)? {
            let st = unix::statat(&child, &entry, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("directory_changed"))?;
            if unix::FileType::from_raw_mode(st.st_mode) != unix::FileType::RegularFile
                || st.st_dev != expected.0
                || st.st_nlink != 1
            {
                return Err(blocked("native_backup_contents_changed"));
            }
            unix::unlinkat(&child, &entry, AtFlags::empty())
                .map_err(|_| unavailable("directory_remove_failed"))?;
        }
    } else {
        if let Some(hardlinks::GeneratedUnlinkGuard::Closed(proof)) = guards.links.as_deref_mut() {
            proof.remove_shared(&mut guards.attempted)?;
        }
        remove_children(
            &child,
            expected.0,
            allow_git,
            preserve_metadata,
            Path::new(""),
            0,
            &mut guards,
        )?;
    }
    let current = unix::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|_| blocked("directory_changed"))?;
    if (current.st_dev, current.st_ino) != expected {
        return Err(blocked("identity_changed"));
    }
    before_unlink(&mut guards.attempted);
    unix::unlinkat(&parent, name, AtFlags::REMOVEDIR)
        .map_err(|_| unavailable("directory_remove_failed"))?;
    parent
        .sync_all()
        .map_err(|_| unavailable("directory_sync_failed"))
}

fn remove_children(
    dir: &File,
    device: u64,
    allow_git: bool,
    preserve_metadata: bool,
    relative: &Path,
    depth: usize,
    guards: &mut RemovalGuards<'_>,
) -> Result<(), ProtocolError> {
    if depth > MAX_DEPTH {
        return Err(blocked("directory_depth_limit"));
    }
    let mut entries = names(dir)?;
    // A source-distribution subtree can still require the tag on a retry.
    // Remove its evidence only after the rest of this cache has been retired.
    if let Some(index) = entries.iter().position(|name| name == "CACHEDIR.TAG") {
        let tag = entries.remove(index);
        entries.push(tag);
    }
    if !allow_git && let Some(name) = entries.iter().find(|n| *n == ".git") {
        let marker = unix::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("directory_changed"))?;
        if !uv_git_sentinel(dir, name, &marker) {
            return Err(blocked("nested_repository"));
        }
    }
    // Preserve the existing before-any-unlink credential check. Only the
    // exact freshly proved regular source config can pass it.
    if preserve_metadata {
        for name in entries
            .iter()
            .filter(|name| super::protected_metadata_name(name))
        {
            let relative = relative.join(name);
            let source = guards
                .sources
                .and_then(|scope| scope.file(&relative))
                .ok_or_else(|| blocked("protected_source_or_credentials"))?;
            let stat = unix::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("directory_changed"))?;
            verify_source_file(dir, name, &stat, source)?;
        }
    }
    for name in entries {
        let st = unix::statat(dir, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("directory_changed"))?;
        if st.st_dev != device {
            return Err(blocked("unexpected_filesystem"));
        }
        let child_relative = relative.join(&name);
        if guards
            .sources
            .and_then(|scope| scope.reviewed_identity(&child_relative, (&st).into()))
            == Some(false)
        {
            return Err(blocked("checkout_contents_changed"));
        }
        let inert = uv_git_sentinel(dir, &name, &st);
        let source = guards.sources.and_then(|scope| scope.file(&child_relative));
        let mut source_metadata = None;
        let protected = preserve_metadata
            && (super::protected_metadata_name(&name)
                || guards
                    .sources
                    .is_some_and(|scope| scope.required_files.contains(&child_relative))
                || (allow_git
                    && super::checkout_entry_protected(
                        if inert { relative } else { &child_relative },
                        inert
                            || unix::FileType::from_raw_mode(st.st_mode)
                                == unix::FileType::Directory,
                    )));
        if protected {
            let allowed = match unix::FileType::from_raw_mode(st.st_mode) {
                unix::FileType::Directory => guards
                    .sources
                    .is_some_and(|scope| scope.directory(&child_relative, st.st_uid)),
                unix::FileType::RegularFile => {
                    if let Some(proof) = source {
                        source_metadata = Some(verify_source_file(dir, &name, &st, proof)?);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !allowed {
                return Err(blocked(if super::protected_metadata_name(&name) {
                    "protected_source_or_credentials"
                } else {
                    "protected_checkout_data"
                }));
            }
        }
        let flags = if unix::FileType::from_raw_mode(st.st_mode) == unix::FileType::Directory {
            if let Some(proof) = guards.links.as_deref() {
                proof.before_descend(dir, &name, &st)?;
            }
            let child = File::from(
                unix::openat2(
                    dir,
                    &name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                    unix::ResolveFlags::BENEATH
                        | unix::ResolveFlags::NO_SYMLINKS
                        | unix::ResolveFlags::NO_XDEV,
                )
                .map_err(|_| blocked("directory_changed"))?,
            );
            let m = child
                .metadata()
                .map_err(|_| unavailable("directory_metadata_unavailable"))?;
            if (m.dev(), m.ino()) != (st.st_dev, st.st_ino) {
                return Err(blocked("identity_changed"));
            }
            remove_children(
                &child,
                device,
                allow_git,
                preserve_metadata,
                &child_relative,
                depth + 1,
                guards,
            )?;
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        let fresh = unix::statat(dir, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("directory_changed"))?;
        if inert && !uv_git_sentinel(dir, &name, &fresh) {
            return Err(blocked("nested_repository"));
        }
        if (fresh.st_dev, fresh.st_ino) != (st.st_dev, st.st_ino) {
            return Err(blocked("identity_changed"));
        }
        if let Some(before) = source_metadata
            && (!checkout_content::same_file(&before, &fresh) || fresh.st_nlink != 1)
        {
            return Err(blocked("checkout_contents_changed"));
        }
        if let Some(target) = guards
            .sources
            .and_then(|scope| scope.link_target(&child_relative))
            && (fresh.st_nlink != 1
                || !unix::readlinkat(dir, &name, Vec::new())
                    .is_ok_and(|actual| actual.as_bytes() == target))
        {
            return Err(blocked("checkout_contents_changed"));
        }
        let transient = if let Some(proof) = guards.links.as_deref() {
            proof.before(dir, &name, &fresh)?
        } else {
            None
        };
        before_unlink(&mut guards.attempted);
        unix::unlinkat(dir, &name, flags).map_err(|_| unavailable("directory_remove_failed"))?;
        if let Some(proof) = guards.links.as_deref_mut() {
            proof.after(&fresh, transient.as_ref())?;
        }
    }
    Ok(())
}

fn verify_source_file(
    directory: &File,
    name: &std::ffi::OsStr,
    stat: &unix::Stat,
    proof: &SourceFile,
) -> Result<std::fs::Metadata, ProtocolError> {
    if stat.st_nlink != 1 || stat.st_size as u64 != proof.length() {
        return Err(blocked("protected_source_or_credentials"));
    }
    let mut file = File::from(
        unix::openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| blocked("checkout_contents_changed"))?,
    );
    let before = file
        .metadata()
        .map_err(|_| unavailable("file_metadata_unavailable"))?;
    if !before.is_file() || !checkout_content::same_file(&before, stat) {
        return Err(blocked("checkout_file_identity_changed"));
    }
    let mut digest = Sha256::new();
    let mut length = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|_| unavailable("checkout_file_unreadable"))?;
        if count == 0 {
            break;
        }
        length = length.saturating_add(count as u64);
        if length > proof.length() {
            return Err(blocked("checkout_contents_changed"));
        }
        digest.update(&buffer[..count]);
    }
    if !proof.matches(before.uid(), before.mode(), length, &digest.finalize()) {
        return Err(blocked("protected_source_or_credentials"));
    }
    Ok(before)
}

pub fn filesystem(
    path: &Path,
    now_ms: u64,
    label: &str,
) -> Result<devcoordinator2_api::storage::Filesystem, ProtocolError> {
    let dir = open_directory(path)?;
    let meta = dir
        .metadata()
        .map_err(|_| unavailable("filesystem_metadata_unavailable"))?;
    let st = unix::fstatvfs(&dir).map_err(|_| unavailable("filesystem_size_unavailable"))?;
    Ok(devcoordinator2_api::storage::Filesystem {
        filesystem_id: format!("fs-{}", meta.dev()),
        label: label.into(),
        capacity_bytes: st.f_blocks.saturating_mul(st.f_frsize),
        available_bytes: st.f_bavail.saturating_mul(st.f_frsize),
        measured_at_ms: now_ms,
    })
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    #[ignore = "creates one million names in a disposable directory"]
    fn managed_build_cursor_rejects_an_oversized_single_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        for i in 0..1_000 {
            let first = dir.join(format!("{i}-0"));
            File::create(&first).unwrap();
            for j in 1..1_000 {
                std::fs::hard_link(&first, dir.join(format!("{i}-{j}"))).unwrap();
            }
        }
        File::create(dir.join("extra")).unwrap();
        let mut cursor = MeasurementCursor::for_tree(dir, TreeScope::ManagedBuild).unwrap();
        let error = loop {
            match cursor.step(4096, std::time::Duration::from_secs(1)) {
                Ok(None) => continue,
                Ok(Some(m)) => panic!("accepted {} entries in a single directory", m.entries),
                Err(error) => break error,
            }
        };
        assert_eq!(error.message, "directory_entry_limit");
        assert_eq!(cursor.value.entries, MAX_ENTRIES);
        assert!(dir.join("extra").is_file());
    }

    #[test]
    fn deletion_recognizes_only_the_empty_uv_git_marker_inside_its_tagged_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let cache = temporary.path().join("cache");
        let sdists = cache.join("sdists-v9");
        std::fs::create_dir_all(&sdists).unwrap();
        let marker = sdists.join(".git");
        std::fs::write(&marker, b"").unwrap();
        assert!(measure(&cache).unwrap().nested_git);
        std::fs::write(
            cache.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        std::fs::write(&marker, b"gitdir: ../worktree-metadata\n").unwrap();
        assert!(measure(&cache).unwrap().nested_git);
        std::fs::write(&marker, b"").unwrap();
        assert!(!measure(&cache).unwrap().nested_git);
        let mut cursor = MeasurementCursor::new(&cache).unwrap();
        let observed = loop {
            if let Some(value) = cursor.step(1, std::time::Duration::from_secs(1)).unwrap() {
                break value;
            }
        };
        assert!(!observed.nested_git);
        remove_tree(&cache, identity(&cache).unwrap(), false, true).unwrap();
        assert!(absent(&cache).unwrap());
    }
    #[test]
    fn large_package_with_one_internal_hardlink_revalidates_all_consumer_identities() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("node_modules");
        std::fs::create_dir(&package).unwrap();
        let directories = 1_024;
        // More than 65,536 distinct inodes, with just one shared inode.
        let files_per_directory = 64;
        for group in 0..directories {
            let dir = package.join(format!("dependency-{group}"));
            std::fs::create_dir(&dir).unwrap();
            for index in 0..files_per_directory {
                File::create(dir.join(format!("module-{index}.js"))).unwrap();
            }
        }
        let source = package.join("dependency-0/module-0.js");
        std::fs::hard_link(&source, package.join("linked-module.js")).unwrap();
        let expected = identity(&package).unwrap();
        let representative = source.metadata().unwrap();
        let ordinary = package
            .join("dependency-1023/module-23.js")
            .metadata()
            .unwrap();
        let mut attempted = false;
        remove_generated_tree(
            &package,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |identities| {
                assert_eq!(
                    identities.len(),
                    1 + directories * (1 + files_per_directory)
                );
                assert!(identities.contains(&expected));
                assert!(identities.contains(&(representative.dev(), representative.ino())));
                assert!(identities.contains(&(ordinary.dev(), ordinary.ino())));
                Ok(())
            },
        )
        .unwrap();
        assert!(attempted && absent(&package).unwrap());
    }

    #[test]
    fn cargo_links_fit_a_small_descriptor_budget() {
        // Lower the descriptor limit only in the isolated test process.
        const CHILD: &str = "DC2_TEST_CARGO_LINKS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // A concurrent Cargo rebuild may replace the executable's name.
            // Re-exec this exact Linux test image even after that unlink.
            let status = std::process::Command::new("/proc/self/exe")
                .arg("cargo_links_fit_a_small_descriptor_budget")
                .arg("--nocapture")
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        use rustix::process::{Resource, getrlimit, setrlimit};
        let mut limit = getrlimit(Resource::Nofile);
        limit.current = Some(48);
        setrlimit(Resource::Nofile, limit).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("cargo");
        let deps = target.join("debug/deps");
        let previous = target.join("debug/incremental/previous");
        std::fs::create_dir_all(&deps).unwrap();
        std::fs::create_dir_all(&previous).unwrap();
        let count = 16_385;
        for i in 0..count {
            let name = format!("part-{i}.o");
            File::create(deps.join(&name)).unwrap();
            std::fs::hard_link(deps.join(&name), previous.join(&name)).unwrap();
        }
        std::fs::hard_link(deps.join("part-0.o"), deps.join("alias.o")).unwrap();
        let expected = identity(&target).unwrap();
        let mut attempted = false;
        remove_generated_tree(
            &target,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |identities| {
                assert_eq!(identities.len(), count + 5);
                Ok(())
            },
        )
        .unwrap();
        assert!(attempted && absent(&target).unwrap());
    }

    #[test]
    fn cargo_links_recheck_use_and_all_names_before_the_first_unlink() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let deps = target.join("debug/deps");
        std::fs::create_dir_all(&deps).unwrap();
        let first = deps.join("a");
        let second = deps.join("b");
        let alias = target.join("debug/b");
        for file in [&first, &second] {
            File::create(file).unwrap();
            std::fs::hard_link(file, target.join("debug").join(file.file_name().unwrap())).unwrap();
        }
        let expected = identity(&target).unwrap();
        let held = File::open(&alias).unwrap();
        let stat = held.metadata().unwrap();
        let mut attempted = false;
        let result = remove_generated_tree(
            &target,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |identities| {
                assert!(identities.contains(&(stat.dev(), stat.ino())));
                Err(blocked("active_process"))
            },
        );
        assert_eq!(result.unwrap_err().message, "active_process");
        drop(held);
        let external = temp.path().join("outside");
        let result = remove_generated_tree(
            &target,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |_| {
                std::fs::hard_link(&alias, &external).unwrap();
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().message, "external_alias");
        assert!(first.exists() && second.exists() && alias.exists() && external.exists());
        std::fs::remove_file(external).unwrap();
        let result = remove_generated_tree(
            &target,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |_| {
                std::fs::write(&alias, b"new output").unwrap();
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().message, "activity_changed");
        assert!(first.exists() && second.exists() && alias.exists());

        let protected = deps.join("auth.json");
        File::create(&protected).unwrap();
        let result = remove_generated_tree(
            &target,
            TreeScope::Ordinary,
            expected,
            None,
            &mut attempted,
            |_| Ok(()),
        );
        assert_eq!(
            result.unwrap_err().message,
            "protected_source_or_credentials"
        );
        assert!(first.exists() && second.exists() && alias.exists() && protected.exists());
        assert!(!attempted);
    }

    #[test]
    fn bounded_measurement_matches_full_safety_observation_without_following_links() {
        let temporary = tempfile::tempdir().unwrap();
        // Start one name below each limit to exercise both boundaries on every run.
        let flat = temporary.path().join("flat");
        std::fs::create_dir(&flat).unwrap();
        File::create(flat.join("a")).unwrap();
        File::create(flat.join("b")).unwrap();
        for (directory_count, tree_count) in [(MAX_ENTRIES - 1, 0), (0, 3_999_999)] {
            let mut cursor = MeasurementCursor::for_tree(&flat, TreeScope::ManagedBuild).unwrap();
            cursor.stack[0].1.count = directory_count;
            cursor.value.entries = tree_count;
            let step =
                |walk: &mut MeasurementCursor| walk.step(1, std::time::Duration::from_secs(1));
            assert!(step(&mut cursor).unwrap().is_none());
            assert_eq!(
                step(&mut cursor).unwrap_err().message,
                "directory_entry_limit"
            );
        }
        let root = temporary.path().join("tree");
        std::fs::create_dir_all(root.join("nested/.git")).unwrap();
        for index in 0..37 {
            std::fs::write(
                root.join("nested").join(format!("file-{index}")),
                b"fixture",
            )
            .unwrap();
        }
        std::fs::write(root.join("nested/auth.json"), b"protected fixture").unwrap();
        std::fs::hard_link(root.join("nested/file-0"), root.join("hard-link")).unwrap();
        let outside = temporary.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("unvisited"), vec![0u8; 16384]).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        let complete = measure(&root).unwrap();
        let mut cursor = MeasurementCursor::new(&root).unwrap();
        let mut turns = 0;
        let bounded = loop {
            let before = cursor.value.entries;
            let result = cursor.step(3, std::time::Duration::from_secs(1)).unwrap();
            assert!(cursor.value.entries - before <= 3);
            turns += 1;
            if let Some(result) = result {
                break result;
            }
            assert!(turns < 100);
        };
        assert!(turns > 10);
        assert!(bounded.directory_baseline.is_some());
        assert_eq!(bounded.directory_baseline, complete.directory_baseline);
        assert_eq!(
            (bounded.bytes, bounded.entries, bounded.newest_modified_ns),
            (
                complete.bytes,
                complete.entries,
                complete.newest_modified_ns
            )
        );
        assert!(bounded.nested_git && bounded.protected_metadata && bounded.multiply_linked);
        assert!(MeasurementCursor::new(&root.join("alias")).is_err());

        // Only a deliberate metadata check may reuse a completed checkout
        // walk. It must still yield, without charging the source bytes twice.
        let mut walk = CheckoutSnapshotCursor::new(&root).unwrap();
        let slice =
            |walk: &mut CheckoutSnapshotCursor| walk.step(3, 64, std::time::Duration::from_secs(1));
        let finish = |walk: &mut CheckoutSnapshotCursor| {
            (0..100)
                .find_map(|_| slice(walk).unwrap())
                .expect("bounded checkout walk")
        };
        let original = finish(&mut walk);
        let (entries, bytes, _) = walk.progress();
        assert_eq!(
            slice(&mut walk).unwrap_err().message,
            "checkout_snapshot_already_complete"
        );
        walk.recheck_metadata().unwrap();
        assert!(slice(&mut walk).unwrap().is_none());
        assert_eq!(finish(&mut walk), original);
        assert_eq!((walk.progress().0, walk.progress().1), (entries, bytes));

        let (closed, proof) = measure_closed_links(&root, TreeScope::Ordinary).unwrap();
        assert_eq!(closed, bounded);
        proof.validate().unwrap();
        let outside_link = temporary.path().join("late-external-link");
        std::fs::hard_link(root.join("nested/file-0"), &outside_link).unwrap();
        assert_eq!(proof.validate().unwrap_err().message, "external_alias");
        assert_eq!(
            measure_closed_links(&root, TreeScope::Ordinary)
                .err()
                .unwrap()
                .message,
            "external_alias"
        );
        std::fs::remove_file(outside_link).unwrap();
        // A pinned directory detects a replaced name even when summary byte,
        // entry and modification measurements could otherwise look identical.
        let (_, proof) = measure_closed_links(&root, TreeScope::Ordinary).unwrap();
        std::fs::rename(
            root.join("nested/file-1"),
            temporary.path().join("saved-file"),
        )
        .unwrap();
        std::fs::write(root.join("nested/file-1"), b"fixture").unwrap();
        assert_eq!(proof.validate().unwrap_err().message, "activity_changed");

        // A different symlink to the same target also replaces the measured name.
        let (_, proof) = measure_closed_links(&root, TreeScope::Ordinary).unwrap();
        std::fs::rename(root.join("alias"), temporary.path().join("saved-alias")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        assert_eq!(proof.validate().unwrap_err().message, "activity_changed");
    }
}
