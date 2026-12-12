//! Supplement a project owner's Git inventory with the native no-follow walk.
//! This is an observation of protected executor metadata, never a deletion exception.
use super::*;
use std::os::unix::fs::FileExt;

const LOGS: &str = ".devcoordinator/test/logs";

pub(super) fn path(relative: &Path) -> bool {
    relative.starts_with(LOGS)
}

fn invalid() -> ProtocolError {
    blocked("ignored_files_unverified")
}

fn parts(relative: &Path) -> Result<Vec<&str>, ProtocolError> {
    relative
        .strip_prefix(LOGS)
        .map_err(|_| invalid())?
        .iter()
        .map(|component| component.to_str().ok_or_else(invalid))
        .collect()
}

pub(super) fn directory(
    relative: &Path,
    stat: &unix::Stat,
    children: &[OsString],
    owner: u32,
) -> Result<(), ProtocolError> {
    let names = |expected: &[&str]| {
        children.len() == expected.len()
            && children
                .iter()
                .zip(expected)
                .all(|(name, want)| name == *want)
    };
    let valid = match parts(relative)?.as_slice() {
        [] => {
            stat.st_uid == 0
                && stat.st_gid == 0
                && stat.st_mode & 0o7777 == 0o711
                && (names(&["maintenance.lock", "runs"]) || names(&["maintenance.lock"]))
        }
        ["runs"] => stat.st_uid == 0 && stat.st_gid == 0 && stat.st_mode & 0o7777 == 0o711,
        ["runs", _] => {
            owner != 0
                && stat.st_uid == owner
                && stat.st_mode & 0o7777 == 0o700
                && names(&["active.lock", "run.json"])
        }
        _ => false,
    };
    if valid { Ok(()) } else { Err(invalid()) }
}

pub(super) fn file(
    relative: &Path,
    stat: &unix::Stat,
    file: &File,
    owner: u32,
) -> Result<(), ProtocolError> {
    if stat.st_nlink != 1 || stat.st_mode & 0o7777 != 0o600 {
        return Err(invalid());
    }
    match parts(relative)?.as_slice() {
        ["maintenance.lock"] if stat.st_uid == 0 && stat.st_gid == 0 && stat.st_size == 0 => Ok(()),
        ["runs", _, "active.lock"] if owner != 0 && stat.st_uid == owner && stat.st_size == 0 => {
            Ok(())
        }
        ["runs", id, "run.json"] if owner != 0 && stat.st_uid == owner => {
            let size = usize::try_from(stat.st_size).map_err(|_| invalid())?;
            if size > crate::repository::PROCESS_OUTPUT_CAP {
                return Err(invalid());
            }
            let mut bytes = vec![0; size];
            file.read_exact_at(&mut bytes, 0).map_err(|_| invalid())?;
            let metadata: devcoordinator2_executor_core::RunLogMetadata =
                serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            metadata.validate().map_err(|_| invalid())?;
            if metadata.run_id != *id || metadata.finished_at_epoch_ms.is_none() {
                return Err(invalid());
            }
            Ok(())
        }
        _ => Err(invalid()),
    }
}
