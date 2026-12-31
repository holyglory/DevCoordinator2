//! Opt-in proof that every link to an adopted generated inode is in this tree.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

type Identity = (u64, u64);
type Binding = (Identity, OsString);

// Preserve the native bits, including signed timestamps. The proof holds one
// snapshot per inode, bounded by the measurement cursor's tree limit.
type Snapshot = [u64; 11];

pub(super) fn snapshot(stat: &unix::Stat) -> Snapshot {
    // Rustix uses architecture-specific integer widths for link counts and
    // subsecond timestamps, all at most 64 bits on Linux.
    fn bits(value: impl Into<i128>) -> u64 {
        value.into() as u64
    }
    [
        stat.st_dev,
        stat.st_ino,
        u64::from(stat.st_mode),
        u64::from(stat.st_uid),
        u64::from(stat.st_gid),
        bits(stat.st_nlink),
        bits(stat.st_size),
        bits(stat.st_mtime),
        bits(stat.st_mtime_nsec),
        bits(stat.st_ctime),
        bits(stat.st_ctime_nsec),
    ]
}

struct MeasuredInode {
    expected: Snapshot,
    names: usize,
    entries: Option<BTreeMap<OsString, Identity>>,
}

/// Pin the root, recheck every binding with a no-follow walk, then pin one
/// shared inode at a time across the unlink of *all* its measured names.
pub struct LinkClosure {
    root: File,
    inodes: BTreeMap<Identity, MeasuredInode>,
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
        };
        let stat = file_stat(root)?;
        value.directory(root, &stat)?;
        Ok(value)
    }

    fn insert(&mut self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        let inode = MeasuredInode {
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
        self.insert(stat)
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

    pub(super) fn entry(&mut self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        if let Some(inode) = self.inodes.get_mut(&(stat.st_dev, stat.st_ino)) {
            if stat.st_nlink <= 1 || inode.expected != snapshot(stat) {
                return Err(blocked("activity_changed"));
            }
            inode.names += 1;
            return Ok(());
        }
        self.insert(stat)
    }

    pub fn identities(&self) -> BTreeSet<Identity> {
        self.inodes.keys().copied().collect()
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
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

    // Reopen only through measured parents, one component at a time. This
    // cannot cross a mount, follow a substituted link or exhaust PATH_MAX.
    fn open_parent(
        &self,
        mut id: Identity,
        parents: &BTreeMap<Identity, Binding>,
    ) -> Result<File, ProtocolError> {
        let mut path = Vec::new();
        while let Some((parent, name)) = parents.get(&id) {
            path.push((name, id));
            id = *parent;
        }
        let mut dir = self
            .root
            .try_clone()
            .map_err(|_| unavailable("hardlink_pin_unavailable"))?;
        if snapshot(&file_stat(&dir)?) != self.inodes[&id].expected {
            return Err(blocked("activity_changed"));
        }
        for (name, child) in path.into_iter().rev() {
            dir = File::from(
                unix::openat2(
                    &dir,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                    unix::ResolveFlags::BENEATH
                        | unix::ResolveFlags::NO_SYMLINKS
                        | unix::ResolveFlags::NO_XDEV,
                )
                .map_err(|_| blocked("directory_changed"))?,
            );
            if snapshot(&file_stat(&dir)?) != self.inodes[&child].expected {
                return Err(blocked("activity_changed"));
            }
        }
        Ok(dir)
    }

    // Walking in directory order can require one open file for *every*
    // artifact in two successive Cargo incremental directories. Instead hold
    // one pin from the first through the final unlink of each shared inode.
    pub(super) fn remove_shared(
        &mut self,
        attempted: &mut Option<&mut bool>,
    ) -> Result<(), ProtocolError> {
        let mut parents = BTreeMap::new();
        let mut groups = BTreeMap::<Identity, Vec<Binding>>::new();
        for (&parent, inode) in &self.inodes {
            let Some(entries) = &inode.entries else {
                continue;
            };
            for (name, &id) in entries {
                let child = &self.inodes[&id];
                if child.entries.is_some() {
                    parents.insert(id, (parent, name.clone()));
                } else if child.names > 1 {
                    // The ordered cache-marker checks in remove_children
                    // cannot safely be reordered with a linked sentinel.
                    if name == ".git" || name == "CACHEDIR.TAG" {
                        return Err(blocked("protected_source_or_credentials"));
                    }
                    groups.entry(id).or_default().push((parent, name.clone()));
                }
            }
        }
        for (id, names) in groups {
            let mut pin: Option<File> = None;
            for (parent, name) in names {
                let dir = self.open_parent(parent, &parents)?;
                let stat = unix::statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|_| blocked("directory_changed"))?;
                self.check_unlink(&dir, &name, &stat)?;
                if let Some(file) = &pin {
                    if snapshot(&file_stat(file)?) != snapshot(&stat) {
                        return Err(blocked("activity_changed"));
                    }
                } else {
                    pin = Some(pin_name(&dir, &name, &stat)?);
                }
                before_unlink(attempted);
                unix::unlinkat(&dir, &name, AtFlags::empty())
                    .map_err(|_| unavailable("directory_remove_failed"))?;
                self.after_unlink(&stat, pin.as_ref())?;
                let directory = self
                    .inodes
                    .get_mut(&parent)
                    .ok_or_else(|| blocked("directory_changed"))?;
                let after = snapshot(&file_stat(&dir)?);
                // Removing a file may change directory size and times only.
                if after[..6] != directory.expected[..6] {
                    return Err(blocked("activity_changed"));
                }
                directory.expected = after;
                directory
                    .entries
                    .as_mut()
                    .expect("measured parent")
                    .remove(&name);
            }
            if self.inodes[&id].names != 0 {
                return Err(blocked("external_alias"));
            }
            self.inodes.remove(&id);
        }
        self.validate()
    }

    fn check_unlink(
        &self,
        dir: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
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
        }
        Ok(())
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
        let file = transient.ok_or_else(|| blocked("directory_changed"))?;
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
            Self::Closed(proof) => {
                proof.check_unlink(dir, name, stat)?;
                if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::Directory {
                    return Ok(None);
                }
                pin_name(dir, name, stat).map(Some)
            }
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

pub(crate) fn measure_closed_links(
    path: &Path,
    scope: TreeScope,
) -> Result<(Measurement, LinkClosure), ProtocolError> {
    let mut cursor = MeasurementCursor::for_tree(path, scope)?;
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

pub(crate) fn remove_generated_tree(
    path: &Path,
    scope: TreeScope,
    expected: Identity,
    baseline: Option<[u8; 32]>,
    attempted: &mut bool,
    check_use: impl FnOnce(&BTreeSet<Identity>) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let observed = measure_tree(path, scope)?;
    if (observed.device, observed.inode) != expected {
        return Err(blocked("identity_changed"));
    }
    if observed.protected_metadata {
        return Err(blocked("protected_source_or_credentials"));
    }
    if observed.nested_git {
        return Err(blocked("nested_repository"));
    }
    if baseline.is_some() && baseline != observed.directory_baseline {
        return Err(blocked("activity_changed"));
    }
    let mut guard = if observed.multiply_linked {
        let (fresh, proof) = measure_closed_links(path, scope)?;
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
            attempted: Some(attempted),
            ..RemovalGuards::default()
        },
    )
}
