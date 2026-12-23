//! The provider owns its durable working directory. Keep temporary media and
//! provider credentials in their separately configured locations.
use super::{ProtocolError, invalid};
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use {
    super::MAX_WORKING_DIRECTORY_BYTES,
    rustix::fs::{self, AtFlags, Mode, OFlags, ResolveFlags},
    rustix::io::Errno,
    std::fs::File,
    std::io,
    std::os::fd::AsRawFd,
    std::os::unix::fs::MetadataExt,
    std::os::unix::process::CommandExt,
    std::path::Component,
    std::process::{Command, Stdio},
};

// Automatic setup requires openat2's no-symlink and mount guarantees.
#[cfg(not(target_os = "linux"))]
pub(crate) fn prepare(_: &Path, _: u32, _: u32) -> Result<PathBuf, ProtocolError> {
    Err(invalid(
        "Automatic Telegram agent workspace setup requires Linux.",
    ))
}

#[cfg(target_os = "linux")]
const BASE: &str = ".devcoordinator2";
#[cfg(target_os = "linux")]
const WORKSPACE: &str = "telegram-agent";

#[cfg(target_os = "linux")]
fn unavailable() -> ProtocolError {
    invalid(
        "Check the Telegram agent workspace. Use an account-owned private directory without symbolic links.",
    )
}

#[cfg(target_os = "linux")]
fn directory(parent: &File, name: &str) -> io::Result<File> {
    fs::openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH | ResolveFlags::NO_XDEV,
    )
    .map(File::from)
    .map_err(Into::into)
}

#[cfg(target_os = "linux")]
fn owned_child(parent: &File, name: &str, uid: u32, gid: u32) -> Result<File, ProtocolError> {
    let mut created = false;
    let child = match directory(parent, name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Create one literal name relative to the pinned parent as the
            // provider. Never chown or chmod an existing account path. A
            // concurrent first launch may have created it in the meantime.
            let mut mkdir = Command::new("/usr/bin/mkdir");
            mkdir
                .args(["--mode=00700", "--", name])
                .current_dir(format!("/proc/self/fd/{}", parent.as_raw_fd()))
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if rustix::process::geteuid().is_root() {
                mkdir.gid(gid).uid(uid);
            }
            created = mkdir.status().map_err(|_| unavailable())?.success();
            directory(parent, name)
        }
        result => result,
    }
    .map_err(|_| unavailable())?;
    let meta = child.metadata().map_err(|_| unavailable())?;
    if meta.uid() != uid || meta.mode() & 0o002 != 0 {
        return Err(unavailable());
    }
    if name == WORKSPACE {
        if meta.mode() & 0o7777 != 0o700 {
            return Err(unavailable());
        }
        // A shared home can have a default ACL. Even with UMask=0077 the
        // kernel would then grant inherited access to future notes. Clear
        // only that default on the newly created private leaf.
        if created {
            match fs::fremovexattr(&child, "system.posix_acl_default") {
                Ok(()) | Err(Errno::NODATA | Errno::NOTSUP) => {}
                Err(_) => return Err(unavailable()),
            }
        }
    }
    Ok(child)
}

#[cfg(target_os = "linux")]
fn open_path(path: &Path) -> Result<File, ProtocolError> {
    fs::openat2(
        fs::CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map(File::from)
    .map_err(|_| unavailable())
}

#[cfg(target_os = "linux")]
pub(crate) fn prepare(home: &Path, uid: u32, gid: u32) -> Result<PathBuf, ProtocolError> {
    let path = home.join(BASE).join(WORKSPACE);
    let current = rustix::process::geteuid();
    if uid == 0
        || (!current.is_root() && current.as_raw() != uid)
        || !home.is_absolute()
        || home.components().any(|c| c == Component::ParentDir)
        || path.as_os_str().len() >= MAX_WORKING_DIRECTORY_BYTES
    {
        return Err(unavailable());
    }
    let root = open_path(home)?;
    let owner = root.metadata().map_err(|_| unavailable())?;
    if owner.uid() != uid || owner.mode() & 0o002 != 0 {
        return Err(unavailable());
    }
    let base = owned_child(&root, BASE, uid, gid)?;
    let workspace = owned_child(&base, WORKSPACE, uid, gid)?;
    let meta = workspace.metadata().map_err(|_| unavailable())?;
    // The provider writes its own notes. Never open or return their contents
    // from the daemon, and never tell it to follow a substituted memory file.
    match fs::statat(&workspace, "MEMORY.md", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat)
            if stat.st_uid == uid
                && stat.st_nlink == 1
                && stat.st_mode & libc::S_IFMT == libc::S_IFREG
                && stat.st_mode & 0o6077 == 0 => {}
        Err(Errno::NOENT) => {}
        _ => {
            return Err(invalid(
                "Check the Telegram agent's MEMORY.md. It must be a private regular file owned by the account.",
            ));
        }
    }
    let bound = open_path(&path)?.metadata().map_err(|_| unavailable())?;
    if (bound.dev(), bound.ino()) != (meta.dev(), meta.ino()) {
        return Err(unavailable());
    }
    Ok(path)
}
