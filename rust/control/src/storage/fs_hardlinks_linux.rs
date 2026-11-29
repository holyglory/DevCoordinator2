//! Opt-in proof that every link to an adopted generated inode is in this tree.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const MAX_PINNED_INODES: usize = 16_384;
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

struct Pin {
    file: File,
    expected: Snapshot,
    names: usize,
}

/// Pins prevent inode recycling while counts, current use and deletion are checked.
/// This is never an ownership grant and is not used by legacy measurement callers.
pub struct LinkClosure {
    pins: BTreeMap<Identity, Pin>,
}

impl LinkClosure {
    pub(super) fn new(root: &File) -> Result<Self, ProtocolError> {
        let mut value = Self {
            pins: BTreeMap::new(),
        };
        value.directory(root)?;
        Ok(value)
    }

    fn insert(&mut self, file: File, stat: &unix::Stat) -> Result<(), ProtocolError> {
        if self.pins.len() >= MAX_PINNED_INODES {
            return Err(blocked("hardlink_review_limit"));
        }
        if snapshot(&unix::fstat(&file).map_err(|_| unavailable("hardlink_metadata_unavailable"))?)
            != snapshot(stat)
        {
            return Err(blocked("directory_changed"));
        }
        self.pins.insert(
            (stat.st_dev, stat.st_ino),
            Pin {
                file,
                expected: snapshot(stat),
                names: 1,
            },
        );
        Ok(())
    }

    pub(super) fn directory(&mut self, directory: &File) -> Result<(), ProtocolError> {
        let stat =
            unix::fstat(directory).map_err(|_| unavailable("directory_metadata_unavailable"))?;
        if self.pins.contains_key(&(stat.st_dev, stat.st_ino)) {
            return Err(blocked("directory_changed"));
        }
        self.insert(
            directory
                .try_clone()
                .map_err(|_| unavailable("hardlink_pin_unavailable"))?,
            &stat,
        )
    }

    pub(super) fn entry(
        &mut self,
        parent: &File,
        name: &std::ffi::OsStr,
        stat: &unix::Stat,
    ) -> Result<(), ProtocolError> {
        if let Some(pin) = self.pins.get_mut(&(stat.st_dev, stat.st_ino)) {
            if pin.expected != snapshot(stat)
                || pin.expected
                    != snapshot(
                        &unix::fstat(&pin.file)
                            .map_err(|_| unavailable("hardlink_metadata_unavailable"))?,
                    )
            {
                return Err(blocked("activity_changed"));
            }
            pin.names = pin
                .names
                .checked_add(1)
                .ok_or_else(|| blocked("hardlink_review_limit"))?;
            return Ok(());
        }
        let file = File::from(
            unix::openat(
                parent,
                name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| blocked("directory_changed"))?,
        );
        self.insert(file, stat)
    }

    pub fn identities(&self) -> BTreeSet<Identity> {
        self.pins.keys().copied().collect()
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        for pin in self.pins.values() {
            let current =
                unix::fstat(&pin.file).map_err(|_| unavailable("hardlink_metadata_unavailable"))?;
            if snapshot(&current) != pin.expected {
                return Err(blocked(if current.st_nlink as i128 != pin.expected[5] {
                    "external_alias"
                } else {
                    "activity_changed"
                }));
            }
            if unix::FileType::from_raw_mode(current.st_mode) != unix::FileType::Directory
                && usize::try_from(current.st_nlink).ok() != Some(pin.names)
            {
                return Err(blocked("external_alias"));
            }
        }
        Ok(())
    }

    fn before_unlink(&self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        let pin = self
            .pins
            .get(&(stat.st_dev, stat.st_ino))
            .ok_or_else(|| blocked("directory_changed"))?;
        if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::Directory {
            // Our child removals legitimately change directory size/times/links.
            if snapshot(stat)[..5] != pin.expected[..5] {
                return Err(blocked("directory_changed"));
            }
        } else if snapshot(stat) != pin.expected
            || usize::try_from(stat.st_nlink).ok() != Some(pin.names)
        {
            return Err(blocked(
                if usize::try_from(stat.st_nlink).ok() != Some(pin.names) {
                    "external_alias"
                } else {
                    "activity_changed"
                },
            ));
        }
        Ok(())
    }

    fn after_unlink(&mut self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::Directory {
            return Ok(());
        }
        let pin = self
            .pins
            .get_mut(&(stat.st_dev, stat.st_ino))
            .ok_or_else(|| blocked("directory_changed"))?;
        pin.names = pin
            .names
            .checked_sub(1)
            .ok_or_else(|| blocked("directory_changed"))?;
        let after =
            unix::fstat(&pin.file).map_err(|_| unavailable("hardlink_metadata_unavailable"))?;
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
    pub(super) fn before(&self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        match self {
            Self::Closed(proof) => proof.before_unlink(stat),
            Self::Single
                if unix::FileType::from_raw_mode(stat.st_mode) == unix::FileType::RegularFile
                    && stat.st_nlink != 1 =>
            {
                Err(blocked("external_alias"))
            }
            Self::Single => Ok(()),
        }
    }
    pub(super) fn after(&mut self, stat: &unix::Stat) -> Result<(), ProtocolError> {
        match self {
            Self::Closed(proof) => proof.after_unlink(stat),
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
            proof.validate()?;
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
