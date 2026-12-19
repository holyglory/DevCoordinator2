//! A registered checkout may be an existing, persistent directory bind. Its
//! contents stay on the backing drive when the operator changes the mountpoint.
use super::*;
use crate::storage::{self, native::persistent_checkout_bind};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Binding {
    backing: PathBuf,
    identity: String,
    old_parent: String,
    new_parent: String,
    declaration: String,
    mount_policy: String,
    device: String,
    filesystem_root: PathBuf,
}

pub(super) fn directory_mount_id(directory: &std::fs::File) -> Result<String, ProtocolError> {
    use std::os::fd::AsRawFd;
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", directory.as_raw_fd()))
        .map_err(|_| blocked("checkout mount identity is unavailable"))?;
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:").map(str::trim))
        .map(str::to_owned)
        .ok_or_else(|| blocked("checkout mount identity is unavailable"))
}

struct MountedDirectory {
    // The open directory pins this mount ID even after a lazy detach.
    // Never persist the ID across an authorized retarget.
    directory: std::fs::File,
    id: String,
    topology: (String, PathBuf, String),
}

fn mounted_directory(target: &Path) -> Result<MountedDirectory, ProtocolError> {
    // A service namespace can have more than one row for this path (e.g. a
    // systemd automount plus its service-specific remount). Match the mount
    // selected by an actual open directory handle, not the first textual row.
    let directory = storage::fs::open_directory(target)?;
    let mount_id = directory_mount_id(&directory)?;
    let lines = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|_| blocked("checkout mount topology is unavailable"))?;
    let mut result = None;
    for line in lines.lines() {
        let Some((mount, filesystem)) = line.split_once(" - ") else {
            return Err(blocked("checkout mount topology is incomplete"));
        };
        let parts: Vec<_> = mount.split_whitespace().collect();
        let fs: Vec<_> = filesystem.split_whitespace().collect();
        if parts.len() < 6 || fs.len() < 3 {
            return Err(blocked("checkout mount topology is incomplete"));
        }
        if parts[0] != mount_id
            || Path::new(&storage::fs::unescape_mount(parts[4])) != target
            || fs[0] == "autofs"
        {
            continue;
        }
        if result.is_some() || (!fs[1].starts_with("/dev/") && fs[0] != "tmpfs") {
            return Err(blocked("checkout requires a single local directory bind"));
        }
        let root = PathBuf::from(storage::fs::unescape_mount(parts[3]));
        if !root.is_absolute() || root == Path::new("/") {
            return Err(blocked(
                "cannot relocate a complete filesystem as a checkout bind",
            ));
        }
        result = Some((
            parts[2].to_owned(),
            root,
            storage::hash(format!("{}\0{}\0{}", parts[5], fs[0], fs[2]).as_bytes()),
        ));
    }
    Ok(MountedDirectory {
        directory,
        id: mount_id,
        topology: result.ok_or_else(|| {
            blocked("the registered checkout is not mounted at the required endpoint")
        })?,
    })
}

#[derive(Eq, PartialEq, Serialize)]
struct VolumeMount {
    backing: PathBuf,
    declaration: String,
    identity: String,
    topology: (String, PathBuf, String),
}

/// A Compose-owned local volume can itself be a persistent bind. Pin its
/// mounted directory and policy, then hash the same directory through the
/// backing path with the ordinary no-cross-mount traversal.
pub(super) fn volume_payload(path: &Path) -> Result<String, ProtocolError> {
    let targets = storage::fs::mount_targets()?;
    if !targets.iter().any(|entry| entry == path) {
        return super::preserved_payload_fingerprint(path);
    }

    fn witness(path: &Path) -> Result<VolumeMount, ProtocolError> {
        let (source, declaration) = persistent_checkout_bind(path)?.ok_or_else(|| {
            blocked("mounted named volume requires its existing persistent local bind")
        })?;
        let identity = directory_identity(path)?;
        if path.starts_with(&source)
            || source.starts_with(path)
            || directory_identity(&source)? != identity
            || storage::fs::mount_targets()?
                .iter()
                .any(|entry| entry != path && entry.starts_with(path))
        {
            return Err(blocked(
                "named volume mount and backing must select the same unshadowed directory",
            ));
        }
        Ok(VolumeMount {
            backing: source,
            declaration,
            identity,
            topology: mounted_directory(path)?.topology,
        })
    }

    let before = witness(path)?;
    let content = super::preserved_payload_fingerprint(&before.backing)?;
    if witness(path)? != before {
        return Err(blocked(
            "named volume mount changed during payload verification",
        ));
    }
    let bytes = serde_json::to_vec(&("persistent-compose-volume-v1", before, content))
        .map_err(|_| blocked("named volume mount proof is unavailable"))?;
    Ok(storage::hash(&bytes))
}

fn parent(path: &Path) -> Result<&Path, ProtocolError> {
    path.parent()
        .ok_or_else(|| blocked("checkout bind endpoint has no parent"))
}

impl Binding {
    pub(super) fn backing(&self) -> &Path {
        &self.backing
    }

    pub(super) fn capture(old: &Path, new: &Path) -> Result<Option<Self>, ProtocolError> {
        if !storage::fs::mount_targets()?.iter().any(|p| p == old) {
            return Ok(None);
        }
        let (backing, declaration) = persistent_checkout_bind(old)?.ok_or_else(|| {
            blocked("a mounted checkout needs its existing root-owned local fstab bind declaration")
        })?;
        if [old, new]
            .iter()
            .any(|path| path.starts_with(&backing) || backing.starts_with(path))
        {
            return Err(blocked(
                "checkout endpoints overlap the permanent backing directory",
            ));
        }
        let (device, filesystem_root, mount_policy) = mounted_directory(old)?.topology;
        let bound = Self {
            identity: directory_identity(&backing)?,
            backing,
            declaration,
            mount_policy,
            device,
            filesystem_root,
            old_parent: directory_identity(parent(old)?)?,
            new_parent: directory_identity(parent(new)?)?,
        };
        bound.validate(old, new, false)?;
        Ok(Some(bound))
    }

    pub(super) fn validate(
        &self,
        old: &Path,
        new: &Path,
        moved: bool,
    ) -> Result<(), ProtocolError> {
        let (active, inactive) = if moved { (new, old) } else { (old, new) };
        let inspect = || self.validate_binding(old, new, active, inactive);
        let original = inspect()?;
        super::copy_transfer::safety::check_checkout_mount_aliases(
            &self.device,
            &self.filesystem_root,
            &self.backing,
            active,
            None,
            || {
                if inspect()?.id != original.id {
                    return Err(blocked("checkout bind was replaced during inspection"));
                }
                Ok(())
            },
        )
    }

    fn validate_binding(
        &self,
        old: &Path,
        new: &Path,
        active: &Path,
        inactive: &Path,
    ) -> Result<MountedDirectory, ProtocolError> {
        if directory_identity(parent(old)?)? != self.old_parent
            || directory_identity(parent(new)?)? != self.new_parent
            || directory_identity(&self.backing)? != self.identity
            || directory_identity(active)? != self.identity
        {
            return Err(blocked("checkout bind parent or backing directory changed"));
        }
        if !persistent_checkout_bind(active)?
            .is_some_and(|(source, options)| source == self.backing && options == self.declaration)
            || persistent_checkout_bind(inactive)?.is_some()
        {
            return Err(blocked(
                "the persistent bind must select only the prepared endpoint with its original policy",
            ));
        }
        let mount = mounted_directory(active)?;
        let metadata = mount
            .directory
            .metadata()
            .map_err(|_| blocked("checkout bind identity is unavailable"))?;
        if open_directory_identity(&mount.directory, &metadata)? != self.identity {
            return Err(blocked("checkout bind parent or backing directory changed"));
        }
        let (device, root, policy) = &mount.topology;
        if device != &self.device || root != &self.filesystem_root || policy != &self.mount_policy {
            return Err(blocked(
                "checkout bind is using different backing storage or mount options",
            ));
        }
        Ok(mount)
    }
}

pub(super) fn inactive(
    affected: &[PathBuf],
    bind: Option<&Binding>,
    old: &Path,
    new: &Path,
    moved: bool,
) -> Result<(), ProtocolError> {
    let Some(bind) = bind else {
        return storage::ensure_relocation_inactive(affected);
    };
    bind.validate(old, new, moved)?;
    let mut paths = affected.to_vec();
    paths.push(bind.backing.clone());
    // Exempt only the one validated persistent mount. Nested mounts, backing
    // aliases in another namespace, and active processes still block the move.
    storage::ensure_relocation_inactive_except_mount(&paths, Some(if moved { new } else { old }))
}
