//! Installer-owned edge copies are private, detached worktrees. Never run
//! Git in them as a developer or turn them into registered cleanup targets.
use super::{Physical, ProjectService, api, valid_sha};
use crate::storage::fs::{absent, open_directory};
use rustix::fs::{Mode, OFlags, openat};
use std::{fs::File, io::Read, os::unix::fs::MetadataExt, path::Path};

pub(super) const HOLD: &str = "private installer source, managed by the installer";
pub(super) const HISTORY: &str = "installer source no longer listed by Git";

impl ProjectService {
    fn installer(&self) -> (&Path, u32) {
        #[cfg(test)]
        if let Some((cache, owner)) = &self.installer_fixture {
            return (cache, *owner);
        }
        (
            Path::new(devcoordinator2_api::project::INSTALLER_SOURCE_ROOT),
            0,
        )
    }

    /// The reserved namespace *only* adds a hold. This does not certify
    /// ownership, cleanliness, content, release identity or recoverability.
    pub(super) fn installer_path(&self, path: &Path) -> bool {
        path.starts_with(self.installer().0)
    }

    /// Validate bounded Git metadata without invoking Git as root. The
    /// installer alone verifies the served files against the release.
    pub(super) fn inspect_pin(
        &self,
        physical: &Physical,
        row: &api::Checkout,
        path: &Path,
    ) -> Option<bool> {
        let (cache, owner) = self.installer();
        let head = row.head.as_deref()?;
        if physical.module.is_some()
            || row.registration_state != "unregistered"
            || row.role == "primary"
            || row.branch_name.is_some()
            || !valid_sha(head)
            || head.bytes().any(|b| b.is_ascii_uppercase())
            || cache.join(head).as_os_str() != path.as_os_str()
        {
            return None;
        }
        let cache_dir = open_directory(cache).ok()?;
        let source = open_directory(path).ok()?;
        for (dir, mode) in [(&cache_dir, 0o711), (&source, 0o750)] {
            let m = dir.metadata().ok()?;
            if m.uid() != owner || m.mode() & 0o7777 != mode {
                return None;
            }
        }
        let raw = control(&source, ".git", owner)?;
        let pointer = Path::new(raw.strip_prefix("gitdir: ")?);
        if !pointer.is_absolute()
            || pointer
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || pointer.as_os_str() != pointer.parent()?.join(pointer.file_name()?).as_os_str()
        {
            return None;
        }
        // Old private pointers can still use the previous canonical alias.
        // Resolve its parent and compare it to this physical clone before
        // opening any control files. Only a single child may follow.
        let parent = physical.path.join(".git/worktrees");
        open_directory(&parent).ok()?;
        if pointer.parent()?.canonicalize().ok()? != parent {
            return None;
        }
        let admin = parent.join(pointer.file_name()?);
        let historical = row
            .protection_reasons
            .iter()
            .any(|r| r == super::ABSENT_FROM_GIT);
        if absent(&admin).ok()? {
            // Without a backlink only the exact conventional commit name
            // can reconcile an older inventory with a removed Git record.
            return (historical && pointer.file_name()? == head).then_some(true);
        }
        let gitdir = open_directory(&admin).ok()?;
        let m = gitdir.metadata().ok()?;
        if historical
            || m.uid() != owner
            || m.mode() & 0o002 != 0
            || control(&gitdir, "HEAD", owner)? != head
            || control(&gitdir, "commondir", owner)? != "../.."
            || control(&gitdir, "gitdir", owner)? != path.join(".git").to_str()?
        {
            return None;
        }
        Some(false)
    }
}

fn control(dir: &File, name: &str, owner: u32) -> Option<String> {
    let file = File::from(
        openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .ok()?,
    );
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != owner
        || meta.mode() & 0o002 != 0
        || (name == ".git" && meta.mode() & 0o7777 != 0o600)
    {
        return None;
    }
    let mut line = String::new();
    file.take(4097).read_to_string(&mut line).ok()?;
    if line.len() > 4096 {
        return None;
    }
    if line.ends_with('\n') {
        line.pop();
    }
    (!line.contains(['\n', '\r', '\0'])).then_some(line)
}
