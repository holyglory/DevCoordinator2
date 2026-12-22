//! Version 3 preserves a complete same-filesystem tree with streaming reads.
//! A linked move owns its checkout and private Git administration, plus the
//! commit actually selected by HEAD. Shared sibling refs, objects and hooks do
//! not belong to that move. Versions 1 and 2 retain their original contract.
use super::*;
use rustix::fs::{self as unix, AtFlags, Dir, FileType, Mode, OFlags, Stat};
use std::fs::File;

mod manifest_git;
mod packaged_marker;
mod submodules;
mod terminal_fixtures;

const MAX_ENTRIES: u64 = 1_000_000;
const MAX_NAME_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
// Large, already-authorized cohorts can contain thousands of generated
// artifacts. Keep the review bounded while allowing the native walk and
// database proof to finish on a busy shared host.
const REVIEW_TIME: Duration = Duration::from_secs(2 * 60 * 60);
// The new legacy-history classification is deliberately bounded separately
// from complete checkout preservation. Larger retained datasets remain intact
// and require their own reviewed history move; no directory is skipped.
const HISTORY_MAX_BYTES: u64 = 64 * 1024 * 1024;
const HISTORY_MAX_ENTRIES: u64 = 16_384;

struct Budget {
    entries: u64,
    names: u64,
    bytes: u64,
    deadline: Instant,
    buffer: Vec<u8>,
}

impl Budget {
    fn check(&self) -> Result<(), ProtocolError> {
        if Instant::now() >= self.deadline {
            return Err(blocked(
                "relocation fingerprint reached its two-hour review deadline; no new proof was accepted",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Tree<'a> {
    device: u64,
    git: bool,
    // Only the two exact linked-worktree control files may be rewritten by
    // Git's move/repair. Their destinations and metadata remain validated.
    repair_destination: Option<&'a Path>,
    physical_root: &'a Path,
    submodules: &'a submodules::Graph,
    ordinary: bool,
    history_owner: Option<u32>,
    project_data: Option<&'a std::cell::Cell<bool>>,
    terminal_ipc: Option<&'a super::terminal_ipc::Observation>,
    terminal_fixtures: Option<&'a terminal_fixtures::Verified>,
    cohort_repairs: Option<&'a std::collections::BTreeMap<PathBuf, super::cohort::Repair>>,
}

fn names(directory: &File, budget: &Budget) -> Result<Vec<OsString>, ProtocolError> {
    let mut result = Vec::new();
    let mut name_bytes = 0_u64;
    let mut entries =
        Dir::read_from(directory).map_err(|_| blocked("relocation directory cannot be read"))?;
    for entry in &mut entries {
        budget.check()?;
        let entry = entry.map_err(|_| blocked("relocation directory changed during review"))?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        name_bytes += name.len() as u64;
        if result.len() as u64 >= MAX_ENTRIES || name_bytes > MAX_NAME_BYTES {
            return Err(blocked(
                "relocation directory exceeds its bounded entry inventory; no new proof was accepted",
            ));
        }
        result.push(OsString::from_vec(name.to_vec()));
    }
    result.sort();
    Ok(result)
}

fn same_snapshot(before: &Stat, after: &Stat) -> bool {
    (
        before.st_dev,
        before.st_ino,
        before.st_mode,
        before.st_uid,
        before.st_gid,
        before.st_nlink,
        before.st_size,
        before.st_mtime,
        before.st_mtime_nsec,
        before.st_ctime,
        before.st_ctime_nsec,
    ) == (
        after.st_dev,
        after.st_ino,
        after.st_mode,
        after.st_uid,
        after.st_gid,
        after.st_nlink,
        after.st_size,
        after.st_mtime,
        after.st_mtime_nsec,
        after.st_ctime,
        after.st_ctime_nsec,
    )
}

fn hash_metadata(digest: &mut Sha256, metadata: &Stat, identity: bool) {
    digest.update(metadata.st_mode.to_be_bytes());
    digest.update(metadata.st_uid.to_be_bytes());
    digest.update(metadata.st_gid.to_be_bytes());
    if identity {
        digest.update(metadata.st_dev.to_be_bytes());
        digest.update(metadata.st_ino.to_be_bytes());
        digest.update(metadata.st_nlink.to_be_bytes());
    }
}

fn open_file(directory: &File, name: &OsString, before: &Stat) -> Result<File, ProtocolError> {
    let file = File::from(
        unix::openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| blocked("relocation file identity changed"))?,
    );
    let opened = unix::fstat(&file).map_err(|_| blocked("relocation metadata unavailable"))?;
    if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile
        || !same_snapshot(before, &opened)
    {
        return Err(blocked("relocation file identity changed"));
    }
    Ok(file)
}

fn validate_repair_pointer(
    directory: &File,
    name: &OsString,
    before: &Stat,
    tree: &Tree<'_>,
    expected: &Path,
) -> Result<(), ProtocolError> {
    if before.st_size < 1 || before.st_size > 4096 {
        return Err(blocked("linked worktree repair pointer is invalid"));
    }
    let mut file = open_file(directory, name, before)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| blocked("linked worktree repair pointer cannot be read"))?;
    if bytes.len() > 4096 {
        return Err(blocked("linked worktree repair pointer exceeds its bound"));
    }
    if !tree.git {
        bytes = bytes
            .strip_prefix(b"gitdir: ")
            .ok_or_else(|| blocked("linked worktree Git marker is invalid"))?
            .to_vec();
    }
    // Git writes one newline. Preserve spaces within an actual path.
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    let pointer = PathBuf::from(OsString::from_vec(bytes));
    if tree
        .physical_root
        .join(&pointer)
        .canonicalize()
        .ok()
        .as_deref()
        != Some(expected)
    {
        return Err(blocked(
            "linked worktree repair pointer does not identify this exact checkout",
        ));
    }
    let after =
        unix::fstat(&file).map_err(|_| blocked("linked worktree repair pointer changed"))?;
    if !same_snapshot(before, &after) {
        return Err(blocked("linked worktree repair pointer changed"));
    }
    Ok(())
}

fn walk(
    directory: &File,
    relative: &Path,
    tree: &Tree<'_>,
    digest: &mut Sha256,
    budget: &mut Budget,
    depth: usize,
    directory_only: bool,
) -> Result<(), ProtocolError> {
    budget.check()?;
    if depth > MAX_DEPTH {
        return Err(blocked("relocation fingerprint reached its depth limit"));
    }
    let directory_before =
        unix::fstat(directory).map_err(|_| blocked("relocation directory metadata unavailable"))?;
    let directory_attributes = (tree.cohort_repairs.is_some()
        || tree.terminal_fixtures.is_some()
        || tree.project_data.is_some())
    .then(|| super::copy_transfer::tree::attributes(directory, None))
    .transpose()?;
    if let Some(attributes) = &directory_attributes {
        digest.update(
            serde_json::to_vec(attributes)
                .map_err(|_| blocked("module directory access metadata cannot be retained"))?,
        );
    }
    let entries = names(directory, budget)?;
    if (tree.history_owner.is_some()
        || tree
            .terminal_fixtures
            .is_some_and(|set| set.unexpected_admin(relative)))
        && ["HEAD", "objects", "refs"]
            .iter()
            .all(|name| entries.iter().any(|entry| entry == name))
    {
        return Err(blocked(
            "retained test data contains possible Git administration",
        ));
    }
    for name in &entries {
        budget.check()?;
        budget.entries += 1;
        budget.names += name.as_bytes().len() as u64;
        if tree.history_owner.is_some() && budget.entries > HISTORY_MAX_ENTRIES {
            return Err(blocked(
                "retained terminal data exceeds its supported entry bound",
            ));
        }
        if budget.entries > MAX_ENTRIES || budget.names > MAX_NAME_BYTES {
            return Err(blocked(
                "relocation fingerprint exceeds its bounded entry inventory; no new proof was accepted",
            ));
        }
        let child = relative.join(name);
        if name == ".git"
            && let Some(alias) = tree.project_data
        {
            // Preserve previous absolute names of any embedded historical Git administration.
            alias.set(true);
        }
        if tree.git && !tree.ordinary && name.as_bytes().ends_with(b".lock") {
            return Err(blocked("a Git lock still uses this repository"));
        }
        let before = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("relocation contents changed during review"))?;
        if before.st_dev != tree.device {
            return Err(blocked(
                "relocation tree contains another mounted filesystem",
            ));
        }
        let kind = FileType::from_raw_mode(before.st_mode);
        if let Some(owner) = tree.history_owner
            && (before.st_uid != owner
                || !matches!(kind, FileType::Directory | FileType::RegularFile)
                || (kind == FileType::RegularFile && before.st_nlink != 1)
                || matches!(
                    name.as_bytes(),
                    b".git"
                        | b".gitmodules"
                        | b"commondir"
                        | b"gitdir"
                        | b"finalization.pending"
                        | b"active.lock"
                ))
        {
            return Err(blocked(
                "retained test data has Git metadata, live state, aliases or nonordinary ownership",
            ));
        }
        if tree.git && kind == FileType::Symlink && tree.submodules.administration(&child) {
            return Err(blocked(
                "submodule Git administration contains an external alias",
            ));
        }
        let fixture_admin = if let Some(fixtures) = tree.terminal_fixtures {
            fixtures.entry(&child, &before, kind)?
        } else {
            false
        };
        if directory_only && kind != FileType::Directory {
            return Err(blocked(
                "nested Git repositories require separate reviewed relocation",
            ));
        }
        let root_marker = !tree.ordinary && !tree.git && child == Path::new(".git");
        let cohort_repair = tree
            .cohort_repairs
            .and_then(|repairs| repairs.get(&tree.physical_root.join(&child)));
        let private_marker = tree
            .submodules
            .private
            .as_ref()
            .filter(|module| !tree.git && child == module.marker);
        let private_config = tree
            .submodules
            .private
            .as_ref()
            .filter(|module| tree.git && child == module.config);
        let repair_pointer = cohort_repair
            .map(|repair| repair.expected.as_path())
            .or_else(|| private_marker.map(|module| module.admin.as_path()))
            .or_else(|| {
                tree.repair_destination
                    .filter(|_| root_marker || (tree.git && child == Path::new("gitdir")))
            });
        // Empty regular markers and directory-only skeletons are not Git
        // repositories or gitdir pointers. Retain their contents and metadata;
        // the recursive directory-only mode rejects files, links and specials
        // and uses the same nofollow, no-mount and snapshot checks as the tree.
        // uv places exactly such a sentinel in its sdists-v9 cache. Retain and
        // hash it like any other file; unknown nonempty markers stay blocked.
        if !root_marker
            && !tree.ordinary
            && name == ".git"
            && kind != FileType::Directory
            && !crate::storage::fs::inert_empty_git_marker(
                name,
                before.st_mode,
                u64::try_from(before.st_size).unwrap_or(u64::MAX),
            )
            && !(!tree.git && kind == FileType::RegularFile && tree.submodules.marker(&child))
            && !packaged_marker::verified(directory, &before, tree, &child, budget)?
        {
            return Err(blocked(
                "nested Git repositories require separate reviewed relocation",
            ));
        }
        let internal_fixture_link = if kind == FileType::Symlink
            && let Some(group) = tree.terminal_fixtures
        {
            group.internal_link(tree.physical_root, &child, directory, name)?
        } else {
            None
        };
        let encoded = child.as_os_str().as_bytes();
        digest.update((encoded.len() as u64).to_be_bytes());
        digest.update(encoded);
        hash_metadata(
            digest,
            &before,
            (repair_pointer.is_none() || private_marker.is_some())
                && !internal_fixture_link
                    .as_ref()
                    .is_some_and(|link| link.rebind),
        );
        if (private_config.is_some() || private_marker.is_some())
            && (kind != FileType::RegularFile || before.st_nlink != 1)
        {
            return Err(blocked(
                "linked module controls must be single-link regular files",
            ));
        }
        if let Some(link) = internal_fixture_link {
            let target = &link.target;
            digest.update([u8::from(link.rebind)]);
            digest.update(b"\0terminal-fixture-symlink\0");
            digest.update((target.as_os_str().as_bytes().len() as u64).to_be_bytes());
            digest.update(target.as_os_str().as_bytes());
            hash_metadata(digest, &link.metadata, true);
            digest.update(
                serde_json::to_vec(&super::copy_transfer::tree::attributes(
                    directory,
                    Some((directory, name)),
                )?)
                .map_err(|_| blocked("fixture symlink access metadata unavailable"))?,
            );
        } else if let Some(expected) = repair_pointer {
            digest.update(b"\0exact-git-repair-pointer\0");
            let repair_tree = if let Some(repair) = cohort_repair {
                Tree {
                    physical_root: &repair.base,
                    git: !repair.gitfile,
                    ..*tree
                }
            } else if let Some(module) = private_marker {
                Tree {
                    physical_root: &module.worktree,
                    ..*tree
                }
            } else {
                *tree
            };
            validate_repair_pointer(directory, name, &before, &repair_tree, expected)?;
            if tree.cohort_repairs.is_some() || private_marker.is_some() {
                let file = open_file(directory, name, &before)?;
                digest.update(
                    serde_json::to_vec(&super::copy_transfer::tree::attributes(&file, None)?)
                        .map_err(|_| blocked("module repair access metadata cannot be retained"))?,
                );
            }
        } else if tree
            .terminal_fixtures
            .is_some_and(|group| group.is_config(&child))
        {
            let set = tree
                .terminal_fixtures
                .expect("fixture config was classified");
            set.bind_config(tree.physical_root, &child, directory, name, &before, digest)?;
        } else if let Some(module) = private_config {
            if before.st_size < 1 || before.st_size > 65536 {
                return Err(blocked("private module config exceeds its review bound"));
            }
            let mut file = open_file(directory, name, &before)?;
            let attrs = super::copy_transfer::tree::attributes(&file, None)?;
            digest
                .update(serde_json::to_vec(&attrs).map_err(|_| {
                    blocked("private module config access metadata is unavailable")
                })?);
            let mut bytes = Vec::new();
            (&mut file)
                .take(65537)
                .read_to_end(&mut bytes)
                .map_err(|_| blocked("cannot read private module config"))?;
            if bytes.len() as i64 != before.st_size
                || !same_snapshot(
                    &before,
                    &unix::fstat(&file).map_err(|_| blocked("private module config changed"))?,
                )
            {
                return Err(blocked("private module config changed during review"));
            }
            module.bind_config(&bytes, digest)?;
        } else if root_marker {
            if kind != FileType::Directory {
                return Err(blocked("repository root Git directory changed"));
            }
            // The complete .git directory is hashed separately below. Its
            // exact inode and metadata are still retained at this entry.
            digest.update(b"\0git-administration-follows\0");
        } else {
            match kind {
                FileType::Directory => {
                    let file = File::from(
                        unix::openat2(
                            directory,
                            name,
                            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                            Mode::empty(),
                            unix::ResolveFlags::BENEATH
                                | unix::ResolveFlags::NO_SYMLINKS
                                | unix::ResolveFlags::NO_XDEV,
                        )
                        .map_err(|_| blocked("relocation directory identity changed"))?,
                    );
                    let opened = unix::fstat(&file)
                        .map_err(|_| blocked("relocation metadata unavailable"))?;
                    if !same_snapshot(&before, &opened) {
                        return Err(blocked("relocation directory identity changed"));
                    }
                    walk(
                        &file,
                        &child,
                        tree,
                        digest,
                        budget,
                        depth + 1,
                        directory_only
                            || (!tree.ordinary
                                && !tree.git
                                && name == ".git"
                                && !fixture_admin
                                && !tree
                                    .submodules
                                    .manifest
                                    .as_ref()
                                    .is_some_and(|proof| proof.directory(&child))),
                    )?;
                }
                FileType::RegularFile => {
                    let mut file = open_file(directory, name, &before)?;
                    let attributes = (tree.cohort_repairs.is_some()
                        || tree.terminal_fixtures.is_some()
                        || tree.project_data.is_some())
                    .then(|| super::copy_transfer::tree::attributes(&file, None))
                    .transpose()?;
                    if let Some(attributes) = &attributes {
                        digest.update(serde_json::to_vec(attributes).map_err(|_| {
                            blocked("module file access metadata cannot be retained")
                        })?);
                    }
                    let expected = u64::try_from(before.st_size)
                        .map_err(|_| blocked("relocation source file size is invalid"))?;
                    if tree.history_owner.is_some()
                        && expected > HISTORY_MAX_BYTES.saturating_sub(budget.bytes)
                    {
                        return Err(blocked(
                            "retained terminal data exceeds its supported sixty-four-MiB content bound",
                        ));
                    }
                    if expected > MAX_BYTES.saturating_sub(budget.bytes) {
                        return Err(blocked(
                            "relocation fingerprint exceeds its one-TiB streaming review bound; no new proof was accepted",
                        ));
                    }
                    digest.update(expected.to_be_bytes());
                    let mut read = 0_u64;
                    let expected_input = tree
                        .submodules
                        .manifest
                        .as_ref()
                        .filter(|_| !tree.git)
                        .and_then(|proof| proof.expected(&child));
                    let mut input_hash = expected_input.map(|_| Sha256::new());
                    loop {
                        budget.check()?;
                        let count = file
                            .read(&mut budget.buffer)
                            .map_err(|_| blocked("relocation source file cannot be read"))?;
                        if count == 0 {
                            break;
                        }
                        read += count as u64;
                        budget.bytes += count as u64;
                        if read > expected || budget.bytes > MAX_BYTES {
                            return Err(blocked("relocation source file changed during review"));
                        }
                        digest.update(&budget.buffer[..count]);
                        if let Some(hasher) = input_hash.as_mut() {
                            hasher.update(&budget.buffer[..count]);
                        }
                    }
                    if let Some(hasher) = input_hash
                        && Some(lower_hex(&hasher.finalize()).as_str()) != expected_input
                    {
                        return Err(blocked(
                            "retained Git metadata bytes differ from their completed test input manifest",
                        ));
                    }

                    let after = unix::fstat(&file)
                        .map_err(|_| blocked("relocation source file changed"))?;
                    if read != expected || !same_snapshot(&before, &after) {
                        return Err(blocked("relocation source file changed during review"));
                    }
                    if attributes.is_some()
                        && attributes.as_ref()
                            != Some(&super::copy_transfer::tree::attributes(&file, None)?)
                    {
                        return Err(blocked("module file access metadata changed during review"));
                    }
                }
                FileType::Symlink => {
                    if tree.cohort_repairs.is_some()
                        || tree.terminal_fixtures.is_some()
                        || tree.project_data.is_some()
                    {
                        digest.update(
                            serde_json::to_vec(&super::copy_transfer::tree::attributes(
                                directory,
                                Some((directory, name)),
                            )?)
                            .map_err(|_| {
                                blocked("module symlink access metadata cannot be retained")
                            })?,
                        );
                    }
                    let target = unix::readlinkat(directory, name, Vec::new())
                        .map_err(|_| blocked("relocation symlink changed"))?;
                    if let Some(alias) = tree.project_data {
                        let raw = Path::new(std::ffi::OsStr::from_bytes(target.as_bytes()));
                        if raw.is_absolute() {
                            alias.set(true);
                        } else {
                            let mut depth = relative.components().count();
                            for component in raw.components() {
                                match component {
                                    std::path::Component::Normal(_) => depth += 1,
                                    std::path::Component::ParentDir => {
                                        depth = depth.checked_sub(1).ok_or_else(|| blocked("relative project data link leaves the directory being moved"))?;
                                    }
                                    std::path::Component::CurDir => {}
                                    _ => {
                                        return Err(blocked(
                                            "project data symlink cannot be resolved",
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    digest.update((target.as_bytes().len() as u64).to_be_bytes());
                    digest.update(target.as_bytes());
                }
                FileType::Socket | FileType::Fifo
                    if tree
                        .terminal_ipc
                        .is_some_and(|proof| proof.allows(&child, &before)) =>
                {
                    digest.update(b"\0preserved-terminal-runtime-ipc\0");
                }
                _ => {
                    return Err(blocked(
                        "relocation source contains a socket, pipe, device or another live special file",
                    ));
                }
            }
        }
        let after = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| blocked("relocation contents changed during review"))?;
        if !same_snapshot(&before, &after) {
            return Err(blocked("relocation contents changed during review"));
        }
    }
    let directory_after = unix::fstat(directory)
        .map_err(|_| blocked("relocation directory changed during review"))?;
    if names(directory, budget)? != entries || !same_snapshot(&directory_before, &directory_after) {
        return Err(blocked(
            "relocation directory entries changed during review",
        ));
    }
    if directory_attributes.is_some()
        && directory_attributes.as_ref()
            != Some(&super::copy_transfer::tree::attributes(directory, None)?)
    {
        return Err(blocked(
            "module directory access metadata changed during review",
        ));
    }
    Ok(())
}

fn checked_out_head(source: &Path, owner: (u32, u32)) -> Result<Vec<u8>, ProtocolError> {
    if owner.0 == 0 {
        return Err(ProtocolError::new(
            ErrorCode::PermissionDenied,
            "linked worktree HEAD verification requires its verified non-root execution account",
        ));
    }
    let arguments = [
        "--no-optional-locks",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        "HEAD^{commit}",
    ];
    // Reuse the bounded, argv-only repository helper, including its drop to the
    // verified non-root execution account. Repository code and configuration
    // never run as the privileged daemon to obtain the checked-out commit.
    let head = run_git_arguments(source, Some(owner), &arguments, Duration::from_secs(30))
        .map_err(|_| blocked("linked worktree checked-out HEAD cannot be verified"))?;
    if head.status.success() {
        let head = head.stdout.strip_suffix(b"\n").unwrap_or(&head.stdout);
        if matches!(head.len(), 40 | 64) && head.iter().all(u8::is_ascii_hexdigit) {
            return Ok(head.to_vec());
        }
        return Err(blocked("linked worktree checked-out HEAD is invalid"));
    }
    // An orphan checkout can legitimately have no first commit. Prove an
    // absent symbolic branch explicitly; malformed or unavailable objects
    // must not be mistaken for an unborn branch.
    let symbolic = run_git_arguments(
        source,
        Some(owner),
        &["symbolic-ref", "--quiet", "HEAD"],
        Duration::from_secs(30),
    )
    .map_err(|_| blocked("linked worktree unborn HEAD cannot be verified"))?;
    let name = std::str::from_utf8(&symbolic.stdout)
        .ok()
        .map(str::trim)
        .filter(|name| name.starts_with("refs/heads/") && !name.contains('\0'))
        .filter(|_| symbolic.status.success())
        .ok_or_else(|| blocked("linked worktree checked-out HEAD cannot be verified"))?;
    let branch = run_git_arguments(
        source,
        Some(owner),
        &["show-ref", "--verify", "--quiet", name],
        Duration::from_secs(30),
    )
    .map_err(|_| blocked("linked worktree unborn branch cannot be verified"))?;
    if branch.status.code() != Some(1) {
        return Err(blocked(
            "linked worktree checked-out HEAD cannot be verified",
        ));
    }
    Ok(format!("unborn:{name}").into_bytes())
}

pub(super) fn fingerprint(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        3,
        None,
        None,
        None,
        None,
    )
}

pub(super) fn validate_fixture_owner(
    source: &Path,
    owner: (u32, u32),
    fixtures: &api::TerminalGitFixtures,
) -> Result<(), ProtocolError> {
    terminal_fixtures::Verified::capture(source, owner, fixtures, true).map(|_| ())
}

pub(super) fn fingerprint_fixtures(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    fixtures: &api::TerminalGitFixtures,
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        10,
        None,
        Some(fixtures),
        None,
        None,
    )
}

pub(super) fn fingerprint_manifest(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    original: &Path,
    request: &api::RetainedGitInputManifest,
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        11,
        None,
        None,
        Some((original, request)),
        None,
    )
}

pub(super) fn fingerprint_private_module(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    version: u32,
    module: &str,
    origin: Option<&super::terminal_lineage::Origin>,
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        version,
        Some(module),
        None,
        None,
        origin,
    )
}

pub(super) fn fingerprint_contained(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        5,
        None,
        None,
        None,
        None,
    )
}

pub(super) fn fingerprint_terminal(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    origin: Option<&super::terminal_lineage::Origin>,
) -> Result<String, ProtocolError> {
    fingerprint_version(
        source,
        repository_root,
        native,
        owner,
        6,
        None,
        None,
        None,
        origin,
    )
}

pub(super) fn discover_module_group(
    source: &Path,
    owner: (u32, u32),
) -> Result<Vec<super::cohort::DiscoveredModule>, ProtocolError> {
    let source_directory = crate::storage::fs::open_directory(source)?;
    let budget = Budget {
        entries: 0,
        names: 0,
        bytes: 0,
        deadline: Instant::now() + REVIEW_TIME,
        buffer: Vec::new(),
    };
    let graph = submodules::Graph::capture_for_group(&source_directory, source, owner, &budget)?;
    budget.check()?;
    Ok(graph.discovered)
}

pub(super) fn fingerprint_cohort(
    source: &Path,
    plan: &super::cohort::Plan,
    owner: (u32, u32),
) -> Result<String, ProtocolError> {
    let inputs = plan.hash_inputs(source)?;
    let source_directory = crate::storage::fs::open_directory(&inputs.owner)?;
    let git_path = inputs.owner.join(".git");
    let git_directory = crate::storage::fs::open_directory(&git_path)?;
    let source_before =
        unix::fstat(&source_directory).map_err(|_| blocked("module owner metadata unavailable"))?;
    let git_before = unix::fstat(&git_directory)
        .map_err(|_| blocked("module owner Git metadata unavailable"))?;
    let mut budget = Budget {
        entries: 0,
        names: 0,
        bytes: 0,
        deadline: Instant::now() + REVIEW_TIME,
        buffer: vec![0; 1024 * 1024],
    };
    let graph = submodules::Graph::capture_for_group(&source_directory, source, owner, &budget)?;
    plan.verify_discovered(source, &graph.discovered)?;
    let mut digest = Sha256::new();
    digest.update(b"dc2-inode-preserving-relocation-v7\0closed-module-cohort\0");
    plan.bind_hash(&mut digest)?;
    hash_metadata(&mut digest, &source_before, true);
    hash_metadata(&mut digest, &git_before, true);
    walk(
        &source_directory,
        Path::new(""),
        &Tree {
            device: source_before.st_dev,
            git: false,
            repair_destination: None,
            physical_root: source,
            submodules: &graph,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: None,
            terminal_fixtures: None,
            cohort_repairs: Some(&inputs.repairs),
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    digest.update(b"\0owner-git-common\0");
    walk(
        &git_directory,
        Path::new(""),
        &Tree {
            device: git_before.st_dev,
            git: true,
            repair_destination: None,
            physical_root: &git_path,
            submodules: &graph,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: None,
            terminal_fixtures: None,
            cohort_repairs: Some(&inputs.repairs),
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    for path in &inputs.external {
        budget.check()?;
        let directory = crate::storage::fs::open_directory(path)?;
        let before =
            unix::fstat(&directory).map_err(|_| blocked("module external metadata unavailable"))?;
        if before.st_dev != source_before.st_dev {
            return Err(blocked(
                "module external source crosses the owning filesystem",
            ));
        }
        digest.update(b"\0external-module-working-tree\0");
        hash_metadata(&mut digest, &before, true);
        walk(
            &directory,
            Path::new(""),
            &Tree {
                device: before.st_dev,
                git: false,
                repair_destination: None,
                physical_root: path,
                submodules: &submodules::Graph::default(),
                ordinary: false,
                history_owner: None,
                project_data: None,
                terminal_ipc: None,
                terminal_fixtures: None,
                cohort_repairs: Some(&inputs.repairs),
            },
            &mut digest,
            &mut budget,
            0,
            false,
        )?;
        let after =
            unix::fstat(&directory).map_err(|_| blocked("module external source changed"))?;
        if !same_snapshot(&before, &after) {
            return Err(blocked("module external root changed during review"));
        }
    }
    let observed = submodules::Graph::capture_for_group(&source_directory, source, owner, &budget)?;
    plan.verify_discovered(source, &observed.discovered)?;
    if observed != graph {
        return Err(blocked(
            "module declaration or private identity changed during cohort fingerprint",
        ));
    }
    let source_after =
        unix::fstat(&source_directory).map_err(|_| blocked("module owner changed"))?;
    let git_after =
        unix::fstat(&git_directory).map_err(|_| blocked("module owner Git scope changed"))?;
    if !same_snapshot(&source_before, &source_after) || !same_snapshot(&git_before, &git_after) {
        return Err(blocked("module owner roots changed during review"));
    }
    budget.check()?;
    Ok(lower_hex(&digest.finalize()))
}

pub(super) fn fingerprint_terminal_retained(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    proof: &crate::storage::evidence::expired_run::Proof,
    idle_fifos: bool,
    private: Option<&str>,
) -> Result<String, ProtocolError> {
    let linked = !native.git_relative.is_empty();
    let common = repository_root.join(".git");
    let git_path = if linked {
        let components: Vec<_> = Path::new(&native.git_relative).components().collect();
        if components.len() != 2
            || components[0] != std::path::Component::Normal(std::ffi::OsStr::new("worktrees"))
            || !matches!(components[1], std::path::Component::Normal(_))
        {
            return Err(blocked("linked worktree private Git scope is invalid"));
        }
        common.join(&native.git_relative)
    } else {
        common
    };
    let source_directory = crate::storage::fs::open_directory(source)?;
    let git_directory = crate::storage::fs::open_directory(&git_path)?;
    let source_metadata = unix::fstat(&source_directory)
        .map_err(|_| blocked("relocation source metadata unavailable"))?;
    let git_metadata = unix::fstat(&git_directory)
        .map_err(|_| blocked("Git administration metadata unavailable"))?;
    let deadline = Instant::now() + REVIEW_TIME;
    let terminal_ipc =
        super::terminal_ipc::Observation::capture_retained(source, proof, deadline, idle_fifos)?;
    let mut budget = Budget {
        entries: 0,
        names: 0,
        bytes: 0,
        deadline,
        buffer: vec![0_u8; 1024 * 1024],
    };
    let submodules = if let Some(module) = private {
        submodules::Graph::capture_private(source, &git_path, module, owner, &budget)?
    } else if !linked {
        submodules::Graph::capture(&source_directory, source, owner, &budget)?
    } else {
        submodules::Graph::default()
    };
    let head = linked
        .then(|| checked_out_head(source, owner))
        .transpose()?;
    let mut digest = Sha256::new();
    digest.update(b"dc2-inode-preserving-relocation-v8\0");
    digest.update(if linked {
        b"linked\0".as_slice()
    } else {
        b"full-root\0".as_slice()
    });
    if let Some(module) = &submodules.private {
        module.bind(&mut digest);
    }
    hash_metadata(&mut digest, &source_metadata, true);
    hash_metadata(&mut digest, &git_metadata, true);
    terminal_ipc.bind(&mut digest)?;
    walk(
        &source_directory,
        Path::new(""),
        &Tree {
            device: source_metadata.st_dev,
            git: false,
            repair_destination: linked.then_some(git_path.as_path()),
            physical_root: source,
            submodules: &submodules,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: Some(&terminal_ipc),
            terminal_fixtures: None,
            cohort_repairs: None,
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    digest.update(if linked {
        b"\0git-private\0".as_slice()
    } else {
        b"\0git-common\0".as_slice()
    });
    walk(
        &git_directory,
        Path::new(""),
        &Tree {
            device: git_metadata.st_dev,
            git: true,
            repair_destination: linked.then_some(source.join(".git").as_path()),
            physical_root: &git_path,
            submodules: &submodules,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: None,
            terminal_fixtures: None,
            cohort_repairs: None,
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    if let Some(head) = head {
        budget.check()?;
        if checked_out_head(source, owner)? != head {
            return Err(blocked(
                "linked worktree checked-out HEAD changed during review",
            ));
        }
        digest.update(b"\0checked-out-head\0");
        digest.update((head.len() as u64).to_be_bytes());
        digest.update(head);
    }
    if !linked
        && submodules::Graph::capture(&source_directory, source, owner, &budget)? != submodules
    {
        return Err(blocked(
            "contained submodule identity changed during review",
        ));
    }
    if let Some(module) = private
        && submodules::Graph::capture_private(source, &git_path, module, owner, &budget)?
            != submodules
    {
        return Err(blocked("private module source changed during review"));
    }
    let source_after = unix::fstat(&source_directory)
        .map_err(|_| blocked("relocation source changed during review"))?;
    let git_after = unix::fstat(&git_directory)
        .map_err(|_| blocked("Git administration changed during review"))?;
    if !same_snapshot(&source_metadata, &source_after) || !same_snapshot(&git_metadata, &git_after)
    {
        return Err(blocked("relocation roots changed during review"));
    }
    terminal_ipc.unchanged_retained(source, proof, deadline)?;
    budget.check()?;
    Ok(lower_hex(&digest.finalize()))
}

// Each caller supplies the version and its independent sealed proof inputs.
#[allow(clippy::too_many_arguments)]
fn fingerprint_version(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    owner: (u32, u32),
    version: u32,
    private: Option<&str>,
    fixtures: Option<&api::TerminalGitFixtures>,
    manifest: Option<(&Path, &api::RetainedGitInputManifest)>,
    origin: Option<&super::terminal_lineage::Origin>,
) -> Result<String, ProtocolError> {
    let linked = !native.git_relative.is_empty();
    let common = repository_root.join(".git");
    let git_path = if linked {
        let components: Vec<_> = Path::new(&native.git_relative).components().collect();
        if components.len() != 2
            || components[0] != std::path::Component::Normal(std::ffi::OsStr::new("worktrees"))
            || !matches!(components[1], std::path::Component::Normal(_))
        {
            return Err(blocked("linked worktree private Git scope is invalid"));
        }
        common.join(&native.git_relative)
    } else {
        common
    };
    let source_directory = crate::storage::fs::open_directory(source)?;
    let git_directory = crate::storage::fs::open_directory(&git_path)?;
    let source_metadata = unix::fstat(&source_directory)
        .map_err(|_| blocked("relocation source metadata unavailable"))?;
    let git_metadata = unix::fstat(&git_directory)
        .map_err(|_| blocked("Git administration metadata unavailable"))?;
    let mut budget = Budget {
        entries: 0,
        names: 0,
        bytes: 0,
        deadline: Instant::now() + REVIEW_TIME,
        buffer: vec![0_u8; 1024 * 1024],
    };
    let terminal_fixtures = fixtures
        .map(|f| terminal_fixtures::Verified::capture(source, owner, f, false))
        .transpose()?;
    let terminal_ipc = if version == 6 {
        Some(super::terminal_ipc::Observation::capture(
            source,
            budget.deadline,
            origin,
        )?)
    } else {
        None
    };
    let mut submodules = if let Some(module) = private {
        submodules::Graph::capture_private(source, &git_path, module, owner, &budget)?
    } else if version >= 5 && !linked {
        submodules::Graph::capture(&source_directory, source, owner, &budget)?
    } else {
        submodules::Graph::default()
    };
    if let Some((original, request)) = manifest {
        submodules.manifest = Some(manifest_git::Verified::capture(
            source, original, request, owner, &budget,
        )?);
    }
    let head = linked
        .then(|| checked_out_head(source, owner))
        .transpose()?;
    let mut digest = Sha256::new();
    digest.update(if version == 10 {
        b"dc2-inode-preserving-relocation-v10\0".as_slice()
    } else if version == 6 {
        b"dc2-inode-preserving-relocation-v6\0".as_slice()
    } else if version == 5 {
        b"dc2-inode-preserving-relocation-v5\0".as_slice()
    } else {
        b"dc2-inode-preserving-relocation-v3\0".as_slice()
    });
    digest.update(if linked {
        b"linked\0".as_slice()
    } else {
        b"full-root\0".as_slice()
    });
    if let Some(proof) = &submodules.manifest {
        proof.bind(&mut digest);
    }
    if let Some(set) = fixtures {
        digest.update(
            serde_json::to_vec(set)
                .map_err(|_| blocked("terminal Git fixture set cannot be bound"))?,
        );
    }
    if let Some(module) = &submodules.private {
        module.bind(&mut digest);
    }
    hash_metadata(&mut digest, &source_metadata, true);
    hash_metadata(&mut digest, &git_metadata, true);
    if let Some(proof) = &terminal_ipc {
        proof.bind(&mut digest)?;
    }
    walk(
        &source_directory,
        Path::new(""),
        &Tree {
            device: source_metadata.st_dev,
            git: false,
            repair_destination: linked.then_some(git_path.as_path()),
            physical_root: source,
            submodules: &submodules,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: terminal_ipc.as_ref(),
            terminal_fixtures: terminal_fixtures.as_ref(),
            cohort_repairs: None,
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    digest.update(if linked {
        b"\0git-private\0".as_slice()
    } else {
        b"\0git-common\0".as_slice()
    });
    let source_marker = source.join(".git");
    walk(
        &git_directory,
        Path::new(""),
        &Tree {
            device: git_metadata.st_dev,
            git: true,
            repair_destination: linked.then_some(source_marker.as_path()),
            physical_root: &git_path,
            submodules: &submodules,
            ordinary: false,
            history_owner: None,
            project_data: None,
            terminal_ipc: None,
            terminal_fixtures: None,
            cohort_repairs: None,
        },
        &mut digest,
        &mut budget,
        0,
        false,
    )?;
    if let Some(head) = head {
        budget.check()?;
        if checked_out_head(source, owner)? != head {
            return Err(blocked(
                "linked worktree checked-out HEAD changed during review",
            ));
        }
        digest.update(b"\0checked-out-head\0");
        digest.update((head.len() as u64).to_be_bytes());
        digest.update(head);
    }
    if version >= 5
        && !linked
        && submodules::Graph::capture(&source_directory, source, owner, &budget)? != submodules
    {
        return Err(blocked(
            "contained submodule identity changed during review",
        ));
    }
    if let Some(module) = private
        && submodules::Graph::capture_private(source, &git_path, module, owner, &budget)?
            != submodules
    {
        return Err(blocked("private module source changed during review"));
    }
    if let Some((original, request)) = manifest
        && submodules.manifest.as_ref()
            != Some(&manifest_git::Verified::capture(
                source, original, request, owner, &budget,
            )?)
    {
        return Err(blocked(
            "retained manifest input custody changed during review",
        ));
    }
    let source_after = unix::fstat(&source_directory)
        .map_err(|_| blocked("relocation source changed during review"))?;
    let git_after = unix::fstat(&git_directory)
        .map_err(|_| blocked("Git administration changed during review"))?;
    if !same_snapshot(&source_metadata, &source_after) || !same_snapshot(&git_metadata, &git_after)
    {
        return Err(blocked("relocation roots changed during review"));
    }
    budget.check()?;
    if let Some(proof) = &terminal_ipc {
        proof.unchanged(source, budget.deadline)?;
        budget.check()?;
    }
    if let Some(spec) = fixtures
        && Some(terminal_fixtures::Verified::capture(
            source, owner, spec, false,
        )?) != terminal_fixtures
    {
        return Err(blocked(
            "terminal Git fixture set changed during inspection",
        ));
    }
    let source_after = unix::fstat(&source_directory)
        .map_err(|_| blocked("relocation source changed during review"))?;
    let git_after = unix::fstat(&git_directory)
        .map_err(|_| blocked("Git administration changed during review"))?;
    if !same_snapshot(&source_metadata, &source_after) || !same_snapshot(&git_metadata, &git_after)
    {
        return Err(blocked("relocation roots changed during review"));
    }
    budget.check()?;
    if let Some(proof) = &terminal_ipc {
        proof.unchanged(source, budget.deadline)?;
        budget.check()?;
    }
    Ok(lower_hex(&digest.finalize()))
}

/// Complete, path-independent content and inode proof for one preserved bind
/// payload. Ordinary files named `.git` or `*.lock` have no Git meaning here.
pub(super) fn payload(path: &Path) -> Result<String, ProtocolError> {
    payload_mode(path, None, None)
}

pub(super) fn ordinary_history(path: &Path, owner: u32) -> Result<String, ProtocolError> {
    payload_mode(path, Some(owner), None)
}

pub(super) fn project_data(path: &Path) -> Result<(String, bool), ProtocolError> {
    let preserve_lookup = std::cell::Cell::new(false);
    let digest = payload_mode(path, None, Some(&preserve_lookup))?;
    Ok((digest, preserve_lookup.get()))
}

fn payload_mode(
    path: &Path,
    history_owner: Option<u32>,
    project_data: Option<&std::cell::Cell<bool>>,
) -> Result<String, ProtocolError> {
    let parent = path
        .parent()
        .ok_or_else(|| blocked("bind payload has no physical parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| blocked("bind payload path is invalid"))?
        .to_os_string();
    let parent = crate::storage::fs::open_directory(parent)?;
    let before = unix::statat(&parent, &name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|_| blocked("bind payload is unavailable"))?;
    let mut digest = Sha256::new();
    if let Some(owner) = history_owner {
        if owner == 0
            || before.st_uid != owner
            || FileType::from_raw_mode(before.st_mode) != FileType::Directory
        {
            return Err(blocked(
                "retained test data owner or directory identity is unavailable",
            ));
        }
        digest.update(b"dc2-retained-test-history-v1\0");
    } else {
        digest.update(b"dc2-preserved-bind-payload-v1\0");
    }
    hash_metadata(&mut digest, &before, true);
    let mut budget = Budget {
        entries: 0,
        names: 0,
        bytes: 0,
        deadline: Instant::now() + REVIEW_TIME,
        buffer: vec![0; 1024 * 1024],
    };
    match FileType::from_raw_mode(before.st_mode) {
        FileType::Directory => {
            let file = File::from(
                unix::openat2(
                    &parent,
                    &name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                    unix::ResolveFlags::BENEATH
                        | unix::ResolveFlags::NO_SYMLINKS
                        | unix::ResolveFlags::NO_XDEV,
                )
                .map_err(|_| blocked("bind payload directory changed or crosses a mount"))?,
            );
            if !same_snapshot(
                &before,
                &unix::fstat(&file).map_err(|_| blocked("bind payload metadata is unavailable"))?,
            ) {
                return Err(blocked("bind payload identity changed"));
            }
            walk(
                &file,
                Path::new(""),
                &Tree {
                    device: before.st_dev,
                    git: false,
                    repair_destination: None,
                    physical_root: path,
                    submodules: &submodules::Graph::default(),
                    ordinary: true,
                    history_owner,
                    project_data,
                    terminal_ipc: None,
                    terminal_fixtures: None,
                    cohort_repairs: None,
                },
                &mut digest,
                &mut budget,
                0,
                false,
            )?;
        }
        FileType::RegularFile => {
            let mut file = open_file(&parent, &name, &before)?;
            let expected = u64::try_from(before.st_size)
                .map_err(|_| blocked("bind payload size is invalid"))?;
            if expected > MAX_BYTES {
                return Err(blocked("bind payload exceeds the streaming review bound"));
            }
            digest.update(expected.to_be_bytes());
            let mut read = 0_u64;
            loop {
                budget.check()?;
                let count = file
                    .read(&mut budget.buffer)
                    .map_err(|_| blocked("bind payload cannot be read"))?;
                if count == 0 {
                    break;
                }
                read += count as u64;
                if read > expected {
                    return Err(blocked("bind payload changed"));
                }
                digest.update(&budget.buffer[..count]);
            }
            if read != expected
                || !same_snapshot(
                    &before,
                    &unix::fstat(&file).map_err(|_| blocked("bind payload metadata changed"))?,
                )
            {
                return Err(blocked("bind payload changed"));
            }
        }
        _ => {
            return Err(blocked(
                "bind source must be an exact regular file or directory without symlinks or special files",
            ));
        }
    }
    let after = unix::statat(&parent, &name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|_| blocked("bind payload disappeared"))?;
    if !same_snapshot(&before, &after) {
        return Err(blocked("bind payload changed during review"));
    }
    budget.check()?;
    Ok(lower_hex(&digest.finalize()))
}
