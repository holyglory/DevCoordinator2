//! Bind the existing absolute runtime path before any generation files are
//! written. The backing and boot recipe live under root-controlled parents.
//! The caller-writable project tree contains only a convenience symlink.
#[cfg(target_os = "linux")]
#[path = "legacy.rs"]
pub(super) mod legacy;
mod unit;

use crate::deployment_files::{open_child_directory, open_directory_path, remove_contents};
use devcoordinator2_api::{ErrorCode, ProtocolError};
use rustix::fs::{self as unix, AtFlags, Mode};
use rustix::io::Errno;
use std::fs::File;
use std::io::{self, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use unit::{Owner, Unit};

pub(super) enum Removal {
    Native,
    Persistent,
    EmptyNative(File),
}

/// Pin ownership before component shutdown and Git cleanup, which can take
/// time. A second preflight must still resolve to these exact directories.
pub(super) struct RemovalProof {
    owner: Owner,
    binding: Option<PinnedBinding>,
}

struct PinnedBinding {
    name: String,
    parent: File,
    backing: File,
    // Keep only the mounted identity: an open native handle would prevent
    // systemd from unmounting it. The source backing remains pinned instead.
    native: ((u64, u64), String),
    lookup: Option<File>,
}

impl RemovalProof {
    fn matches(&self, current: &Self) -> Result<()> {
        let unchanged = match (&self.binding, &current.binding) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.name == b.name
                    && same_directory(&a.parent, &b.parent)?
                    && same_directory(&a.backing, &b.backing)?
                    && a.native == b.native
                    && same_lookup(&a.lookup, &b.lookup)?
            }
            _ => false,
        };
        if self.owner != current.owner || !unchanged {
            return Err(conflict("deployment storage changed during removal"));
        }
        Ok(())
    }
}

fn same_directory(a: &File, b: &File) -> Result<bool> {
    Ok(identity(a)? == identity(b)? && unit::mount_id(a)? == unit::mount_id(b)?)
}

fn same_lookup(a: &Option<File>, b: &Option<File>) -> Result<bool> {
    match (a, b) {
        (None, None) => Ok(true),
        (Some(a), Some(b)) => same_directory(a, b),
        _ => Ok(false),
    }
}

fn empty_unmounted(native: &Path) -> Result<File> {
    let dir = directory(native)?.ok_or_else(|| conflict("missing deployment mountpoint"))?;
    if unit::visible(native, &dir)? || !vacant(&dir)? {
        return Err(conflict("unexpected directory below deployment mount"));
    }
    Ok(dir)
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

    fn no_nested_mounts(&self) -> Result<()> {
        if crate::storage::fs::mount_targets()
            .map_err(|_| conflict("cannot check nested mounts"))?
            .iter()
            .any(|m| {
                (m != self.native && m.starts_with(self.native)) || m.starts_with(&self.backing)
            })
        {
            return Err(conflict("deployment contains a separate mount"));
        }
        Ok(())
    }

    fn verify_removal(&self) -> Result<RemovalProof> {
        let owner = self.verify()?;
        if owner == Owner::Pending {
            return Err(conflict(
                "deployment mount setup is incomplete; retry apply before removal",
            ));
        }
        let binding = if owner == Owner::Coordinator {
            let parent = directory(self.backing.parent().unwrap())?
                .ok_or_else(|| conflict("deployment backing parent disappeared"))?;
            let backing = directory(&self.backing)?
                .ok_or_else(|| conflict("deployment backing disappeared"))?;
            let native = directory(self.native)?
                .ok_or_else(|| conflict("deployment mountpoint disappeared"))?;
            if identity(&backing)? != identity(&native)? || !unit::visible(self.native, &native)? {
                return Err(conflict("deployment binding changed during preflight"));
            }
            Some(PinnedBinding {
                name: self.name.clone(),
                parent,
                backing,
                native: (identity(&native)?, unit::mount_id(&native)?),
                lookup: self.lookup(None)?,
            })
        } else {
            None
        };
        self.no_nested_mounts()?;
        Ok(RemovalProof { owner, binding })
    }

    fn verify_detached(&self, pinned: &PinnedBinding, native: &File) -> Result<()> {
        let parent = directory(self.backing.parent().unwrap())?
            .ok_or_else(|| conflict("deployment backing parent disappeared"))?;
        let backing =
            directory(&self.backing)?.ok_or_else(|| conflict("deployment backing disappeared"))?;
        let current = empty_unmounted(self.native)?;
        if self.verify()? != Owner::Pending
            || !same_directory(&pinned.parent, &parent)?
            || !same_directory(&pinned.backing, &backing)?
            || !same_directory(native, &current)?
            || !same_lookup(&pinned.lookup, &self.lookup(None)?)?
        {
            return Err(conflict("detached deployment storage changed"));
        }
        self.no_nested_mounts()
    }

    fn remove(&self, proof: &RemovalProof) -> Result<Removal> {
        let current = self.verify_removal()?;
        proof.matches(&current)?;
        match current.owner {
            Owner::New => return Ok(Removal::Native),
            Owner::Host => return Ok(Removal::Persistent),
            Owner::Coordinator => {}
            Owner::Pending => return Err(conflict("incomplete deployment mount")),
        }
        let pinned = proof
            .binding
            .as_ref()
            .ok_or_else(|| conflict("missing authenticated deployment binding"))?;
        self.unit.disable()?;
        let native = empty_unmounted(self.native)?;
        self.verify_detached(pinned, &native)?;
        // ReadWritePaths can put these parents on distinct kernel mounts even
        // when st_dev agrees. Clear only the pinned, authenticated backing;
        // never move it across parents or rediscover it after detachment.
        remove_contents(&pinned.backing)
            .map_err(|_| conflict("cannot clear authenticated deployment backing"))?;
        self.verify_detached(pinned, &native)?;
        if !vacant(&pinned.backing)? {
            return Err(conflict("deployment backing is not empty"));
        }
        unix::unlinkat(
            &pinned.parent,
            self.backing.file_name().unwrap(),
            AtFlags::REMOVEDIR,
        )?;
        pinned.parent.sync_all()?;
        let lookup = self.lookup(None)?;
        if !same_lookup(&pinned.lookup, &lookup)? {
            return Err(conflict("project deployment lookup changed"));
        }
        if let Some(dir) = lookup {
            unix::unlinkat(&dir, self.name.as_str(), AtFlags::empty())?;
            dir.sync_all()?;
        }
        // Until this point, a failed/interrupted request retains the exact
        // recipe: Pending remains fail-closed for removal and apply can restore
        // the binding. Unowned detached storage never acquires that authority.
        self.unit.retire()?;
        Ok(Removal::EmptyNative(native))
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
) -> std::result::Result<RemovalProof, ProtocolError> {
    Layout::new(project, native, name)
        .and_then(|l| l.verify_removal())
        .map_err(protocol)
}

pub(super) fn remove(
    project: &Path,
    native: &Path,
    name: &str,
    proof: &RemovalProof,
) -> std::result::Result<Removal, ProtocolError> {
    Layout::new(project, native, name)
        .and_then(|l| l.remove(proof))
        .map_err(protocol)
}

// These unprivileged cases cover the identity/empty-directory boundary. The
// root acceptance journey owns real systemd mounts, shutdown and Git cleanup.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::deployment_files::DeploymentFiles;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn proof(root: &Path) -> RemovalProof {
        let native = directory(&root.join("native")).unwrap().unwrap();
        RemovalProof {
            owner: Owner::Coordinator,
            binding: Some(PinnedBinding {
                name: "web".into(),
                parent: directory(root).unwrap().unwrap(),
                backing: directory(&root.join("backing")).unwrap().unwrap(),
                native: (identity(&native).unwrap(), unit::mount_id(&native).unwrap()),
                lookup: directory(&root.join("lookup")).unwrap(),
            }),
        }
    }

    #[test]
    fn removal_refuses_replaced_directories_after_preflight() {
        for name in ["backing", "native", "lookup"] {
            let root = tempdir().unwrap();
            for child in ["backing", "native", "lookup"] {
                fs::create_dir(root.path().join(child)).unwrap();
            }
            let original = proof(root.path());
            original.matches(&proof(root.path())).unwrap();
            let path = root.path().join(name);
            let retained = root.path().join("retained");
            fs::write(path.join("keep"), b"original").unwrap();
            fs::rename(&path, &retained).unwrap();
            fs::create_dir(&path).unwrap();
            fs::write(path.join("keep"), b"replacement").unwrap();
            assert!(original.matches(&proof(root.path())).is_err(), "{name}");
            assert_eq!(fs::read(retained.join("keep")).unwrap(), b"original");
            assert_eq!(fs::read(path.join("keep")).unwrap(), b"replacement");
        }
    }

    #[test]
    fn removal_refuses_changed_owner_mount_or_lookup_name() {
        let root = tempdir().unwrap();
        for child in ["backing", "native", "lookup"] {
            fs::create_dir(root.path().join(child)).unwrap();
        }
        let original = proof(root.path());
        for owner in [Owner::New, Owner::Host, Owner::Pending] {
            let mut changed = proof(root.path());
            changed.owner = owner;
            assert!(original.matches(&changed).is_err());
        }
        let mut changed = proof(root.path());
        changed
            .binding
            .as_mut()
            .unwrap()
            .native
            .1
            .push_str("-other");
        assert!(original.matches(&changed).is_err());
        let mut changed = proof(root.path());
        changed.binding.as_mut().unwrap().name = "other".into();
        assert!(original.matches(&changed).is_err());
        let mut changed = proof(root.path());
        changed.binding.as_mut().unwrap().lookup = None;
        assert!(original.matches(&changed).is_err());
    }

    #[test]
    fn detached_native_requires_an_empty_nofollow_directory() {
        let root = tempdir().unwrap();
        let native = root.path().join("native");
        fs::create_dir(&native).unwrap();
        empty_unmounted(&native).unwrap();
        fs::write(native.join("keep"), b"unrelated").unwrap();
        assert!(empty_unmounted(&native).is_err());
        let retained = root.path().join("retained");
        fs::rename(&native, &retained).unwrap();
        symlink(&retained, &native).unwrap();
        assert!(empty_unmounted(&native).is_err());
        assert_eq!(fs::read(retained.join("keep")).unwrap(), b"unrelated");
    }

    #[test]
    fn final_native_cleanup_preserves_late_files_and_replaced_paths() {
        let root = tempdir().unwrap();
        let files =
            DeploymentFiles::new(root.path().join("deployments"), root.path().join("secrets"));
        let id = "d1111111111111111";
        let native = files.deployment_dir(id).unwrap();
        fs::create_dir_all(&native).unwrap();
        let pinned = empty_unmounted(&native).unwrap();
        fs::write(native.join("keep"), b"late write").unwrap();
        assert!(files.cleanup_empty_runtime_files(id, &pinned).is_err());
        assert_eq!(fs::read(native.join("keep")).unwrap(), b"late write");
        let retained = native.with_file_name("retained");
        fs::rename(&native, &retained).unwrap();
        fs::create_dir(&native).unwrap();
        assert!(files.cleanup_empty_runtime_files(id, &pinned).is_err());
        assert!(native.is_dir());
        fs::remove_dir(&native).unwrap();
        symlink(&retained, &native).unwrap();
        assert!(files.cleanup_empty_runtime_files(id, &pinned).is_err());
        assert!(native.is_symlink());
        assert_eq!(fs::read(retained.join("keep")).unwrap(), b"late write");
        fs::remove_file(&native).unwrap();
        fs::rename(&retained, &native).unwrap();
        fs::remove_file(native.join("keep")).unwrap();
        files.cleanup_empty_runtime_files(id, &pinned).unwrap();
        assert!(!native.exists());
    }
}
