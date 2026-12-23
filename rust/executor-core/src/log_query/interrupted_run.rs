//! Retirement of an interrupted run whose remaining files are exclusively
//! its original running manifest and an unheld lifecycle lock.
use super::*;

#[cfg(target_os = "linux")]
pub(super) fn entry(parent: &File, name: &str, directory: bool) -> Result<File, LogQueryError> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    unix_fs::openat2(
        parent,
        name,
        flags,
        Mode::empty(),
        unix_fs::ResolveFlags::BENEATH
            | unix_fs::ResolveFlags::NO_SYMLINKS
            | unix_fs::ResolveFlags::NO_XDEV,
    )
    .map(File::from)
    .map_err(map_open_error)
}

// A no-follow open alone cannot guarantee that we stayed on the same mount.
#[cfg(not(target_os = "linux"))]
pub(super) fn entry(_: &File, _: &str, _: bool) -> Result<File, LogQueryError> {
    Err(LogQueryError::Unavailable)
}

fn owned(
    parent: &File,
    name: &str,
    directory: bool,
    uid: u32,
    gid: u32,
) -> Result<File, LogQueryError> {
    let f = entry(parent, name, directory)?;
    let st = f.metadata().map_err(|_| LogQueryError::Unavailable)?;
    if st.uid() != uid || st.gid() != gid || (!directory && (!st.is_file() || st.nlink() != 1)) {
        return Err(LogQueryError::StoreMalformed);
    }
    Ok(f)
}

fn remove_directory(parent: &File, name: &str, expected: &File) -> Result<(), LogQueryError> {
    if file_identity(&entry(parent, name, true)?)? != file_identity(expected)? {
        return Err(LogQueryError::CursorStale);
    }
    // A concurrent addition always keeps the directory and its contents.
    unix_fs::unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(map_open_error)
}

pub(super) struct EmptyDirectory {
    pub(super) relative: PathBuf,
    parent: File,
    name: String,
    pub(super) file: File,
}

/// Validate every remaining non-manifest entry before allowing either disposition.
pub(super) fn empty_directories(
    run: &File,
    uid: u32,
    gid: u32,
) -> Result<Option<Vec<EmptyDirectory>>, LogQueryError> {
    let names = retention_names(run, 4)?;
    if names.iter().any(|name| {
        !matches!(
            name.as_str(),
            "run.json" | "active.lock" | "checks" | "executor"
        )
    }) {
        return Ok(None);
    }
    let mut empty = Vec::new();
    for family in names
        .iter()
        .filter(|name| matches!(name.as_str(), "checks" | "executor"))
    {
        let directory = owned(run, family, true, uid, gid)?;
        let children = retention_names(&directory, 256)?;
        if family == "executor" && !children.is_empty() {
            return Ok(None);
        }
        for name in children {
            if !valid_check(&name) {
                return Ok(None);
            }
            let check = owned(&directory, &name, true, uid, gid)?;
            if retention_next_name(&check, &mut 0)?.is_some() {
                return Ok(None);
            }
            empty.push(EmptyDirectory {
                relative: Path::new(family).join(&name),
                parent: directory
                    .try_clone()
                    .map_err(|_| LogQueryError::Unavailable)?,
                name,
                file: check,
            });
        }
        empty.push(EmptyDirectory {
            relative: PathBuf::from(family),
            parent: run.try_clone().map_err(|_| LogQueryError::Unavailable)?,
            name: family.clone(),
            file: directory,
        });
    }
    Ok(Some(empty))
}

pub(super) fn retire(
    maintenance: &RetentionLock,
    runs: &File,
    run: &File,
    lease: &File,
    metadata: &RunLogMetadata,
    target: &AgedRunTarget<'_>,
    authorize: impl FnOnce(&RunLogMetadata, &[u8], &[String]) -> Result<bool, LogQueryError>,
) -> Result<bool, LogQueryError> {
    let uid = target.owner_uid;
    let gid = run
        .metadata()
        .map_err(|_| LogQueryError::Unavailable)?
        .gid();
    let bound = entry(runs, target.run_id, true)?;
    let lock = owned(run, "active.lock", false, uid, gid)?;
    if file_identity(&bound)? != target.identity || file_identity(&lock)? != file_identity(lease)? {
        return Ok(false);
    }
    let manifest = owned(run, "run.json", false, uid, gid)?;
    let mut bytes = Vec::new();
    (&manifest)
        .take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LogQueryError::Unavailable)?;
    if bytes.len() as u64 > MAX_METADATA_BYTES
        || serde_json::from_slice::<RunLogMetadata>(&bytes)
            .ok()
            .as_ref()
            != Some(metadata)
    {
        return Ok(false);
    }

    let Some(empty) = empty_directories(run, uid, gid)? else {
        return Ok(false);
    };
    let checks = empty
        .iter()
        .filter(|dir| dir.relative.parent() == Some(Path::new("checks")))
        .map(|dir| dir.name.clone())
        .collect::<Vec<_>>();
    validate_retention_binding(
        &maintenance._root,
        &maintenance._dev,
        &maintenance.test,
        &maintenance.logs,
        &maintenance._file,
    )?;
    if !authorize(metadata, &bytes, &checks)? {
        return Ok(false);
    }
    for dir in empty {
        remove_directory(&dir.parent, &dir.name, &dir.file)?;
    }
    let mut last_bytes = Vec::new();
    let fresh = owned(run, "run.json", false, uid, gid)?;
    if file_identity(&fresh)? != file_identity(&manifest)? {
        return Err(LogQueryError::CursorStale);
    }
    fresh
        .take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut last_bytes)
        .map_err(|_| LogQueryError::Unavailable)?;
    if last_bytes != bytes {
        return Err(LogQueryError::CursorStale);
    }
    let garbage = ensure_dir(maintenance.logs(), ".garbage")?;
    let name = rename_empty_run_to_garbage(runs, &garbage, metadata, target.identity, lease)?;
    // Remove just the two reviewed lifecycle files under their captured identities.
    let moved = entry(&garbage, &name, true)?;
    if file_identity(&moved)? != target.identity {
        return Err(LogQueryError::CursorStale);
    }
    for (name, expected) in [("run.json", &manifest), ("active.lock", lease)] {
        if file_identity(&entry(&moved, name, false)?)? != file_identity(expected)? {
            return Err(LogQueryError::CursorStale);
        }
        unix_fs::unlinkat(&moved, name, AtFlags::empty()).map_err(map_open_error)?;
    }
    remove_directory(&garbage, &name, &moved)?;
    garbage.sync_all().map_err(|_| LogQueryError::Unavailable)?;
    Ok(true)
}
