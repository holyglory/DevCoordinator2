//! An optional, pre-existing, independent copy of the complete ignored set.
//! Review never writes into the checkout or the recovery directory, follows
//! links, or accepts a caller's assertion about what a copy contains.
use super::{CheckoutBinding, Context, HostBackend, RetainedIgnored, SourceScope};

impl HostBackend {
    pub(super) fn retained_ignored(
        &self,
        binding: &CheckoutBinding,
        context: &Context,
        names: &[u8],
        scope: &mut SourceScope,
    ) -> Option<RetainedIgnored> {
        #[cfg(target_os = "linux")]
        {
            // Nothing from an unsuccessful comparison may enter the native walk.
            let mut proof = scope.clone();
            let receipt = native::verify(self, binding, context, names, &mut proof)?;
            *scope = proof;
            Some(receipt)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (binding, context, names, scope);
            None
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use crate::repository::relocation::copy_attributes;
    use crate::storage::{fs, hex, lifecycle::valid_copy_id};
    use rustix::fs::{self as unix, AtFlags, Mode, OFlags, ResolveFlags, Stat};
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    // Both sides together fit the normal checkout content budget. Larger
    // inputs retain the existing loss and evidence holds.
    const MAX_FILES: usize = 512;
    const MAX_DIRECTORIES: usize = 1024;
    const MAX_BYTES: u64 = 32 * 1024 * 1024;
    const VALIDATION: &str = ".devcoordinator/agent-validation";

    fn location(host: &HostBackend, binding: &CheckoutBinding, id: &str) -> Option<PathBuf> {
        if !valid_copy_id(id) {
            return None;
        }
        let root = host
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT CASE WHEN count(*)=1 THEN min(absolute_path) END
                 FROM project_roots WHERE project_id=$1 AND kind='build'",
                    [&binding.project_id],
                    |r| r.get::<_, Option<String>>(0),
                )?)
            })
            .ok()??;
        let root = PathBuf::from(root).join("artifacts");
        super::super::validate_path(&root, &host.config, false, &host.database).ok()?;
        let copy = root.join(format!("checkout-recovery-{id}"));
        let path = copy.to_str()?;
        let overlaps = host
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_checkouts
                    WHERE absolute_path=$1 OR starts_with(absolute_path,$1||'/')
                       OR starts_with($1,absolute_path||'/'))",
                    [path],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .ok()?;
        if overlaps
            || fs::mount_targets()
                .ok()?
                .iter()
                .any(|m| m.starts_with(&copy))
        {
            return None;
        }
        Some(copy)
    }

    fn eligible(path: &Path) -> bool {
        if path.as_os_str().len() > 4096 || path.components().count() > 32 {
            return false;
        }
        let leaf = if let Ok(relative) = path.strip_prefix(VALIDATION) {
            // Report names are tool-specific. The executor owns the entire
            // logs/runs subtree, even after it releases its active.lock.
            let mut components = relative.components();
            components.next(); // validation run
            let report = components.as_path();
            if report.as_os_str().is_empty() || report.starts_with("logs/runs") {
                return false;
            }
            relative
        } else {
            path
        };
        !leaf.as_os_str().is_empty()
            && HostBackend::ignored_review_path_allowed(leaf)
            && leaf.components().all(|c| {
                let Component::Normal(name) = c else {
                    return false;
                };
                let Some(name) = name.to_str() else {
                    return false;
                };
                let name = name.to_ascii_lowercase();
                !name.chars().any(char::is_control)
                    && !name.starts_with(".env.")
                    && !name.ends_with(".pem")
                    && !name.ends_with(".key")
                    && !name.ends_with(".p12")
                    && !name.ends_with(".pfx")
                    && !matches!(
                        name.as_str(),
                        ".devcoordinator"
                            | "private"
                            | "credentials"
                            | ".git-credentials"
                            | ".kube"
                            | ".docker"
                            | "secrets"
                            | ".secrets"
                            | ".git"
                            | "chat"
                            | "chats"
                            | "chat-history"
                            | "chat_history"
                            | "conversations"
                            | "messages"
                    )
                    && !fs::protected_metadata_name(name.as_ref())
            })
    }

    fn child(dir: &File, path: &Path, directory: bool) -> Option<File> {
        let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        if directory {
            flags |= OFlags::DIRECTORY;
        }
        unix::openat2(
            dir,
            path,
            flags,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )
        .ok()
        .map(File::from)
    }

    fn parent(dir: &File, path: &Path) -> Option<File> {
        let p = path.parent()?;
        if p.as_os_str().is_empty() {
            dir.try_clone().ok()
        } else {
            child(dir, p, true)
        }
    }

    fn bind(digest: &mut Sha256, st: &Stat) {
        digest.update(st.st_dev.to_be_bytes());
        digest.update(st.st_ino.to_be_bytes());
        digest.update(st.st_uid.to_be_bytes());
        digest.update(st.st_gid.to_be_bytes());
        digest.update(st.st_mode.to_be_bytes());
        digest.update(st.st_size.to_be_bytes());
        digest.update(st.st_ctime.to_be_bytes());
        digest.update(st.st_ctime_nsec.to_be_bytes());
    }

    fn same(a: &Stat, b: &Stat) -> bool {
        a.st_dev == b.st_dev
            && a.st_ino == b.st_ino
            && a.st_size == b.st_size
            && a.st_uid == b.st_uid
            && a.st_gid == b.st_gid
            && a.st_mode == b.st_mode
            && a.st_nlink == b.st_nlink
            && a.st_ctime == b.st_ctime
            && a.st_ctime_nsec == b.st_ctime_nsec
    }

    fn contents(file: &File, before: &Stat) -> Option<[u8; 32]> {
        if !same(before, &unix::fstat(file).ok()?) {
            return None;
        }
        let mut hasher = Sha256::new();
        let len = u64::try_from(before.st_size).ok()?;
        let mut input = file.take(len + 1);
        let mut buffer = [0; 65536];
        loop {
            let n = input.read(&mut buffer).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
        }
        (input.limit() == 1 && same(before, &unix::fstat(file).ok()?))
            .then(|| hasher.finalize().into())
    }

    // Only leading parent components are meaningful. A path component which
    // is itself a symlink can never supply an intermediate directory.
    fn link_destination(relative: &Path, target: &[u8]) -> Option<PathBuf> {
        let mut dest = relative.parent()?.to_path_buf();
        let mut started = false;
        for part in Path::new(OsStr::from_bytes(target)).components() {
            match part {
                Component::ParentDir if !started && dest.pop() => {}
                Component::CurDir => {}
                Component::Normal(name) => {
                    dest.push(name);
                    started = true;
                }
                _ => return None,
            }
        }
        started.then_some(dest)
    }

    // Git lists files, not empty directories. Unlisted entries are candidates
    // only below a run containing a copied report. Each must still open as a
    // directory, and every descendant must pass the same checks.
    fn queue_unlisted(
        dir: &File,
        relative: &Path,
        listed: &BTreeSet<&OsStr>,
        pending: &mut BTreeSet<PathBuf>,
        remaining: &mut usize,
    ) -> Option<()> {
        for entry in unix::Dir::read_from(dir).ok()? {
            let entry = entry.ok()?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." || listed.contains(name) {
                continue;
            }
            *remaining = remaining.checked_sub(1)?;
            let path = relative.join(name);
            if !eligible(&path) || !pending.insert(path) {
                return None;
            }
        }
        Some(())
    }

    pub(super) fn verify(
        host: &HostBackend,
        binding: &CheckoutBinding,
        context: &Context,
        names: &[u8],
        scope: &mut SourceScope,
    ) -> Option<RetainedIgnored> {
        let id = binding.retained_ignored_copy.as_deref()?;
        if names.is_empty()
            || names.last() != Some(&0)
            || scope.opaque_log_owner.is_some()
            || binding.path == binding.primary_path
            || binding.protected_role.is_some()
            || binding.path == binding.canonical_path
        {
            return None;
        }
        let owner = context
            .repositories
            .iter()
            .find(|r| r.id == binding.physical_repository_id && r.execution_uid != 0)?
            .execution_uid;
        let copy_path = location(host, binding, id)?;
        let source = fs::open_directory(&binding.path).ok()?;
        let copy = fs::open_directory(&copy_path).ok()?;
        let source_root = source.metadata().ok()?;
        let copy_root = copy.metadata().ok()?;
        if copy_root.uid() != owner
            || source_root.uid() != owner
            || copy_root.mode() & 0o777 != 0o700
            || (source_root.dev(), source_root.ino()) == (copy_root.dev(), copy_root.ino())
        {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"checkout-retained-ignored-v1\0");
        for s in [
            &binding.project_id,
            &binding.physical_repository_id,
            &binding.worktree_id,
            id,
        ] {
            digest.update(s.as_bytes());
            digest.update([0]);
        }
        bind(&mut digest, &unix::fstat(&copy).ok()?);
        let mut entries = BTreeSet::new();
        let mut directories = BTreeMap::<PathBuf, BTreeSet<&OsStr>>::new();
        for row in names[..names.len() - 1].split(|v| *v == 0) {
            let relative = Path::new(std::str::from_utf8(row).ok()?);
            if !eligible(relative) || !entries.insert(relative) || entries.len() > MAX_FILES {
                return None;
            }
            for path in relative
                .ancestors()
                .take_while(|p| !p.as_os_str().is_empty())
            {
                directories
                    .entry(path.parent()?.to_owned())
                    .or_default()
                    .insert(path.file_name()?);
                if directories.len() > MAX_DIRECTORIES {
                    return None;
                }
            }
        }
        // Verify the exact recovery tree, including absence of extra files.
        let mut pending = BTreeSet::new();
        let mut remaining = MAX_DIRECTORIES - directories.len();
        for (dir, mut children) in directories {
            super::super::check_deadline(context).ok()?;
            let saved = if dir.as_os_str().is_empty() {
                copy.try_clone().ok()?
            } else {
                let current = child(&source, &dir, true)?;
                let saved = child(&copy, &dir, true)?;
                let st = unix::fstat(&current).ok()?;
                let other = unix::fstat(&saved).ok()?;
                if st.st_uid != owner
                    || other.st_uid != owner
                    || (st.st_dev, st.st_ino) == (other.st_dev, other.st_ino)
                {
                    return None;
                }
                if dir.starts_with(VALIDATION) || dir == Path::new(".devcoordinator") {
                    scope.allow_reviewed_entry(dir.clone(), (&st).into(), None);
                }
                if dir.starts_with(VALIDATION) && dir != Path::new(VALIDATION) {
                    queue_unlisted(&current, &dir, &children, &mut pending, &mut remaining)?;
                    if !same(&st, &unix::fstat(&current).ok()?) {
                        return None;
                    }
                }
                bind(&mut digest, &other);
                saved
            };
            for entry in unix::Dir::read_from(&saved).ok()? {
                let name = entry.ok()?;
                let name = OsStr::from_bytes(name.file_name().to_bytes());
                if name != "." && name != ".." && !children.remove(name) {
                    return None;
                }
            }
            if !children.is_empty() {
                return None;
            }
        }

        let mut bytes = 0u64;
        let mut regular = BTreeSet::new();
        let mut links = Vec::new();
        for &relative in &entries {
            super::super::check_deadline(context).ok()?;
            let a = parent(&source, relative)?;
            let b = parent(&copy, relative)?;
            let name = relative.file_name()?;
            let stat = |dir: &File| unix::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok();
            let st = stat(&a)?;
            let saved = stat(&b)?;
            bytes = bytes.checked_add(u64::try_from(st.st_size).ok()?)?;
            let evidence = relative.starts_with(VALIDATION);
            if bytes > MAX_BYTES
                || st.st_uid != owner
                || saved.st_uid != owner
                || st.st_mode != saved.st_mode
                || st.st_gid != saved.st_gid
                || st.st_nlink != 1
                || saved.st_nlink != 1
                || st.st_size != saved.st_size
                || st.st_mode & 0o7000 != 0
                || (st.st_dev, st.st_ino) == (saved.st_dev, saved.st_ino)
                || (evidence && st.st_mode & 0o111 != 0)
            {
                return None;
            }
            digest.update(relative.as_os_str().as_bytes());
            digest.update([0]);
            bind(&mut digest, &st);
            bind(&mut digest, &saved);
            match unix::FileType::from_raw_mode(st.st_mode) {
                unix::FileType::RegularFile => {
                    let original = child(&a, Path::new(name), false)?;
                    let retained = child(&b, Path::new(name), false)?;
                    let data = contents(&original, &st)?;
                    if contents(&retained, &saved)? != data
                        || copy_attributes(&original, None).ok()?
                            != copy_attributes(&retained, None).ok()?
                    {
                        return None;
                    }
                    digest.update(data);
                    regular.insert(relative);
                    scope.retained_file(relative.to_owned(), (&st).into(), data);
                }
                unix::FileType::Symlink if !evidence => {
                    let target = unix::readlinkat(&a, name, Vec::new()).ok()?;
                    if target != unix::readlinkat(&b, name, Vec::new()).ok()?
                        || copy_attributes(&a, Some((&a, name))).ok()?
                            != copy_attributes(&b, Some((&b, name))).ok()?
                    {
                        return None;
                    }
                    links.push(link_destination(relative, target.as_bytes())?);
                    digest.update(target.as_bytes());
                    scope.retained_link(relative.to_owned(), (&st).into(), target.into_bytes());
                }
                _ => return None,
            }
            if !same(&st, &stat(&a)?) || !same(&saved, &stat(&b)?) {
                return None;
            }
        }
        // Extend the existing fingerprint only for source-only directories.
        // Pop parents before their children in deterministic component order.
        while let Some(path) = pending.pop_first() {
            super::super::check_deadline(context).ok()?;
            let dir = child(&source, &path, true)?;
            let st = unix::fstat(&dir).ok()?;
            if st.st_uid != owner
                || copy_attributes(&dir, None).ok()?.iter().any(|(key, _)| {
                    !matches!(
                        key.as_slice(),
                        b"system.posix_acl_access" | b"system.posix_acl_default"
                    )
                })
            {
                return None;
            }
            queue_unlisted(&dir, &path, &BTreeSet::new(), &mut pending, &mut remaining)?;
            if !same(&st, &unix::fstat(&dir).ok()?) {
                return None;
            }
            digest.update(b"empty-directory\0");
            digest.update(path.as_os_str().as_bytes());
            digest.update([0]);
            bind(&mut digest, &st);
            scope.allow_reviewed_entry(path, (&st).into(), None);
        }
        if links.iter().any(|p| !regular.contains(p.as_path()))
            || fs::identity(&copy_path).ok()? != (copy_root.dev(), copy_root.ino())
            || fs::identity(&binding.path).ok()? != (source_root.dev(), source_root.ino())
        {
            return None;
        }
        Some(RetainedIgnored {
            copy_id: id.into(),
            files: entries.len() as u64,
            bytes,
            fingerprint: hex(&digest.finalize()),
        })
    }
}
