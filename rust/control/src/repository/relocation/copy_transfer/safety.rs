//! Identity-based alias inspection supplements the existing path-based guard.
//! Deleted hardlink names and bind-mount names cannot hide an open writer.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStringExt;

fn read(path: &Path) -> Result<Option<String>, ProtocolError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(_) => {
            return Err(fail(
                "complete copy process or mount inspection is unavailable",
            ));
        }
    };
    read_opened(path, file)
}

fn read_opened(path: &Path, file: File) -> Result<Option<String>, ProtocolError> {
    let mut content = String::new();
    if let Err(error) = file.take(16_777_217).read_to_string(&mut content) {
        // An open proc FD remains bound to the original task. Linux returns
        // ESRCH when that task exits between open and read; no live process
        // was left uninspected. Permission and other errors still fail closed.
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        let kind = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| matches!(*name, "stat" | "maps" | "mountinfo"))
            .unwrap_or("unknown");
        return Err(
            fail("copy process or mount evidence cannot be read").with_detail(format!(
                "kernel_file={kind}; io_kind={:?}; os_error={:?}",
                error.kind(),
                error.raw_os_error()
            )),
        );
    }
    if content.len() > 16_777_216 {
        return Err(fail("copy process or mount inspection exceeded its bound"));
    }
    Ok(Some(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proc_fd_whose_exact_task_exited_is_not_an_incomplete_live_scan() {
        for kind in ["stat", "maps"] {
            let mut child = std::process::Command::new("/usr/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap();
            let path = PathBuf::from(format!("/proc/{}/{kind}", child.id()));
            let file = File::open(&path).unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(
                read_opened(&path, file)
                    .unwrap()
                    .is_none_or(|value| value.is_empty())
            );
        }
        let temporary = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temporary.path(), [0xff]).unwrap();
        assert!(
            read_opened(temporary.path(), File::open(temporary.path()).unwrap()).is_err(),
            "invalid live evidence must remain blocking"
        );
    }
}

fn decode(value: &str) -> Result<PathBuf, ProtocolError> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if index + 3 >= bytes.len()
                || !bytes[index + 1..=index + 3]
                    .iter()
                    .all(|byte| (b'0'..=b'7').contains(byte))
            {
                return Err(fail("kernel mount path encoding is invalid"));
            }
            let number = (bytes[index + 1] - b'0') as u16 * 64
                + (bytes[index + 2] - b'0') as u16 * 8
                + (bytes[index + 3] - b'0') as u16;
            if number == 0 || number > 255 {
                return Err(fail("kernel mount path encoding is invalid"));
            }
            decoded.push(number as u8);
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    if !path.is_absolute() {
        return Err(fail("kernel mount path is not absolute"));
    }
    Ok(path)
}

#[derive(Clone)]
struct Mount {
    device: String,
    root: PathBuf,
    target: PathBuf,
}

const CHECKOUT_ALIAS: &str = "another mount namespace or alias still exposes this checkout";

enum MountExposure {
    Clear,
    AncestorAlias,
}

/// An existing checkout bind can be retargeted only when every namespace
/// exposes its backing data through the declared binding or the backing path.
/// This includes bindings of individual files under the checkout.
pub(in super::super) fn check_checkout_mount_aliases(
    device: &str,
    root: &Path,
    backing: &Path,
    active: &Path,
    revalidate: impl Fn() -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    if let MountExposure::AncestorAlias = inspect_aliases(device, root, backing, active)? {
        // A temporary namespace may have mounted a wider tree. Require the
        // same binding and a complete, independent clear observation once.
        revalidate()?;
        if let MountExposure::AncestorAlias = inspect_aliases(device, root, backing, active)? {
            return Err(fail(CHECKOUT_ALIAS));
        }
        // A clear scan of the original tree cannot authorize a different
        // directory or binding installed while we were walking namespaces.
        revalidate()?;
    }
    Ok(())
}

fn inspect_aliases(
    device: &str,
    root: &Path,
    backing: &Path,
    active: &Path,
) -> Result<MountExposure, ProtocolError> {
    let mut inspected = BTreeSet::new();
    let mut exposure = MountExposure::Clear;
    for process in
        std::fs::read_dir("/proc").map_err(|_| fail("mount namespace inventory unavailable"))?
    {
        let process = process.map_err(|_| fail("mount namespace inventory incomplete"))?;
        if process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let directory = process.path();
        let ns = match std::fs::metadata(directory.join("ns/mnt")) {
            Ok(m) => (m.dev(), m.ino()),
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(_) => return Err(fail("mount namespace identity could not be inspected")),
        };
        if inspected.contains(&ns) {
            continue;
        }
        let Some(content) = read(&directory.join("mountinfo"))? else {
            continue;
        };
        for mount in mounts(&content)?.iter().filter(|m| m.device == device) {
            if let Ok(relative) = root.strip_prefix(&mount.root) {
                let observed = mount.target.join(relative);
                if observed != backing && observed != active {
                    #[cfg(test)]
                    super::test_fault::alias_observed(&mount.target);
                    if relative.as_os_str().is_empty() {
                        return Err(fail(CHECKOUT_ALIAS));
                    }
                    // Finish the scan. A direct or nested alias, or missing
                    // evidence in any namespace, must still block this pass.
                    exposure = MountExposure::AncestorAlias;
                }
            } else if mount.root.starts_with(root) {
                return Err(fail("a bind mount still exposes part of this checkout"));
            }
        }
        inspected.insert(ns);
    }
    Ok(exposure)
}

fn mounts(content: &str) -> Result<Vec<Mount>, ProtocolError> {
    content
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 6 {
                return Some(Err(fail("kernel mount record is incomplete")));
            }
            // Namespace handles are kernel pseudo-files, not directory-tree
            // aliases. Their synthetic roots intentionally are not paths.
            if fields
                .iter()
                .position(|field| *field == "-")
                .and_then(|index| fields.get(index + 1))
                == Some(&"nsfs")
            {
                return None;
            }
            Some((|| {
                Ok(Mount {
                    device: fields[2].into(),
                    root: decode(fields[3])?,
                    target: decode(fields[4])?,
                })
            })())
        })
        .collect()
}

#[derive(PartialEq, Eq)]
struct TerminalMount {
    identity: String,
    device: String,
    root: PathBuf,
    record: String,
}

fn terminal_mount(source: &Path) -> Result<(File, TerminalMount), ProtocolError> {
    let directory = crate::storage::fs::open_directory(source)
        .map_err(|_| fail("terminal IPC source unavailable"))?;
    let metadata = directory
        .metadata()
        .map_err(|_| fail("terminal IPC source unavailable"))?;
    let identity = open_directory_identity(&directory, &metadata)?;
    let device = format!(
        "{}:{}",
        libc::major(metadata.dev()),
        libc::minor(metadata.dev())
    );
    // Pin the actual mount selected by this directory, including its options.
    // A replacement can have the same path and device as the original.
    let id = super::super::mounted::directory_mount_id(&directory)?;
    let own = read(Path::new("/proc/self/mountinfo"))?
        .ok_or_else(|| fail("mount namespace unavailable"))?;
    let mut records = own
        .lines()
        .filter(|line| line.split_whitespace().next() == Some(id.as_str()));
    let record = records
        .next()
        .ok_or_else(|| fail("source filesystem mount unavailable"))?;
    let mount = mounts(record)?
        .pop()
        .filter(|mount| records.next().is_none() && mount.device == device)
        .ok_or_else(|| fail("source filesystem mount unavailable"))?;
    let root = mount.root.join(
        source
            .strip_prefix(&mount.target)
            .map_err(|_| fail("source mount binding invalid"))?,
    );
    let observation = TerminalMount {
        identity,
        device,
        root,
        record: record.to_owned(),
    };
    Ok((directory, observation))
}

/// Reuse the existing complete mount-namespace alias guard for preservation
/// of terminal runtime IPC. This does not change copy-retirement semantics.
pub(in super::super) fn ensure_terminal_ipc_mounts(source: &Path) -> Result<(), ProtocolError> {
    // Keep the original mount alive through both scans and rechecks. Linux
    // can recycle its ID immediately after the last open handle is closed.
    let (_pin, original) = terminal_mount(source)?;
    check_checkout_mount_aliases(&original.device, &original.root, source, source, || {
        let (_current, observed) = terminal_mount(source)?;
        if observed != original {
            return Err(fail(
                "terminal IPC source or mount changed during inspection",
            ));
        }
        Ok(())
    })
}

pub(super) fn ensure(
    roots: &[PathBuf],
    manifests: &[&tree::Manifest],
) -> Result<(), ProtocolError> {
    crate::storage::ensure_relocation_inactive(roots)?;
    let mut objects = BTreeSet::new();
    for manifest in manifests {
        objects.extend(manifest.objects()?);
    }
    let mapped_objects = objects
        .iter()
        .map(|(device, inode)| ((libc::major(*device), libc::minor(*device)), *inode))
        .collect::<BTreeSet<_>>();
    let own_mounts = mounts(
        &read(Path::new("/proc/self/mountinfo"))?
            .ok_or_else(|| fail("copy mount namespace is unavailable"))?,
    )?;
    let mut protected = Vec::new();
    for root in roots {
        let metadata = std::fs::metadata(root)
            .map_err(|_| fail("protected copy root metadata unavailable"))?;
        let device = format!(
            "{}:{}",
            libc::major(metadata.dev()),
            libc::minor(metadata.dev())
        );
        let mounted = own_mounts
            .iter()
            .filter(|mount| mount.device == device && root.starts_with(&mount.target))
            .max_by_key(|mount| mount.target.components().count())
            .ok_or_else(|| fail("protected copy filesystem mount could not be resolved"))?;
        let relative = root
            .strip_prefix(&mounted.target)
            .map_err(|_| fail("protected copy filesystem path is invalid"))?;
        protected.push((device, mounted.root.join(relative)));
    }
    let own = std::process::id();
    let mut namespaces = BTreeMap::<(u64, u64), Vec<Mount>>::new();
    let mut inspected = 0_u64;
    for process in std::fs::read_dir("/proc")
        .map_err(|_| fail("complete copy process inspection unavailable"))?
    {
        let process = process.map_err(|_| fail("copy process inventory changed unexpectedly"))?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let root = process.path();
        let Some(status) = read(&root.join("stat"))? else {
            continue;
        };
        let (_, fields) = status
            .rsplit_once(')')
            .ok_or_else(|| fail("copy process lifecycle evidence is invalid"))?;
        let fields = fields.split_whitespace().collect::<Vec<_>>();
        let state = fields
            .first()
            .ok_or_else(|| fail("copy process lifecycle evidence is incomplete"))?;
        let flags = fields
            .get(6)
            .ok_or_else(|| fail("copy process flags are incomplete"))?
            .parse::<u64>()
            .map_err(|_| fail("copy process flags are invalid"))?;
        // Kernel threads have no userspace files or mount namespace. Zombies
        // have already released their open-file table. Distinguish these from
        // an unreadable live process, which remains a verification failure.
        if flags & 0x0020_0000 != 0 || matches!(*state, "Z" | "X" | "x") {
            continue;
        }
        if let Ok(namespace) = std::fs::metadata(root.join("ns/mnt")) {
            let key = (namespace.dev(), namespace.ino());
            if let std::collections::btree_map::Entry::Vacant(entry) = namespaces.entry(key)
                && let Some(content) = read(&root.join("mountinfo"))?
            {
                entry.insert(mounts(&content)?);
            }
        } else if root.exists() && root.join("mountinfo").exists() {
            return Err(fail("complete copy mount namespace inspection unavailable"));
        }
        if pid == own {
            continue;
        }
        let mut links = vec![root.join("cwd"), root.join("exe"), root.join("root")];
        match std::fs::read_dir(root.join("fd")) {
            Ok(files) => {
                for file in files {
                    match file {
                        Ok(file) => links.push(file.path()),
                        Err(error)
                            if error.kind() == std::io::ErrorKind::NotFound
                                || error.raw_os_error() == Some(libc::ESRCH) => {}
                        Err(_) => return Err(fail("copy file descriptor inventory is incomplete")),
                    }
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(_) => return Err(fail("copy file descriptor inventory is incomplete")),
        }
        for link in links {
            inspected += 1;
            if inspected > 2_000_000 {
                return Err(fail("complete copy process inspection exceeded its bound"));
            }
            match std::fs::metadata(&link) {
                Ok(metadata) if objects.contains(&(metadata.dev(), metadata.ino())) => {
                    return Err(fail(
                        "an open process handle or filesystem alias still uses the protected copy",
                    ));
                }
                Ok(_) => {}
                Err(error)
                    if error.raw_os_error() == Some(libc::ESRCH)
                        || matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                        ) => {}
                Err(_) => {
                    return Err(fail(
                        "copy file descriptor identity inspection is incomplete",
                    ));
                }
            }
        }
        if let Some(content) = read(&root.join("maps"))? {
            for line in content.lines() {
                let fields = line.split_whitespace().take(5).collect::<Vec<_>>();
                if fields.len() != 5 {
                    return Err(fail("copy mapped-file inspection is incomplete"));
                }
                let inode = fields[4]
                    .parse::<u64>()
                    .map_err(|_| fail("copy mapped-file identity is invalid"))?;
                let Some((major, minor)) = fields[3].split_once(':') else {
                    return Err(fail("copy mapped-file device is invalid"));
                };
                let device = (
                    u32::from_str_radix(major, 16)
                        .map_err(|_| fail("copy mapped-file device is invalid"))?,
                    u32::from_str_radix(minor, 16)
                        .map_err(|_| fail("copy mapped-file device is invalid"))?,
                );
                if inode != 0 && mapped_objects.contains(&(device, inode)) {
                    return Err(fail("a mapped process file still uses the protected copy"));
                }
            }
        }
    }
    for mount in namespaces.values().flatten() {
        if protected
            .iter()
            .any(|(device, path)| &mount.device == device && mount.root.starts_with(path))
        {
            return Err(fail("a mounted alias bypasses private copy custody"));
        }
    }
    Ok(())
}
