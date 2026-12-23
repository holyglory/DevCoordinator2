//! Retire only explicit old test outputs from a pinned terminal current directory.

pub(crate) mod producer_tree;

use std::collections::BTreeSet;

use super::{Path, TestStateError, validate_atom, validate_run_id};
use devcoordinator2_api::params::{AgedCurrentScratchFile, RetireAgedCurrentScratch};
use devcoordinator2_api::results::{
    AgedCurrentScratchFile as FileResult, AgedCurrentScratchStatus as Status,
};

#[cfg(target_os = "linux")]
use {
    super::{
        AtFlags, FlockOperation, Mode, OFlags, SUMMARY_FILE, TestStatus, TestSummary, filesystem,
        open_chain, open_worktree_if_present, read_json_bytes, validate_summary,
    },
    devcoordinator2_api::params::ScratchDirectoryIdentity,
    rustix::fs::{FileType, Stat},
    rustix::io::Errno,
    std::os::unix::fs::MetadataExt,
};
#[cfg(any(target_os = "linux", test))]
use {
    super::{File, create_directory, errno, open_child, unix_fs},
    rustix::fs::RenameFlags,
};

#[cfg(target_os = "linux")]
const TEST_STATE: &[&str] = &[".devcoordinator", "test"];
#[cfg(target_os = "linux")]
const CURRENT: &[&str] = &[".devcoordinator", "test", "current"];

pub(crate) fn validate(request: &RetireAgedCurrentScratch) -> Result<(), TestStateError> {
    validate_run_id(&request.run_id)?;
    if request.files.is_empty() != request.directory.is_some()
        || request.files.len() > 128
        || request.summary_sha256.len() != 64
        || !request
            .summary_sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(invalid_selection());
    }
    if let Some(tree) = &request.directory {
        validate_atom(&tree.name)?;
        validate_atom(&tree.decision_id)?;
        if !producer_tree::producer_name(&tree.name) || tree.decision_id.len() > 128 {
            return Err(invalid_selection());
        }
    }
    let mut names = BTreeSet::new();
    for target in &request.files {
        if target.relative_path.len() > 1024
            || target.relative_path.chars().any(char::is_control)
            || !names.insert(&target.relative_path)
            || decimal_timestamp(&target.modified_at_ns).is_none()
            || decimal_timestamp(&target.changed_at_ns).is_none()
        {
            return Err(invalid_selection());
        }
        for component in target.relative_path.split('/') {
            validate_atom(component)?;
        }
    }
    Ok(())
}

fn decimal_timestamp(value: &str) -> Option<u64> {
    if !(1..=20).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn invalid_selection() -> TestStateError {
    TestStateError::Invalid(
        "expected bounded, unique scratch files and an exact summary digest".into(),
    )
}

pub(crate) fn file_status(target: &AgedCurrentScratchFile, status: Status) -> FileResult {
    FileResult {
        relative_path: target.relative_path.clone(),
        status,
        retired_bytes: if status == Status::Retired {
            target.size
        } else {
            0
        },
    }
}

pub(crate) fn selection_status(
    request: &RetireAgedCurrentScratch,
    status: Status,
) -> (Vec<FileResult>, Option<String>) {
    if let Some(tree) = &request.directory {
        return (
            vec![FileResult {
                relative_path: tree.name.clone(),
                status,
                retired_bytes: 0,
            }],
            None,
        );
    }
    (
        request
            .files
            .iter()
            .map(|file| file_status(file, status))
            .collect(),
        None,
    )
}

// Keep validation and per-item receipts available without staging anything
// where the native identity and mount checks cannot be performed.
#[cfg(not(target_os = "linux"))]
pub(crate) fn retire(
    request: &RetireAgedCurrentScratch,
    _: u32,
    _: u64,
    _: Option<&producer_tree::Assessment>,
    _: impl Fn() -> bool,
) -> Result<(Vec<FileResult>, Option<String>), TestStateError> {
    Ok(selection_status(request, Status::Unsupported))
}

#[cfg(target_os = "linux")]
pub(crate) fn retire(
    request: &RetireAgedCurrentScratch,
    owner_uid: u32,
    cutoff_ms: u64,
    reviewed: Option<&producer_tree::Assessment>,
    review_current: impl Fn() -> bool,
) -> Result<(Vec<FileResult>, Option<String>), TestStateError> {
    let all = |status| selection_status(request, status);
    let path = Path::new(&request.path);
    let Some(root) = open_worktree_if_present(path)? else {
        return Ok(all(Status::Missing));
    };
    if !matches_directory(&root, &request.worktree, owner_uid)? {
        return Ok(all(Status::Unverified));
    }
    let Some(test) = open_chain(&root, TEST_STATE)? else {
        return Ok(all(Status::Missing));
    };
    let Some(current) = open_child(&test, "current")? else {
        return Ok(all(Status::Missing));
    };
    let Some(scratch) = open_child(&current, "scratch")? else {
        return Ok(all(Status::Missing));
    };
    if !matches_directory(&scratch, &request.scratch, owner_uid)? {
        return Ok(all(Status::Unverified));
    }
    let summary_stat = stat(&current, SUMMARY_FILE)?;
    let Some(payload) = read_json_bytes(&current, SUMMARY_FILE)? else {
        return Ok(all(Status::Unverified));
    };
    if !regular_owned(&summary_stat, owner_uid)
        || stat_key(&summary_stat) != stat_key(&stat(&current, SUMMARY_FILE)?)
        || crate::storage::hash(&payload) != request.summary_sha256
    {
        return Ok(all(Status::Unverified));
    }
    let summary: TestSummary = serde_json::from_slice(&payload)
        .map_err(|error| TestStateError::Json(error.to_string()))?;
    validate_summary(&summary)?;
    if summary.run_id != request.run_id
        || summary.execution_uid.unwrap_or(summary.caller_uid) != owner_uid
    {
        return Ok(all(Status::Unverified));
    }
    if summary.status == TestStatus::Running {
        return Ok(all(Status::Active));
    }
    let finished = summary.finished_at.as_deref().and_then(|finished| {
        time::PrimitiveDateTime::parse(
            finished,
            &time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z"),
        )
        .ok()
        .and_then(|value| u64::try_from(value.assume_utc().unix_timestamp_nanos() / 1_000_000).ok())
    });
    let Some(finished) = finished else {
        return Ok(all(Status::Unverified));
    };
    if finished >= cutoff_ms {
        return Ok(all(Status::TooRecent));
    }
    let _lease = match lock_run_if_present(&root, &request.run_id, owner_uid)? {
        Some(Ok(lease)) => Some(lease),
        Some(Err(status)) => return Ok(all(status)),
        None => None,
    };
    if let Some(tree) = &request.directory {
        let Some(review) = reviewed else {
            return Ok(all(Status::Unverified));
        };
        let (status, recovery) = producer_tree::retire(
            review,
            request,
            &root,
            &test,
            &current,
            &scratch,
            &summary,
            owner_uid,
            cutoff_ms.min(finished.saturating_add(1000)),
            review_current,
        )?;
        return Ok((
            vec![FileResult {
                relative_path: tree.name.clone(),
                status,
                retired_bytes: if status == Status::Retired {
                    review.logical_bytes
                } else {
                    0
                },
            }],
            recovery,
        ));
    }
    let staging_name = format!(
        ".aged-scratch-{}",
        crate::ids::bug_id().map_err(|error| TestStateError::Filesystem(error.to_string()))?
    );
    let mut staging = None;
    let mut statuses = Vec::with_capacity(request.files.len());
    for (index, target) in request.files.iter().enumerate() {
        let status = (|| {
            let Some(reopened) = open_worktree_if_present(path)? else {
                return Ok(Status::Unverified);
            };
            if !matches_directory(&reopened, &request.worktree, owner_uid)? {
                return Ok(Status::Unverified);
            }
            let Some(latest) = open_chain(&reopened, CURRENT)? else {
                return Ok(Status::Unverified);
            };
            if directory_key(&latest)? != directory_key(&current)?
                || stat_key(&stat(&latest, SUMMARY_FILE)?) != stat_key(&summary_stat)
                || !open_child(&latest, "scratch")?
                    .as_ref()
                    .is_some_and(|latest_scratch| {
                        matches_directory(latest_scratch, &request.scratch, owner_uid)
                            .unwrap_or(false)
                    })
            {
                return Ok(Status::Unverified);
            }
            let components = target.relative_path.split('/').collect::<Vec<_>>();
            let (name, directories) = components.split_last().expect("validated scratch path");
            if !is_output(name) || components.iter().any(|part| protected_component(part)) {
                return Ok(Status::Unsupported);
            }
            let Some(parent) =
                output_parent(&scratch, directories, request.scratch.device, owner_uid)?
            else {
                return Ok(Status::Unsupported);
            };
            let inode = match unix_fs::statat(&parent, *name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(inode) => inode,
                Err(Errno::NOENT) => return Ok(Status::Missing),
                Err(error) => return Err(errno("inspect selected scratch file", error)),
            };
            if !regular_owned(&inode, owner_uid) || inode.st_dev != request.scratch.device {
                return Ok(Status::Unsupported);
            }
            let modified_at_ns =
                decimal_timestamp(&target.modified_at_ns).expect("validated modification time");
            let changed_at_ns =
                decimal_timestamp(&target.changed_at_ns).expect("validated change time");
            if inode.st_dev != target.device
                || inode.st_ino != target.inode
                || u64::try_from(inode.st_size).ok() != Some(target.size)
                || nanos(inode.st_mtime, inode.st_mtime_nsec) != Some(modified_at_ns)
                || nanos(inode.st_ctime, inode.st_ctime_nsec) != Some(changed_at_ns)
            {
                return Ok(Status::Unverified);
            }
            if modified_at_ns / 1_000_000 >= cutoff_ms {
                return Ok(Status::TooRecent);
            }
            if staging.is_none() {
                staging = Some(create_directory(&test, &staging_name, 0o700, None)?);
            }
            let vault = staging
                .as_ref()
                .expect("scratch retirement staging directory created");
            retire_file(&parent, name, &inode, vault, &index.to_string(), owner_uid)
        })()
        .unwrap_or(Status::Unverified);
        statuses.push(file_status(target, status));
    }
    let recovery_directory = if staging.is_some()
        && unix_fs::unlinkat(&test, staging_name.as_str(), AtFlags::REMOVEDIR).is_err()
    {
        Some(staging_name)
    } else {
        None
    };
    if staging.is_some() {
        let _ = test.sync_all();
    }
    Ok((statuses, recovery_directory))
}

#[cfg(target_os = "linux")]
fn output_parent(
    scratch: &File,
    components: &[&str],
    device: u64,
    owner_uid: u32,
) -> Result<Option<File>, TestStateError> {
    let mut directory = scratch
        .try_clone()
        .map_err(|error| filesystem("duplicate scratch", error))?;
    for component in components {
        let Some(child) = open_child(&directory, component)? else {
            return Ok(None);
        };
        let metadata = child
            .metadata()
            .map_err(|error| filesystem("inspect scratch directory", error))?;
        if metadata.dev() != device || metadata.uid() != owner_uid {
            return Ok(None);
        }
        for marker in [".git", ".hg", ".svn"] {
            match unix_fs::statat(&child, marker, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => {}
                Ok(_) => return Ok(None),
                Err(error) => return Err(errno("inspect scratch source marker", error)),
            }
        }
        directory = child;
    }
    Ok(Some(directory))
}

// A reviewed tree and an individually selected output must both leave
// private metadata, hidden paths and source directories in place.
fn protected_component(name: &str) -> bool {
    use crate::storage::{fs, native::HostBackend};
    let name = name.to_ascii_lowercase();
    // Apply the ignored-file review exclusions to stems too. A suffix
    // such as ".log" cannot turn a chat archive into a test output.
    let stem = name.split_once('.').map_or(name.as_str(), |(stem, _)| stem);
    name.starts_with('.')
        || matches!(
            stem,
            "node_modules" | "src" | "source" | "fixtures" | "private" | "credentials" | "secrets"
        )
        || matches!(
            name.rsplit_once('.'),
            Some((_, "pem" | "key" | "p12" | "pfx"))
        )
        || fs::protected_metadata_name(name.as_ref())
        || !HostBackend::ignored_review_path_allowed(Path::new(stem))
}

#[cfg(target_os = "linux")]
fn is_output(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    if matches!(
        extension.as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "log" | "vcd" | "vvp" | "cf" | "vpi")
    ) {
        return true;
    }
    name.ends_with("-trace.json")
        || name.rsplit_once('.').is_some_and(|(stem, ext)| {
            matches!(ext, "json" | "jsonl" | "md")
                && matches!(
                    stem.strip_prefix("formal-").unwrap_or(stem),
                    "report"
                        | "receipt"
                        | "artifacts"
                        | "result"
                        | "results"
                        | "progress"
                        | "review-queue"
                        | "journey-evidence"
                        | "stdout"
                )
        })
}

#[cfg(target_os = "linux")]
fn lock_run_if_present(
    root: &File,
    run_id: &str,
    owner_uid: u32,
) -> Result<Option<Result<File, Status>>, TestStateError> {
    let Some(run) = open_chain(root, &[".devcoordinator", "test", "logs", "runs", run_id])? else {
        return Ok(None);
    };
    let lease = match unix_fs::openat(
        &run,
        "active.lock",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(lease) => File::from(lease),
        Err(Errno::NOENT) => return Ok(Some(Err(Status::Unverified))),
        Err(error) => return Err(errno("open selected scratch run lease", error)),
    };
    let lock = unix_fs::fstat(&lease)
        .map_err(|error| errno("inspect selected scratch run lease", error))?;
    if !super::owned_empty_log_file(&lock, owner_uid) {
        return Ok(Some(Err(Status::Unverified)));
    }
    match unix_fs::flock(&lease, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Ok(lease))),
        Err(Errno::WOULDBLOCK) => Ok(Some(Err(Status::Active))),
        Err(error) => Err(errno("lock selected scratch run", error)),
    }
}

#[cfg(target_os = "linux")]
fn retire_file(
    parent: &File,
    name: &str,
    expected: &Stat,
    vault: &File,
    temporary: &str,
    owner_uid: u32,
) -> Result<Status, TestStateError> {
    unix_fs::renameat_with(parent, name, vault, temporary, RenameFlags::NOREPLACE)
        .map_err(|error| errno("stage selected scratch file", error))?;
    let matches = stat(vault, temporary).is_ok_and(|staged| {
        regular_owned(&staged, owner_uid)
            && staged.st_dev == expected.st_dev
            && staged.st_ino == expected.st_ino
            && staged.st_size == expected.st_size
            && staged.st_mtime == expected.st_mtime
            && staged.st_mtime_nsec == expected.st_mtime_nsec
    });
    if !matches {
        // A replaced file remains in custody if its original name is occupied.
        let _ = unix_fs::renameat_with(vault, temporary, parent, name, RenameFlags::NOREPLACE);
        return Ok(Status::Unverified);
    }
    unix_fs::unlinkat(vault, temporary, AtFlags::empty())
        .map_err(|error| errno("retire selected scratch file", error))?;
    parent
        .sync_all()
        .map_err(|error| filesystem("sync scratch file removal", error))?;
    vault
        .sync_all()
        .map_err(|error| filesystem("sync scratch retirement staging", error))?;
    Ok(Status::Retired)
}

#[cfg(target_os = "linux")]
fn stat(parent: &File, name: &str) -> Result<Stat, TestStateError> {
    unix_fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|error| errno("inspect governed scratch identity", error))
}

#[cfg(target_os = "linux")]
fn stat_key(st: &Stat) -> (u64, u64, i64, i64, u64, i64, u64) {
    (
        st.st_dev,
        st.st_ino,
        st.st_size,
        st.st_mtime,
        st.st_mtime_nsec,
        st.st_ctime,
        st.st_ctime_nsec,
    )
}

#[cfg(target_os = "linux")]
fn regular_owned(st: &Stat, owner_uid: u32) -> bool {
    FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
        && st.st_uid == owner_uid
        && st.st_nlink == 1
}

#[cfg(target_os = "linux")]
fn directory_key(directory: &File) -> Result<(u64, u64, u32), TestStateError> {
    let metadata = directory
        .metadata()
        .map_err(|error| filesystem("inspect scratch identity", error))?;
    Ok((metadata.dev(), metadata.ino(), metadata.uid()))
}

#[cfg(target_os = "linux")]
fn matches_directory(
    file: &File,
    identity: &ScratchDirectoryIdentity,
    owner_uid: u32,
) -> Result<bool, TestStateError> {
    Ok(directory_key(file)? == (identity.device, identity.inode, owner_uid))
}

#[cfg(target_os = "linux")]
fn nanos(seconds: i64, remainder: u64) -> Option<u64> {
    u64::try_from(seconds)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(remainder)
}
