//! Bind the existing absolute runtime path before any generation files are
//! written. The backing and boot recipe live under root-controlled parents.
//! The caller-writable project tree contains only a convenience symlink.
mod unit;

use crate::deployment_files::{open_child_directory, open_directory_path};
use devcoordinator2_api::{ErrorCode, ProtocolError};
use rustix::fs::{self as unix, AtFlags, Mode, RenameFlags};
use rustix::io::Errno;
use std::fs::{self, File};
use std::io::{self, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use unit::{Owner, Unit};

pub(super) enum Removal {
    Native,
    Persistent,
}

fn conflict(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn protocol(error: io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ConfigurationConflict,
        format!("deployment storage: {error}"),
    )
}

fn directory(path: &Path) -> Result<Option<File>> {
    open_directory_path(path, false, 0).map_err(|_| conflict("unsafe deployment directory"))
}

fn trusted(dir: &File) -> Result<()> {
    let st = dir.metadata()?;
    if st.uid() != 0 || st.mode() & 0o022 != 0 {
        return Err(conflict(
            "deployment storage parent must be controlled by root",
        ));
    }
    Ok(())
}

fn private_child(dir: &File, name: &str) -> Result<File> {
    let child = open_child_directory(dir, name, true, 0o700)
        .map_err(|_| conflict("cannot prepare deployment storage parent"))?
        .ok_or_else(|| conflict("missing deployment storage parent"))?;
    trusted(&child)?;
    Ok(child)
}

fn identity(dir: &File) -> Result<(u64, u64)> {
    let st = dir.metadata()?;
    Ok((st.dev(), st.ino()))
}

fn vacant(dir: &File) -> Result<bool> {
    for entry in unix::Dir::read_from(dir)? {
        let entry = entry?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Ok(false);
        }
    }
    Ok(true)
}

fn unmanaged(native: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    if directory(native)?.is_some()
        && crate::storage::fs::mount_targets()
            .map_err(|_| conflict("cannot check deployment mounts"))?
            .iter()
            .any(|target| target.starts_with(native))
    {
        return Err(conflict(
            "deployment mount no longer has a matching project",
        ));
    }
    let store = native.parent().unwrap().join(".mount-units");
    if let Some(dir) = directory(&store)? {
        trusted(&dir)?;
        if store.join(unit::name(native)?).try_exists()? {
            return Err(conflict(
                "deployment registration no longer matches its mount",
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_unmanaged(native: &Path) -> std::result::Result<(), ProtocolError> {
    unmanaged(native).map_err(protocol)
}

/// Multiple physical checkouts can deploy the same name. Only a verified
/// sibling in the same project can justify using an ID-qualified lookup.
fn lookup_name(project: &Path, native: &Path, name: &str, backing: &Path) -> Result<String> {
    let Some(dir) = directory(&project.join("deployments"))? else {
        return Ok(name.into());
    };
    let qualified = format!("{name}-{}", native.file_name().unwrap().to_string_lossy());
    let read = |s: &str| unix::readlinkat(&dir, s, Vec::new());
    let expected = native.as_os_str().as_encoded_bytes();
    if read(&qualified).is_ok_and(|link| link.as_bytes() == expected) {
        return Ok(qualified);
    }
    if let Ok(link) = read(name)
        && link.as_bytes() != expected
    {
        let path = Path::new(
            std::str::from_utf8(link.as_bytes())
                .map_err(|_| conflict("invalid deployment link"))?,
        );
        if path.parent() == native.parent()
            && let Some(id) = path.file_name().and_then(|s| s.to_str())
            && id.len() == 17
            && id.starts_with('d')
            && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
            && let (Some(a), Some(b)) = (directory(path)?, directory(&backing.with_file_name(id))?)
            && identity(&a)? == identity(&b)?
            && unit::visible(path, &a)?
        {
            return Ok(qualified);
        }
    }
    Ok(name.into())
}

struct Layout<'a> {
    project: &'a Path,
    native: &'a Path,
    name: String,
    backing: PathBuf,
    unit: Unit,
}

impl<'a> Layout<'a> {
    fn new(project: &'a Path, native: &'a Path, name: &'a str) -> Result<Self> {
        if matches!(name, "" | "." | "..")
            || name.contains('/')
            || !project.is_absolute()
            || !native.is_absolute()
        {
            return Err(conflict("invalid deployment lookup"));
        }
        let parent = project
            .parent()
            .ok_or_else(|| conflict("missing project parent"))?;
        trusted(&directory(parent)?.ok_or_else(|| conflict("project parent unavailable"))?)?;
        let backing = parent
            .join(".deployments")
            .join(project.file_name().unwrap())
            .join("runtime")
            .join(native.file_name().unwrap());
        let unit = Unit::new(native, &backing)?;
        Ok(Self {
            project,
            native,
            name: lookup_name(project, native, name, &backing)?,
            backing,
            unit,
        })
    }

    fn verify(&self) -> Result<Owner> {
        if let Some(parent) = directory(self.native.parent().unwrap())? {
            trusted(&parent)?;
        }
        let owner = self.unit.owner()?;
        let from = directory(&self.backing)?;
        let to = directory(self.native)?;
        let mounted = match to.as_ref() {
            Some(f) => unit::visible(self.native, f)?,
            None => false,
        };
        if owner == Owner::New && from.is_none() && !mounted {
            return Ok(Owner::New);
        }
        if from.is_some() {
            for p in self.backing.ancestors().skip(1).take(3) {
                trusted(&directory(p)?.ok_or_else(|| conflict("missing backing parent"))?)?;
            }
        }
        match (owner, from, to) {
            (Owner::Host | Owner::Coordinator | Owner::Pending, Some(back), Some(live))
                if mounted && identity(&back)? == identity(&live)? =>
            {
                Ok(owner)
            }
            // Both the crash before systemctl enable and a stopped boot
            // mount can be retried. Never cover files written out of band.
            (Owner::Pending | Owner::Coordinator, Some(_), Some(live))
                if !mounted && vacant(&live)? =>
            {
                Ok(Owner::Pending)
            }
            (Owner::Pending, None, Some(live)) if !mounted && vacant(&live)? => Ok(Owner::Pending),
            _ => Err(conflict(
                "runtime, project backing and boot mount do not agree",
            )),
        }
    }

    fn lookup(&self, create: Option<(u32, u32)>) -> Result<Option<File>> {
        let project =
            directory(self.project)?.ok_or_else(|| conflict("project root is unavailable"))?;
        let mut made = false;
        if create.is_some() {
            match unix::mkdirat(&project, "deployments", Mode::from_raw_mode(0o755)) {
                Ok(()) => made = true,
                Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let dir = open_child_directory(&project, "deployments", false, 0)
            .map_err(|_| conflict("unsafe project deployment directory"))?;
        let Some(dir) = dir else {
            if create.is_some() {
                return Err(conflict("project deployment directory disappeared"));
            }
            return Ok(None);
        };
        if made && let Some((uid, gid)) = create {
            trusted(&dir)?;
            crate::deployment_files::fchown(&dir, uid, gid)
                .map_err(|_| conflict("cannot assign the new deployment lookup directory"))?;
        }
        match unix::readlinkat(&dir, self.name.as_str(), Vec::new()) {
            Ok(link) if link.as_bytes() == self.native.as_os_str().as_encoded_bytes() => {
                Ok(Some(dir))
            }
            Err(Errno::NOENT) => Ok(if create.is_some() { Some(dir) } else { None }),
            _ => Err(conflict("another entry owns the project deployment name")),
        }
    }

    fn publish(&self, lookup: &File) -> Result<()> {
        match unix::symlinkat(self.native, lookup, self.name.as_str()) {
            Ok(()) => lookup.sync_all()?,
            Err(Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        let current = self
            .lookup(None)?
            .ok_or_else(|| conflict("project lookup not visible"))?;
        if identity(&current)? != identity(lookup)? {
            return Err(conflict("project lookup changed"));
        }
        Ok(())
    }

    fn ensure(&self, uid: u32, gid: u32) -> Result<()> {
        let owner = self.verify()?;
        // A pre-migration native directory requires an explicit move with
        // live consumer checks. Never cover it with a new backing.
        if owner == Owner::New
            && let Some(dir) = directory(self.native)?
            && !vacant(&dir)?
        {
            return Ok(());
        }
        let lookup = self
            .lookup(Some((uid, gid)))?
            .ok_or_else(|| conflict("missing deployment lookup directory"))?;
        if matches!(owner, Owner::Host | Owner::Coordinator) {
            return self.publish(&lookup);
        }
        let parent = open_directory_path(self.native.parent().unwrap(), true, 0o755)
            .map_err(|_| conflict("invalid native deployment parent"))?
            .ok_or_else(|| conflict("missing native deployment parent"))?;
        trusted(&parent)?;
        let root = directory(self.project.parent().unwrap())?
            .ok_or_else(|| conflict("project parent disappeared"))?;
        trusted(&root)?;
        let deployments = private_child(&root, ".deployments")?;
        let slug = self.project.file_name().unwrap().to_str().unwrap();
        let project = private_child(&deployments, slug)?;
        let runtime = private_child(&project, "runtime")?;
        if identity(&runtime)?.0 != identity(&parent)?.0 {
            return Err(conflict(
                "deployment storage needs a local same-device backing",
            ));
        }
        let id = self.native.file_name().unwrap().to_str().unwrap();
        let target = open_child_directory(&parent, id, true, 0o755)
            .map_err(|_| conflict("unsafe deployment mountpoint"))?
            .ok_or_else(|| conflict("missing deployment mountpoint"))?;
        if !unit::visible(self.native, &target)? {
            if !vacant(&target)? {
                return Err(conflict("deployment mountpoint is occupied"));
            }
            if owner == Owner::New {
                self.unit.stage(&parent)?;
            }
            if directory(&self.backing)?.is_none() {
                unix::mkdirat(&runtime, id, Mode::from_raw_mode(0o755))?;
                let backing = directory(&self.backing)?
                    .ok_or_else(|| conflict("missing deployment backing"))?;
                unix::fchmod(&backing, Mode::from_raw_mode(0o755))?;
                runtime.sync_all()?;
            }
        }
        if self.verify()? != Owner::Pending {
            return Err(conflict("deployment preparation changed during setup"));
        }
        self.unit.enable()?;
        if self.verify()? != Owner::Coordinator {
            return Err(conflict("deployment mount is not visible"));
        }
        self.publish(&lookup)
    }

    fn verify_removal(&self) -> Result<Owner> {
        let owner = self.verify()?;
        if owner == Owner::Pending {
            return Err(conflict(
                "deployment mount setup is incomplete; retry apply before removal",
            ));
        }
        if owner == Owner::Coordinator {
            self.lookup(None)?;
        }
        if crate::storage::fs::mount_targets()
            .map_err(|_| conflict("cannot check nested mounts"))?
            .iter()
            .any(|m| {
                (m != self.native && m.starts_with(self.native)) || m.starts_with(&self.backing)
            })
        {
            return Err(conflict("deployment contains a separate mount"));
        }
        Ok(owner)
    }

    fn remove(&self) -> Result<Removal> {
        match self.verify_removal()? {
            Owner::New => return Ok(Removal::Native),
            Owner::Host => return Ok(Removal::Persistent),
            Owner::Coordinator => {}
            Owner::Pending => return Err(conflict("incomplete deployment mount")),
        }
        let back =
            directory(&self.backing)?.ok_or_else(|| conflict("deployment backing disappeared"))?;
        let original = identity(&back)?;
        drop(back);
        self.unit.disable()?;
        let old =
            directory(self.native)?.ok_or_else(|| conflict("missing deployment mountpoint"))?;
        if unit::visible(self.native, &old)? || !vacant(&old)? {
            return Err(conflict("unexpected directory below deployment mount"));
        }
        // Return the same tree to the normal no-follow runtime removal path.
        unix::renameat_with(
            unix::CWD,
            &self.backing,
            unix::CWD,
            self.native,
            RenameFlags::EXCHANGE,
        )?;
        let restored =
            directory(self.native)?.ok_or_else(|| conflict("missing original deployment"))?;
        if identity(&restored)? != original {
            return Err(conflict("deployment identity changed"));
        }
        fs::remove_dir(&self.backing)?;
        if let Some(dir) = self.lookup(None)? {
            unix::unlinkat(&dir, self.name.as_str(), AtFlags::empty())?;
            dir.sync_all()?;
        }
        Ok(Removal::Native)
    }
}

pub(super) fn ensure(
    project: &Path,
    native: &Path,
    name: &str,
    uid: u32,
    gid: u32,
) -> std::result::Result<(), ProtocolError> {
    Layout::new(project, native, name)
        .and_then(|l| l.ensure(uid, gid))
        .map_err(protocol)
}

pub(super) fn verify_removal(
    project: &Path,
    native: &Path,
    name: &str,
) -> std::result::Result<(), ProtocolError> {
    Layout::new(project, native, name)
        .and_then(|l| l.verify_removal())
        .map(|_| ())
        .map_err(protocol)
}

pub(super) fn remove(
    project: &Path,
    native: &Path,
    name: &str,
) -> std::result::Result<Removal, ProtocolError> {
    Layout::new(project, native, name)
        .and_then(|l| l.remove())
        .map_err(protocol)
}
