//! Opt-in proof that every link to an adopted generated inode is in this tree.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const MAX_PINNED_HARDLINKS: usize = 16_384;
const MAX_REVIEWED_INODES: usize = 65_536;
type Identity = (u64, u64);
type Snapshot = [i128; 11];

fn snapshot(stat: &unix::Stat) -> Snapshot {
    [
        stat.st_dev as i128,
        stat.st_ino as i128,
        stat.st_mode as i128,
        stat.st_uid as i128,
        stat.st_gid as i128,
        stat.st_nlink as i128,
        stat.st_size as i128,
        stat.st_mtime as i128,
        stat.st_mtime_nsec as i128,
        stat.st_ctime as i128,
        stat.st_ctime_nsec as i128,
    ]
}

struct MeasuredInode {
    // Shared names need a stable inode across separate unlink operations.
    hardlink: Option<File>,
    expected: Snapshot,
    names: usize,
    entries: Option<BTreeMap<OsString, Identity>>,
}

/// The root and multiply linked files are pinned. A fresh no-follow walk
/// revalidates the names and snapshots of all other inodes under that root.
pub struct LinkClosure {
    root: File,
    inodes: BTreeMap<Identity, MeasuredInode>,
    pinned_hardlinks: usize,
}

fn file_stat(file: &File) -> Result<unix::Stat, ProtocolError> {
    unix::fstat(file).map_err(|_| unavailable("hardlink_metadata_unavailable"))
}

fn pin_name(
    parent: &File,
    name: &std::ffi::OsStr,
    stat: &unix::Stat,
) -> Result<File, ProtocolError> {
    let file = File::from(
        unix::openat(
            parent,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| blocked("hardlink_pin_unavailable"))?,
    );
    if snapshot(&file_stat(&file)?) != snapshot(stat) {
        return Err(blocked("directory_changed"));
    }
    Ok(file)
}

impl LinkClosure {
    pub(super) fn new(root: &File) -> Result<Self, ProtocolError> {
        let mut value = Self {
            root: root
                .try_clone()
                .map_err(|_| unavailable("hardlink_pin_unavailable"))?,
            inodes: BTreeMap::new(),
            pinned_hardlinks: 0,
        };
        let stat = file_stat(root)?;
        value.directory(root, &stat)?;
        Ok(value)
    }

    fn insert(&mut self, stat: &unix::Stat, hardlink: Option<File>) -> Result<(), ProtocolError> {
        if self.inodes.len() >= MAX_REVIEWED_INODES {
            return Err(blocked("hardlink_review_limit"));
        }
        let inode = MeasuredInode {
            hardlink,
            expected: snapshot(stat),
            names: 1,
            entries: (unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::Directory)
                .then(BTreeMap::new),
        };
        if self
            .inodes
            .insert((stat.st_dev, stat.st_ino), inode)
            .is_some()
        {
            return Err(blocked("directory_changed"));
        }
        Ok(())
    }

    pub(super) fn directory(
        &mut self,
        directory: &File,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        if snapshot(&file_stat(directory)?) != snapshot(stat) {
            return Err(blocked("directory_changed"));
        }
        self.insert(stat, None)
    }

    pub(super) fn record_name(
        &mut self,
        parent: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        let parent = file_stat(parent)?;
        let entries = self
            .inodes
            .get_mut(&(parent.st_dev, parent.st_ino))
            .and_then(|inode| inode.entries.as_mut())
            .ok_or_else(|| blocked("directory_changed"))?;
        if entries
            .insert(name.to_owned(), (stat.st_dev, stat.st_ino))
            .is_some()
        {
            return Err(blocked("directory_changed"));
        }
        Ok(())
    }

    pub(super) fn entry(
        &mut self,
        parent: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        if let Some(inode) = self.inodes.get_mut(&(stat.st_dev, stat.st_ino)) {
            let file = inode
                .hardlink
                .as_ref()
                .ok_or_else(|| blocked("activity_changed"))?;
            if inode.expected != snapshot(stat) || inode.expected != snapshot(&file_stat(file)?) {
                return Err(blocked("activity_changed"));
            }
            inode.names += 1;
            return Ok(());
        }
        let hardlink = if stat.st_nlink > 1 {
            if self.pinned_hardlinks >= MAX_PINNED_HARDLINKS {
                return Err(blocked("hardlink_review_limit"));
            }
            self.pinned_hardlinks += 1;
            Some(pin_name(parent, name, stat)?)
        } else {
            None
        };
        self.insert(stat, hardlink)
    }

    pub fn identities(&self) -> BTreeSet<Identity> {
        self.inodes.keys().copied().collect()
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        for inode in self.inodes.values() {
            if let Some(file) = &inode.hardlink {
                let stat = file_stat(file)?;
                if usize::try_from(stat.st_nlink).ok() != Some(inode.names) {
                    return Err(blocked("external_alias"));
                }
                if snapshot(&stat) != inode.expected {
                    return Err(blocked("activity_changed"));
                }
            }
        }
        self.validate_directory_entries(&self.root)
    }

    // A rename can preserve the original inode's link count and fit into one
    // timestamp tick. Verify every name under its measured parent without following links.
    fn validate_directory_entries(&self, dir: &File) -> Result<(), ProtocolError> {
        let stat = file_stat(dir)?;
        let inode = self
            .inodes
            .get(&(stat.st_dev, stat.st_ino))
            .ok_or_else(|| blocked("activity_changed"))?;
        let expected = inode
            .entries
            .as_ref()
            .ok_or_else(|| blocked("activity_changed"))?;
        let current = names(dir)?;
        if current.len() != expected.len() {
            return Err(blocked("activity_changed"));
        }
        for (name, (expected_name, identity)) in current.iter().zip(expected) {
            if name != expected_name {
                return Err(blocked("activity_changed"));
            }
            let stat = unix::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("activity_changed"))?;
            if (stat.st_dev, stat.st_ino) != *identity {
                return Err(blocked("activity_changed"));
            }
            let child = self
                .inodes
                .get(identity)
                .ok_or_else(|| blocked("activity_changed"))?;
            if child.entries.is_some() {
                let fd = File::from(
                    unix::openat2(
                        dir,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                        unix::ResolveFlags::BENEATH
                            | unix::ResolveFlags::NO_SYMLINKS
                            | unix::ResolveFlags::NO_XDEV,
                    )
                    .map_err(|_| blocked("activity_changed"))?,
                );
                if snapshot(&file_stat(&fd)?) != snapshot(&stat) {
                    return Err(blocked("activity_changed"));
                }
                self.validate_directory_entries(&fd)?;
            } else if usize::try_from(stat.st_nlink).ok() != Some(child.names) {
                return Err(blocked("external_alias"));
            } else if snapshot(&stat) != child.expected {
                return Err(blocked("activity_changed"));
            }
        }
        if snapshot(&file_stat(dir)?) != inode.expected {
            return Err(blocked("activity_changed"));
        }
        Ok(())
    }

    fn check_binding(
        &self,
        dir: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        let parent = file_stat(dir)?;
        let expected = self
            .inodes
            .get(&(parent.st_dev, parent.st_ino))
            .and_then(|inode| inode.entries.as_ref())
            .and_then(|entries| entries.get(name));
        if expected != Some(&(stat.st_dev, stat.st_ino)) {
            return Err(blocked("directory_changed"));
        }
        Ok(())
    }

    fn before_unlink(
        &self,
        dir: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<Option<File>, ProtocolError> {
        self.check_binding(dir, name, stat)?;
        let inode = self
            .inodes
            .get(&(stat.st_dev, stat.st_ino))
            .ok_or_else(|| blocked("directory_changed"))?;
        if inode.entries.is_some() {
            // Our child removals legitimately change directory size/times/links.
            if snapshot(stat)[..5] != inode.expected[..5] {
                return Err(blocked("directory_changed"));
            }
        } else {
            if usize::try_from(stat.st_nlink).ok() != Some(inode.names) {
                return Err(blocked("external_alias"));
            }
            if snapshot(stat) != inode.expected {
                return Err(blocked("activity_changed"));
            }
            if inode.hardlink.is_none() {
                // Keep this one-link inode alive just across its own unlink; thousands of
                // unrelated package files do not consume thousands of daemon descriptors.
                return pin_name(dir, name, stat).map(Some);
            }
        }
        Ok(None)
    }

    fn after_unlink(
        &mut self,
        stat: &unix::Stat,
        transient: Option<&File>,
    ) -> Result<(), ProtocolError> {
        if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::Directory {
            return Ok(());
        }
        let pin = self
            .inodes
            .get_mut(&(stat.st_dev, stat.st_ino))
            .ok_or_else(|| blocked("directory_changed"))?;
        pin.names = pin
            .names
            .checked_sub(1)
            .ok_or_else(|| blocked("directory_changed"))?;
        let file = pin
            .hardlink
            .as_ref()
            .or(transient)
            .ok_or_else(|| blocked("directory_changed"))?;
        let after = file_stat(file)?;
        let metadata = snapshot(&after);
        if usize::try_from(after.st_nlink).ok() != Some(pin.names) {
            return Err(blocked("external_alias"));
        }
        // Only nlink and ctime may change as a result of this exact unlink.
        if metadata[..5] != pin.expected[..5] || metadata[6..9] != pin.expected[6..9] {
            return Err(blocked("activity_changed"));
        }
        pin.expected = metadata;
        Ok(())
    }
}

pub(super) enum GeneratedUnlinkGuard {
    Closed(LinkClosure),
    Single,
}
impl GeneratedUnlinkGuard {
    pub(super) fn before(
        &self,
        dir: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<Option<File>, ProtocolError> {
        match self {
            Self::Closed(proof) => proof.before_unlink(dir, name, stat),
            Self::Single
                if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::RegularFile
                    && stat.st_nlink != 1 =>
            {
                Err(blocked("external_alias"))
            }
            Self::Single => Ok(None),
        }
    }
    pub(super) fn before_descend(
        &self,
        dir: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        if let Self::Closed(proof) = self {
            proof.check_binding(dir, name, stat)?;
            let inode = proof
                .inodes
                .get(&(stat.st_dev, stat.st_ino))
                .ok_or_else(|| blocked("directory_changed"))?;
            if snapshot(stat) != inode.expected {
                return Err(blocked("activity_changed"));
            }
        }
        Ok(())
    }
    pub(super) fn after(
        &mut self,
        stat: &unix::Stat,
        transient: Option<&File>,
    ) -> Result<(), ProtocolError> {
        match self {
            Self::Closed(proof) => proof.after_unlink(stat, transient),
            Self::Single => Ok(()),
        }
    }
}

pub fn measure_closed_links(path: &Path) -> Result<(Measurement, LinkClosure), ProtocolError> {
    let mut cursor = MeasurementCursor::new(path)?;
    cursor.links = Some(LinkClosure::new(&cursor.stack[0].0)?);
    loop {
        if let Some(measured) = cursor.step(4096, std::time::Duration::from_millis(100))? {
            let proof = cursor
                .links
                .take()
                .expect("closed-link measurement enabled");
            // The terminal cursor step validated the complete closure.
            return Ok((measured, proof));
        }
    }
}

pub fn remove_generated_tree(
    path: &Path,
    expected: Identity,
    check_use: impl FnOnce(&BTreeSet<Identity>) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let observed = measure(path)?;
    if (observed.device, observed.inode) != expected {
        return Err(blocked("identity_changed"));
    }
    let mut guard = if observed.multiply_linked {
        let (fresh, proof) = measure_closed_links(path)?;
        if fresh != observed {
            return Err(blocked("activity_changed"));
        }
        check_use(&proof.identities())?;
        proof.validate()?;
        GeneratedUnlinkGuard::Closed(proof)
    } else {
        check_use(&BTreeSet::new())?;
        GeneratedUnlinkGuard::Single
    };
    remove_tree_checked(
        path,
        expected,
        false,
        true,
        RemovalGuards {
            links: Some(&mut guard),
            ..RemovalGuards::default()
        },
    )
}
