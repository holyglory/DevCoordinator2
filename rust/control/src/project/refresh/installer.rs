//! Installer-owned edge copies are private, detached worktrees. Never run
//! Git in them as a developer or turn them into registered cleanup targets.
use super::{Physical, ProjectService, api, valid_sha};
use crate::storage::fs::{absent, open_directory};
use rustix::fs::{Dir, Mode, OFlags, openat};
use serde::Deserialize;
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
        let file = regular(&source, ".git", owner)?;
        let metadata = file.metadata().ok()?;
        if metadata.mode() & 0o7777 != 0o600 || !matches!(metadata.nlink(), 1 | 2) {
            return None;
        }
        let recovered = metadata.nlink() == 2;
        let raw = line(&file)?;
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
            return (!recovered && historical && pointer.file_name()? == head).then_some(true);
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
        if recovered {
            let repository = pointer.parent()?.parent()?.parent()?;
            if pointer != repository.join(".git/worktrees/fresh")
                || control(&gitdir, "locked", owner)?
                    != "Installer rollback source; reviewed installation lifecycle"
                || !recovery_link(&cache_dir, &metadata, owner, repository, path, head)?
            {
                return None;
            }
        }
        let current = regular(&source, ".git", owner)?.metadata().ok()?;
        (identity(&current) == identity(&metadata)).then_some(false)
    }
}

fn regular(dir: &File, name: &str, owner: u32) -> Option<File> {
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
    (meta.is_file() && meta.uid() == owner && meta.mode() & 0o002 == 0).then_some(file)
}

fn control(dir: &File, name: &str, owner: u32) -> Option<String> {
    let file = regular(dir, name, owner)?;
    if file.metadata().ok()?.nlink() != 1 {
        return None;
    }
    line(&file)
}

fn line(file: &File) -> Option<String> {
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

fn identity(m: &std::fs::Metadata) -> (u64, u64, u64, i64, i64) {
    (m.dev(), m.ino(), m.nlink(), m.ctime(), m.ctime_nsec())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    schema: u32,
    purpose: String,
    #[serde(rename = "helperSha256")]
    helper: String,
    config: RecoveryConfig,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryConfig {
    repository: String,
    cache: String,
    prior: String,
    canonical: String,
}

/// One legacy rollback repair kept the original pointer and a second name
/// for its replacement. Recognize only that exact pair. This observation
/// never authorizes registration, cleanup or serving the copy.
fn recovery_link(
    cache: &File,
    pointer: &std::fs::Metadata,
    owner: u32,
    repository: &Path,
    path: &Path,
    head: &str,
) -> Option<bool> {
    for (i, entry) in Dir::read_from(cache).ok()?.enumerate() {
        if i >= 4096 {
            return None;
        }
        let entry = entry.ok()?;
        let Some(name) = entry.file_name().to_str().ok() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(".metadata-recovery-") else {
            continue;
        };
        if suffix.len() != 6 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let Ok(opened) = openat(
            cache,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        ) else {
            continue;
        };
        let dir = File::from(opened);
        let initial = dir.metadata().ok()?;
        if initial.uid() != owner
            || initial.mode() & 0o7777 != 0o700
            || initial.dev() != pointer.dev()
        {
            continue;
        }
        let Some(saved) = regular(&dir, "generated.git", owner) else {
            continue;
        };
        if identity(&saved.metadata().ok()?) != identity(pointer) {
            continue;
        }
        let private = |name: &str| {
            let file = regular(&dir, name, owner)?;
            let m = file.metadata().ok()?;
            (m.nlink() == 1 && m.mode() & 0o7777 == 0o600 && m.len() <= 4096).then_some(file)
        };
        let old = private("old.git")?;
        let before_old = identity(&old.metadata().ok()?);
        let marker = private("owner.json")?;
        let before_marker = identity(&marker.metadata().ok()?);
        let record: Recovery = serde_json::from_reader((&marker).take(4097)).ok()?;
        let config = record.config;
        let original = repository.join(".git/worktrees").join(head);
        return Some(
            record.schema == 1
                && record.purpose == "Exact generated-pointer recovery; assets must not be changed"
                && record.helper.len() == 64
                && valid_sha(&record.helper)
                && config.prior == head
                && valid_sha(&config.canonical)
                && config.repository == repository.to_str()?
                && config.cache == path.to_str()?
                && line(&old)? == format!("gitdir: {}", original.to_str()?)
                && identity(&old.metadata().ok()?) == before_old
                && identity(&marker.metadata().ok()?) == before_marker
                && identity(&dir.metadata().ok()?) == identity(&initial),
        );
    }
    Some(false)
}
