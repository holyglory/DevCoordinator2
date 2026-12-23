//! Versioned, durable custody for an externally copied and repaired checkout.
//! No source entry is unlinked until a complete destination is verified and
//! isolated from writers. Each retry rehashes that protected surviving copy.
use super::*;
use rustix::fs::{self as unix, AtFlags, Mode, OFlags, RenameFlags};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

#[cfg(target_os = "linux")]
pub(super) mod safety;
pub(super) mod tree;

// Neither a partial process inventory nor a path-only mount check can
// establish that the original copy is safe to retire.
#[cfg(not(target_os = "linux"))]
pub(super) mod safety {
    use super::*;

    pub(in super::super) fn check_checkout_mount_aliases(
        _: &str,
        _: &Path,
        _: &Path,
        _: &Path,
        _: Option<Instant>,
        _: impl Fn() -> Result<(), ProtocolError>,
    ) -> Result<(), ProtocolError> {
        Err(blocked("checkout mount inspection requires Linux"))
    }

    pub(super) fn ensure(_: &[PathBuf], _: &[&tree::Manifest]) -> Result<(), ProtocolError> {
        Err(blocked(
            "verified copy process and mount inspection requires Linux",
        ))
    }

    #[cfg(test)]
    pub(in super::super) fn ensure_terminal_ipc_mounts(_: &Path) -> Result<(), ProtocolError> {
        Err(blocked("terminal IPC mount inspection requires Linux"))
    }

    #[cfg(test)]
    pub(in super::super) fn ensure_terminal_ipc_mounts_until(
        _: &Path,
        _: Instant,
    ) -> Result<(), ProtocolError> {
        Err(blocked("terminal IPC mount inspection requires Linux"))
    }
}

#[cfg(test)]
pub(super) mod test_fault;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Phase {
    Prepared,
    TargetHolding,
    TargetHeld,
    AdminHolding,
    AdminHeld,
    SourceHolding,
    BothHeld,
    Retiring,
    SourceRemoved,
    Publishing,
    Published,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Proof {
    version: u32,
    id: String,
    source_parent: String,
    target_parent: String,
    evidence: String,
    source_manifest: String,
    source_logical: String,
    admin_manifest: Option<String>,
    admin_logical: Option<String>,
    fingerprint: String,
    head: Option<String>,
    phase: Phase,
    target_custody: Option<String>,
    admin_custody: Option<String>,
    admin_parent: Option<String>,
    target_manifest: Option<String>,
    held_admin_manifest: Option<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fail(message: &str) -> ProtocolError {
    blocked(message)
}

fn root_only() -> Result<(), ProtocolError> {
    if !cfg!(target_os = "linux") {
        return Err(fail("verified copy custody requires Linux"));
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err(fail("verified copy custody requires the root Coordinator"));
    }
    Ok(())
}

fn parent(path: &Path) -> Result<&Path, ProtocolError> {
    path.parent()
        .ok_or_else(|| fail("copy endpoint has no parent"))
}

fn name(path: &Path) -> Result<&OsStr, ProtocolError> {
    path.file_name()
        .ok_or_else(|| fail("copy endpoint has no filename"))
}

fn custody_path(parent: &Path, id: &str, role: &str) -> PathBuf {
    parent.join(format!(".dc2-relocation-{id}-{role}"))
}

fn evidence_path(old: &Path, proof: &Proof) -> Result<PathBuf, ProtocolError> {
    Ok(custody_path(parent(old)?, &proof.id, "source"))
}

fn marker(id: &str, role: &str) -> Vec<u8> {
    format!("devcoordinator2-copy-custody-v1\n{id}\n{role}\n").into_bytes()
}

fn open_private(path: &Path) -> Result<File, ProtocolError> {
    let file = crate::storage::fs::open_directory(path)?;
    let metadata = file
        .metadata()
        .map_err(|_| fail("copy custody metadata unavailable"))?;
    if metadata.uid() != 0 || metadata.gid() != 0 || metadata.mode() & 0o7777 != 0o700 {
        return Err(fail("copy custody is not a private root-owned directory"));
    }
    Ok(file)
}

fn read_private(directory: &File, name: &str) -> Result<Vec<u8>, ProtocolError> {
    let file = File::from(
        unix::openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| fail("copy evidence file unavailable"))?,
    );
    let metadata = file
        .metadata()
        .map_err(|_| fail("copy evidence metadata unavailable"))?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o077 != 0
        || metadata.len() > 536_870_912
    {
        return Err(fail("copy evidence identity or size is invalid"));
    }
    let mut result = Vec::new();
    file.take(536_870_913)
        .read_to_end(&mut result)
        .map_err(|_| fail("copy evidence cannot be read completely"))?;
    if result.len() as u64 != metadata.len() {
        return Err(fail("copy evidence changed during observation"));
    }
    Ok(result)
}

fn write_private(directory: &File, name: &str, bytes: &[u8]) -> Result<(), ProtocolError> {
    let opened = unix::openat(
        directory,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    );
    let mut file = match opened {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::EXIST) => {
            if read_private(directory, name)? == bytes {
                return Ok(());
            }
            return Err(fail(
                "immutable copy evidence already names different contents",
            ));
        }
        Err(_) => return Err(fail("copy evidence cannot be created")),
    };
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| fail("copy evidence cannot be durably retained"))?;
    directory
        .sync_all()
        .map_err(|_| fail("copy evidence directory cannot be synchronized"))
}

fn custody(
    parent_path: &Path,
    id: &str,
    role: &str,
    expected: Option<&str>,
) -> Result<(PathBuf, File, String), ProtocolError> {
    let parent = crate::storage::fs::open_directory(parent_path)?;
    let path = custody_path(parent_path, id, role);
    match unix::mkdirat(&parent, name(&path)?, Mode::from_raw_mode(0o700)) {
        Ok(()) => {
            let directory = crate::storage::fs::open_directory(&path)?;
            if unsafe { libc::fchown(directory.as_raw_fd(), 0, 0) } != 0
                || unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } != 0
            {
                return Err(fail("copy custody ownership cannot be established"));
            }
            write_private(&directory, "owner", &marker(id, role))?;
            parent
                .sync_all()
                .map_err(|_| fail("copy custody parent cannot be synchronized"))?;
        }
        Err(rustix::io::Errno::EXIST) => {}
        Err(_) => return Err(fail("copy custody directory cannot be created")),
    }
    let directory = open_private(&path)?;
    if read_private(&directory, "owner")? != marker(id, role) {
        return Err(fail("copy custody belongs to a different transfer"));
    }
    let identity = directory_identity(&path)?;
    if expected.is_some_and(|expected| expected != identity) {
        return Err(fail("copy custody directory was replaced"));
    }
    Ok((path, directory, identity))
}

fn pointers(native: &PreparedNative) -> BTreeSet<Vec<u8>> {
    if !native.moves_repository_root {
        return BTreeSet::from([b".git".to_vec()]);
    }
    native
        .linked
        .iter()
        .map(|(_, _, identity)| {
            Path::new(".git")
                .join(&identity.git_relative)
                .join("gitdir")
                .as_os_str()
                .as_bytes()
                .to_vec()
        })
        .collect()
}

fn admin_pointers() -> BTreeSet<Vec<u8>> {
    BTreeSet::from([b"gitdir".to_vec()])
}

fn admin_path(native: &PreparedNative) -> Option<PathBuf> {
    (!native.moves_repository_root).then(|| {
        native
            .repository_root
            .join(".git")
            .join(&native.identity.git_relative)
    })
}

fn admin_custody_parent(path: &Path) -> Result<&Path, ProtocolError> {
    parent(parent(path)?)
}

fn head(path: &Path, owner: (u32, u32)) -> Result<Option<String>, ProtocolError> {
    let output = run_git_arguments(
        path,
        Some(owner),
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        GIT_TIMEOUT,
    )
    .map_err(|_| fail("copy Git HEAD cannot be verified"))?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(None);
    }
    let value = std::str::from_utf8(&output.stdout)
        .map_err(|_| fail("copy Git HEAD is invalid"))?
        .trim();
    if !output.status.success()
        || !matches!(value.len(), 40 | 64)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(fail("copy Git HEAD cannot be verified"));
    }
    Ok(Some(value.to_owned()))
}

fn manifest(directory: &File, name: &str, expected: &str) -> Result<tree::Manifest, ProtocolError> {
    let bytes = read_private(directory, name)?;
    if hex(&Sha256::digest(&bytes)) != expected {
        return Err(fail("immutable copy manifest was replaced"));
    }
    serde_json::from_slice(&bytes).map_err(|_| fail("immutable copy manifest is invalid"))
}

fn save_manifest(
    directory: &File,
    name: &str,
    manifest: &tree::Manifest,
) -> Result<String, ProtocolError> {
    let bytes =
        serde_json::to_vec(manifest).map_err(|_| fail("copy manifest cannot be encoded"))?;
    if bytes.len() > 536_870_912 {
        return Err(fail("complete copy manifest exceeds its evidence bound"));
    }
    let digest = hex(&Sha256::digest(&bytes));
    write_private(directory, name, &bytes)?;
    Ok(digest)
}

fn verify_parents(proof: &Proof, old: &Path, new: &Path) -> Result<(), ProtocolError> {
    if proof.version != 1
        || !safe_identifier(&proof.id)
        || directory_identity(parent(old)?)? != proof.source_parent
        || directory_identity(parent(new)?)? != proof.target_parent
    {
        return Err(fail("copy endpoints or their physical parents changed"));
    }
    let evidence = evidence_path(old, proof)?;
    if directory_identity(&evidence)? != proof.evidence
        || read_private(&open_private(&evidence)?, "owner")? != marker(&proof.id, "source")
    {
        return Err(fail("copy evidence custody was replaced"));
    }
    Ok(())
}

fn read_marker(root: &Path, relative: &Path) -> Result<String, ProtocolError> {
    let parent =
        crate::storage::fs::open_directory(&root.join(relative.parent().unwrap_or(Path::new(""))))?;
    let file = File::from(
        unix::openat(
            &parent,
            name(relative)?,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| fail("copy Git repair pointer unavailable"))?,
    );
    if !file
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 4096)
    {
        return Err(fail("copy Git repair pointer is invalid"));
    }
    let mut value = String::new();
    file.take(4097)
        .read_to_string(&mut value)
        .map_err(|_| fail("copy Git repair pointer cannot be read"))?;
    if value.len() > 4096 {
        return Err(fail("copy Git repair pointer is oversized"));
    }
    Ok(value)
}

fn lexical(path: &Path) -> Result<PathBuf, ProtocolError> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => result.push("/"),
            std::path::Component::Normal(value) => result.push(value),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if result != Path::new("/") && result.pop() => {}
            _ => return Err(fail("copy Git repair pointer escaped its physical root")),
        }
    }
    Ok(result)
}

fn verify_links(
    root: &Path,
    anchor: &Path,
    native: &PreparedNative,
    admin: Option<&Path>,
) -> Result<(), ProtocolError> {
    if native.moves_repository_root {
        for (_, path, identity) in &native.linked {
            let pointer = Path::new(".git")
                .join(&identity.git_relative)
                .join("gitdir");
            if read_marker(root, &pointer)?.trim() != path.join(".git").to_string_lossy() {
                return Err(fail(
                    "copied Git worktree backpointer has not been repaired exactly",
                ));
            }
        }
    } else {
        let value = read_marker(root, Path::new(".git"))?;
        let relative = value
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or_else(|| fail("copied Git worktree marker is invalid"))?;
        let expected = native
            .repository_root
            .join(".git")
            .join(&native.identity.git_relative);
        if lexical(&anchor.join(relative))? != expected {
            return Err(fail(
                "copied Git worktree marker names a different common directory",
            ));
        }
        if let Some(admin) = admin
            && read_marker(admin, Path::new("gitdir"))?.trim()
                != anchor.join(".git").to_string_lossy()
        {
            return Err(fail(
                "copied Git worktree backpointer has not been repaired exactly",
            ));
        }
    }
    Ok(())
}

pub(super) fn prepare(
    old: &Path,
    new: &Path,
    native: &PreparedNative,
    id: &str,
) -> Result<Proof, ProtocolError> {
    root_only()?;
    let source_parent = directory_identity(parent(old)?)?;
    let target_parent = directory_identity(parent(new)?)?;
    let source = tree::observe(old)?;
    let source_logical = source.logical_digest(&pointers(native))?;
    let head = head(old, (native.owner_uid, native.owner_gid))?;
    let (admin_source, admin_logical, admin_parent) = if let Some(path) = admin_path(native) {
        verify_links(old, old, native, Some(&path))?;
        let observed = tree::observe_git(&path)?;
        (
            Some(observed.clone()),
            Some(observed.logical_digest(&admin_pointers())?),
            Some(directory_identity(parent(&path)?)?),
        )
    } else {
        verify_links(old, old, native, None)?;
        (None, None, None)
    };
    let fingerprint = hex(&Sha256::digest(
        serde_json::to_vec(&(&source_logical, &admin_logical, &head))
            .map_err(|_| fail("copy fingerprint cannot be encoded"))?,
    ));
    let (_, evidence, evidence_identity) = custody(parent(old)?, id, "source", None)?;
    let mut proof = Proof {
        version: 1,
        id: id.into(),
        source_parent,
        target_parent,
        evidence: evidence_identity,
        source_manifest: String::new(),
        source_logical,
        admin_manifest: None,
        admin_logical,
        fingerprint,
        head,
        phase: Phase::Prepared,
        target_custody: None,
        admin_custody: None,
        admin_parent,
        target_manifest: None,
        held_admin_manifest: None,
    };
    let result = (|| {
        proof.source_manifest = save_manifest(&evidence, "source.json", &source)?;
        if let Some(admin) = &admin_source {
            proof.admin_manifest = Some(save_manifest(&evidence, "admin-source.json", admin)?);
        }
        verify_parents(&proof, old, new)?;
        Ok(proof.clone())
    })();
    if result.is_err() {
        discard_unused(old, &proof)?;
    }
    result
}

pub(super) fn fingerprint(proof: &Proof) -> &str {
    &proof.fingerprint
}

pub(super) fn published(proof: &Proof) -> bool {
    proof.phase == Phase::Published
}

pub(super) fn source_directory_identities(
    proof: &Proof,
    old: &Path,
) -> Result<crate::storage::lifecycle::DirectoryIdentities, ProtocolError> {
    let evidence = open_private(&evidence_path(old, proof)?)?;
    if directory_identity(&evidence_path(old, proof)?)? != proof.evidence {
        return Err(fail("copy artifact evidence custody was replaced"));
    }
    manifest(&evidence, "source.json", &proof.source_manifest)?.directory_identities(old)
}

pub(super) fn directory_rebindings(
    stored: &StoredRelocation,
) -> Result<
    (
        crate::storage::lifecycle::DirectoryIdentities,
        crate::storage::lifecycle::DirectoryIdentities,
    ),
    ProtocolError,
> {
    let proof = stored
        .native
        .copy_proof
        .as_ref()
        .ok_or_else(|| fail("copy artifact manifest proof missing"))?;
    if proof.phase != Phase::Published {
        return Err(fail(
            "copy artifacts cannot rebind before verified publication",
        ));
    }
    let old = Path::new(&stored.receipt.old_path);
    let new = Path::new(&stored.receipt.new_path);
    verify_parents(proof, old, new)?;
    let evidence = open_private(&evidence_path(old, proof)?)?;
    let source = manifest(&evidence, "source.json", &proof.source_manifest)?;
    let target = manifest(
        &evidence,
        "target.json",
        proof
            .target_manifest
            .as_deref()
            .ok_or_else(|| fail("copy artifact target manifest missing"))?,
    )?;
    if source.logical_digest(&pointers(&stored.native))? != proof.source_logical
        || target.logical_digest(&pointers(&stored.native))? != proof.source_logical
    {
        return Err(fail(
            "copy artifact manifests do not describe the same logical source",
        ));
    }
    Ok((
        source.directory_identities(old)?,
        target.directory_identities(old)?,
    ))
}

pub(super) fn verify(
    proof: &Proof,
    old: &Path,
    new: &Path,
    native: &PreparedNative,
) -> Result<(), ProtocolError> {
    root_only()?;
    verify_parents(proof, old, new)?;
    let evidence = open_private(&evidence_path(old, proof)?)?;
    let source = manifest(&evidence, "source.json", &proof.source_manifest)?;
    if proof.phase != Phase::Published {
        if directory_identity(old)? != native.identity.worktree_root
            || tree::observe(old)? != source
        {
            return Err(fail(
                "original copy source changed; both copies were preserved",
            ));
        }
    } else if !crate::storage::fs::absent(old)? {
        return Err(fail(
            "old source path was reused; the replacement was preserved",
        ));
    }
    let target = tree::observe(new)?;
    if target.logical_digest(&pointers(native))? != proof.source_logical {
        return Err(fail(
            "copied destination content, permissions, ACLs, attributes, timestamps or hardlinks differ from the prepared source",
        ));
    }
    if let Some(expected) = &proof.target_manifest
        && target != manifest(&evidence, "target.json", expected)?
    {
        return Err(fail(
            "verified destination file identities changed; the original source was preserved",
        ));
    }
    let admin = admin_path(native);
    verify_links(new, new, native, admin.as_deref())?;
    if let Some(admin) = &admin {
        if directory_identity(parent(admin)?)?
            != proof
                .admin_parent
                .as_deref()
                .ok_or_else(|| fail("copy Git admin parent proof missing"))?
        {
            return Err(fail("copy Git admin parent changed"));
        }
        let observed = tree::observe_git(admin)?;
        if observed.logical_digest(&admin_pointers())?
            != *proof
                .admin_logical
                .as_ref()
                .ok_or_else(|| fail("copy Git admin proof missing"))?
        {
            return Err(fail("copied checkout Git metadata changed"));
        }
        if let Some(expected) = &proof.held_admin_manifest
            && observed != manifest(&evidence, "admin-target.json", expected)?
        {
            return Err(fail(
                "verified destination Git file identities changed; the original source was preserved",
            ));
        }
    }
    if head(new, (native.owner_uid, native.owner_gid))? != proof.head {
        return Err(fail("copied checkout HEAD changed"));
    }
    Ok(())
}

pub(super) fn pin_verified_target(
    stored: &mut StoredRelocation,
    target: &VerifiedTarget,
) -> Result<(), ProtocolError> {
    let proof = stored
        .native
        .copy_proof
        .as_ref()
        .ok_or_else(|| fail("copy target identity proof missing"))?
        .clone();
    let old = Path::new(&stored.receipt.old_path);
    let new = Path::new(&stored.receipt.new_path);
    verify_parents(&proof, old, new)?;
    let evidence = open_private(&evidence_path(old, &proof)?)?;
    let observed = tree::observe(new)?;
    if observed.logical_digest(&pointers(&stored.native))? != proof.source_logical
        || observed
            .entries
            .first()
            .is_none_or(|entry| entry.identity != target.identity.worktree_root)
    {
        return Err(fail(
            "copy destination changed while pinning its verified identity",
        ));
    }
    if stored.native.moves_repository_root
        && observed
            .entries
            .iter()
            .find(|entry| entry.path == b".git")
            .is_none_or(|entry| entry.identity != target.identity.common)
    {
        return Err(fail(
            "copy common Git identity changed while pinning its verified identity",
        ));
    }
    let target_manifest = save_manifest(&evidence, "target.json", &observed)?;
    let held_admin_manifest = if let Some(admin) = admin_path(&stored.native) {
        let observed = tree::observe_git(&admin)?;
        if observed.logical_digest(&admin_pointers())?
            != *proof
                .admin_logical
                .as_ref()
                .ok_or_else(|| fail("copy Git admin proof missing"))?
            || observed
                .entries
                .first()
                .is_none_or(|entry| entry.identity != target.identity.git)
        {
            return Err(fail(
                "copy Git metadata changed while pinning its verified identity",
            ));
        }
        Some(save_manifest(&evidence, "admin-target.json", &observed)?)
    } else {
        None
    };
    crate::storage::ensure_relocation_inactive(&affected_paths(old, new, &stored.native))?;
    let proof = stored.native.copy_proof.as_mut().unwrap();
    proof.target_manifest = Some(target_manifest);
    proof.held_admin_manifest = held_admin_manifest;
    Ok(())
}

fn persist(registry: &Registry, stored: &StoredRelocation) -> Result<(), ProtocolError> {
    registry.database.transaction(|connection| {
        let changed = connection.execute("UPDATE repository_relocations SET native_json=$1 WHERE relocation_id=$2 AND fingerprint=$3 AND state IN ('prepared','verified')",(encode_native(&stored.native)?,&stored.receipt.relocation_id,&stored.receipt.fingerprint))?;
        if changed != 1 { return Err(DatabaseError::Domain(fail("copy transfer is no longer pending"))); }
        Ok(())
    }).map_err(db_error)
}

fn set_phase(
    registry: &Registry,
    stored: &mut StoredRelocation,
    phase: Phase,
) -> Result<(), ProtocolError> {
    stored
        .native
        .copy_proof
        .as_mut()
        .ok_or_else(|| fail("copy custody proof missing"))?
        .phase = phase;
    persist(registry, stored)?;
    #[cfg(test)]
    test_fault::after_phase(stored)?;
    Ok(())
}

fn rename_exact(from: &Path, to: &Path, expected: &str) -> Result<(), ProtocolError> {
    let from_parent = crate::storage::fs::open_directory(parent(from)?)?;
    let to_parent = crate::storage::fs::open_directory(parent(to)?)?;
    let from_absent = crate::storage::fs::absent(from)?;
    let to_absent = crate::storage::fs::absent(to)?;
    if from_absent && !to_absent {
        if directory_identity(to)? != expected {
            return Err(fail("copy custody target was replaced"));
        }
        return Ok(());
    }
    if from_absent || !to_absent || directory_identity(from)? != expected {
        return Err(fail("copy custody source or destination identity changed"));
    }
    unix::renameat_with(
        &from_parent,
        name(from)?,
        &to_parent,
        name(to)?,
        RenameFlags::NOREPLACE,
    )
    .map_err(|_| fail("copy custody rename could not be completed without replacement"))?;
    from_parent
        .sync_all()
        .and_then(|_| to_parent.sync_all())
        .map_err(|_| fail("copy custody rename could not be synchronized"))?;
    if directory_identity(to)? != expected || !crate::storage::fs::absent(from)? {
        return Err(fail("copy custody rename identity could not be confirmed"));
    }
    Ok(())
}

fn lock(evidence: &File) -> Result<File, ProtocolError> {
    let file = File::from(
        unix::openat(
            evidence,
            "lock",
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| fail("copy transfer lock unavailable"))?,
    );
    if !file.metadata().is_ok_and(|metadata| {
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.mode() & 0o077 == 0
            && metadata.nlink() == 1
    }) {
        return Err(fail("copy transfer lock identity is invalid"));
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(fail(
            "another exact copy commit or recovery is still running",
        ));
    }
    Ok(file)
}

fn held_target(
    proof: &Proof,
    old: &Path,
    new: &Path,
    native: &PreparedNative,
) -> Result<PathBuf, ProtocolError> {
    verify_parents(proof, old, new)?;
    let (hold, _, _) = custody(
        parent(new)?,
        &proof.id,
        "target",
        proof.target_custody.as_deref(),
    )?;
    let held = hold.join("verified");
    let target = if proof.phase == Phase::Publishing && crate::storage::fs::absent(&held)? {
        new.to_owned()
    } else {
        held
    };
    let evidence = open_private(&evidence_path(old, proof)?)?;
    let expected = manifest(
        &evidence,
        "target.json",
        proof
            .target_manifest
            .as_deref()
            .ok_or_else(|| fail("protected target manifest missing"))?,
    )?;
    if expected.logical_digest(&pointers(native))? != proof.source_logical {
        return Err(fail(
            "target changed between copy verification and private custody; original source was preserved",
        ));
    }
    if tree::observe(&target)? != expected {
        return Err(fail(
            "protected surviving copy changed; remaining source was preserved",
        ));
    }
    let admin = if let Some(path) = admin_path(native) {
        let (hold, _, _) = custody(
            admin_custody_parent(&path)?,
            &proof.id,
            "admin",
            proof.admin_custody.as_deref(),
        )?;
        let staged = hold.join("metadata");
        let held = if proof.phase == Phase::Publishing && crate::storage::fs::absent(&staged)? {
            path
        } else {
            staged
        };
        let expected = manifest(
            &evidence,
            "admin-target.json",
            proof
                .held_admin_manifest
                .as_deref()
                .ok_or_else(|| fail("protected Git admin manifest missing"))?,
        )?;
        if expected.logical_digest(&admin_pointers())?
            != *proof
                .admin_logical
                .as_ref()
                .ok_or_else(|| fail("copy Git admin logical proof missing"))?
        {
            return Err(fail(
                "Git metadata changed between copy verification and private custody; original source was preserved",
            ));
        }
        if tree::observe_git(&held)? != expected {
            return Err(fail(
                "protected surviving Git metadata changed; remaining source was preserved",
            ));
        }
        Some(held)
    } else {
        None
    };
    verify_links(&target, new, native, admin.as_deref())?;
    Ok(target)
}

fn protected_roots(
    proof: &Proof,
    old: &Path,
    new: &Path,
    native: &PreparedNative,
) -> Result<Vec<PathBuf>, ProtocolError> {
    verify_parents(proof, old, new)?;
    let (hold, _, _) = custody(
        parent(new)?,
        &proof.id,
        "target",
        proof.target_custody.as_deref(),
    )?;
    let mut roots = vec![hold.join("verified")];
    let original = evidence_path(old, proof)?.join("original");
    if !crate::storage::fs::absent(&original)? {
        roots.push(original);
    }
    if let Some(admin) = admin_path(native) {
        let (hold, _, _) = custody(
            admin_custody_parent(&admin)?,
            &proof.id,
            "admin",
            proof.admin_custody.as_deref(),
        )?;
        roots.push(hold.join("metadata"));
    }
    Ok(roots)
}

fn protected_clear(roots: &[PathBuf]) -> Result<(), ProtocolError> {
    // Establish hardlink and native-object membership before reading content.
    // Otherwise an already-open alias could write an early file after its hash
    // was computed and close before the end-of-walk process check.
    let metadata = roots
        .iter()
        .map(|root| tree::observe_metadata(root))
        .collect::<Result<Vec<_>, _>>()?;
    let manifests = metadata.iter().collect::<Vec<_>>();
    safety::ensure(roots, &manifests)
}

pub(super) fn finish(
    registry: &Registry,
    request: &api::Reference,
    caller: &Caller,
) -> Result<(StoredRelocation, File), ProtocolError> {
    let (mut stored, guard) = acquire(registry, request, caller)?;
    if stored.receipt.state == "committed" {
        return Ok((stored, guard));
    }
    let initial = stored.clone();
    let initial_proof = initial.native.copy_proof.as_ref().ok_or_else(|| {
        fail(
            "historical copied relocation lacks content-pinned custody; both copies were preserved",
        )
    })?;
    let old = PathBuf::from(&initial.receipt.old_path);
    let new = PathBuf::from(&initial.receipt.new_path);
    verify_parents(initial_proof, &old, &new)?;
    let evidence_path = evidence_path(&old, initial_proof)?;
    let evidence = open_private(&evidence_path)?;
    let artifact_sources = manifest(&evidence, "source.json", &initial_proof.source_manifest)?
        .directory_identities(&old)?;
    loop {
        let proof = stored
            .native
            .copy_proof
            .as_ref()
            .ok_or_else(|| fail("copy custody proof missing"))?
            .clone();
        verify_parents(&proof, &old, &new)?;
        match proof.phase {
            Phase::Prepared => {
                let target = registry.verify_relocation_target(&stored)?;
                stored.native.target = Some(target);
                let target_manifest =
                    save_manifest(&evidence, "target.json", &tree::observe(&new)?)?;
                let (_, _, identity) = custody(parent(&new)?, &proof.id, "target", None)?;
                let (admin_custody, held_admin_manifest) =
                    if let Some(path) = admin_path(&stored.native) {
                        let observed = tree::observe_git(&path)?;
                        let (_, _, identity) =
                            custody(admin_custody_parent(&path)?, &proof.id, "admin", None)?;
                        (
                            Some(identity),
                            Some(save_manifest(&evidence, "admin-target.json", &observed)?),
                        )
                    } else {
                        (None, None)
                    };
                let proof = stored.native.copy_proof.as_mut().unwrap();
                proof.target_custody = Some(identity);
                proof.target_manifest = Some(target_manifest);
                proof.admin_custody = admin_custody;
                proof.held_admin_manifest = held_admin_manifest;
                set_phase(registry, &mut stored, Phase::TargetHolding)?;
            }
            Phase::TargetHolding => {
                let expected = &stored
                    .native
                    .target
                    .as_ref()
                    .ok_or_else(|| fail("copied target native identity missing"))?
                    .identity
                    .worktree_root;
                let (hold, _, _) = custody(
                    parent(&new)?,
                    &proof.id,
                    "target",
                    proof.target_custody.as_deref(),
                )?;
                rename_exact(&new, &hold.join("verified"), expected)?;
                #[cfg(test)]
                test_fault::after_action(&stored, "target_renamed")?;
                set_phase(registry, &mut stored, Phase::TargetHeld)?;
            }
            Phase::TargetHeld => {
                let next = if admin_path(&stored.native).is_some() {
                    Phase::AdminHolding
                } else {
                    Phase::AdminHeld
                };
                set_phase(registry, &mut stored, next)?;
            }
            Phase::AdminHolding => {
                let path = admin_path(&stored.native)
                    .ok_or_else(|| fail("copy Git admin path missing"))?;
                if directory_identity(parent(&path)?)?
                    != proof
                        .admin_parent
                        .as_deref()
                        .ok_or_else(|| fail("copy Git admin parent proof missing"))?
                {
                    return Err(fail("copy Git admin parent changed"));
                }
                let (hold, _, _) = custody(
                    admin_custody_parent(&path)?,
                    &proof.id,
                    "admin",
                    proof.admin_custody.as_deref(),
                )?;
                rename_exact(&path, &hold.join("metadata"), &stored.native.identity.git)?;
                #[cfg(test)]
                test_fault::after_action(&stored, "admin_renamed")?;
                set_phase(registry, &mut stored, Phase::AdminHeld)?;
            }
            Phase::AdminHeld => {
                held_target(&proof, &old, &new, &stored.native)?;
                let expected = manifest(&evidence, "source.json", &proof.source_manifest)?;
                if tree::observe(&old)? != expected {
                    return Err(fail("source changed before entering copy custody"));
                }
                set_phase(registry, &mut stored, Phase::SourceHolding)?;
            }
            Phase::SourceHolding => {
                rename_exact(
                    &old,
                    &evidence_path.join("original"),
                    &stored.native.identity.worktree_root,
                )?;
                #[cfg(test)]
                test_fault::after_action(&stored, "source_renamed")?;
                set_phase(registry, &mut stored, Phase::BothHeld)?;
            }
            Phase::BothHeld => {
                let protected = protected_roots(&proof, &old, &new, &stored.native)?;
                protected_clear(&protected)?;
                let target = held_target(&proof, &old, &new, &stored.native)?;
                let original = evidence_path.join("original");
                let expected = manifest(&evidence, "source.json", &proof.source_manifest)?;
                if tree::observe(&original)? != expected {
                    return Err(fail("source changed while entering private copy custody"));
                }
                protected_clear(&protected)?;
                // Destination bytes, attributes and directory entries must be
                // durable before a source unlink can become durable.
                for path in &protected {
                    if path != &original {
                        tree::synchronize(path)?;
                    }
                }
                registry
                    .database
                    .read(|connection| {
                        copy_custody_admission(
                            connection,
                            &stored.receipt,
                            &stored.native,
                            &target,
                            &artifact_sources,
                        )
                    })
                    .map_err(db_error)?;
                set_phase(registry, &mut stored, Phase::Retiring)?;
            }
            Phase::Retiring => {
                let protected = protected_roots(&proof, &old, &new, &stored.native)?;
                protected_clear(&protected)?;
                let target = held_target(&proof, &old, &new, &stored.native)?;
                let original = evidence_path.join("original");
                protected_clear(&protected)?;
                for path in &protected {
                    if path != &original {
                        tree::synchronize(path)?;
                    }
                }
                registry
                    .database
                    .read(|connection| {
                        copy_custody_admission(
                            connection,
                            &stored.receipt,
                            &stored.native,
                            &target,
                            &artifact_sources,
                        )
                    })
                    .map_err(db_error)?;
                if !crate::storage::fs::absent(&old)? || !crate::storage::fs::absent(&new)? {
                    return Err(fail(
                        "copy endpoint path was reused; replacements and remaining source were preserved",
                    ));
                }
                if !crate::storage::fs::absent(&original)? {
                    let expected = manifest(&evidence, "source.json", &proof.source_manifest)?;
                    tree::retire(&original, &expected)?;
                    if directory_identity(&original)? != stored.native.identity.worktree_root {
                        return Err(fail("staged original was replaced before retirement"));
                    }
                    unix::unlinkat(&evidence, "original", AtFlags::REMOVEDIR)
                        .map_err(|_| fail("staged original root retirement was interrupted"))?;
                    evidence
                        .sync_all()
                        .map_err(|_| fail("source retirement cannot be synchronized"))?;
                    #[cfg(test)]
                    test_fault::after_action(&stored, "source_removed")?;
                }
                set_phase(registry, &mut stored, Phase::SourceRemoved)?;
            }
            Phase::SourceRemoved => {
                let target = held_target(&proof, &old, &new, &stored.native)?;
                registry
                    .database
                    .read(|connection| {
                        copy_custody_admission(
                            connection,
                            &stored.receipt,
                            &stored.native,
                            &target,
                            &artifact_sources,
                        )
                    })
                    .map_err(db_error)?;
                if !crate::storage::fs::absent(&old)? || !crate::storage::fs::absent(&new)? {
                    return Err(fail(
                        "copy endpoint path was reused; the protected copy was preserved",
                    ));
                }
                set_phase(registry, &mut stored, Phase::Publishing)?;
            }
            Phase::Publishing => {
                let protected = held_target(&proof, &old, &new, &stored.native)?;
                registry
                    .database
                    .read(|connection| {
                        copy_custody_admission(
                            connection,
                            &stored.receipt,
                            &stored.native,
                            &protected,
                            &artifact_sources,
                        )
                    })
                    .map_err(db_error)?;
                if let Some(admin) = admin_path(&stored.native) {
                    let hold = custody_path(admin_custody_parent(&admin)?, &proof.id, "admin")
                        .join("metadata");
                    rename_exact(&hold, &admin, &stored.native.identity.git)?;
                    #[cfg(test)]
                    test_fault::after_action(&stored, "admin_published")?;
                }
                let target = custody_path(parent(&new)?, &proof.id, "target").join("verified");
                let expected = &stored
                    .native
                    .target
                    .as_ref()
                    .ok_or_else(|| fail("copied target native identity missing"))?
                    .identity
                    .worktree_root;
                if !crate::storage::fs::absent(&old)? {
                    return Err(fail(
                        "old source path was reused; the protected copy was preserved",
                    ));
                }
                rename_exact(&target, &new, expected)?;
                #[cfg(test)]
                test_fault::after_action(&stored, "target_published")?;
                set_phase(registry, &mut stored, Phase::Published)?;
            }
            Phase::Published => {
                verify(&proof, &old, &new, &stored.native)?;
                return Ok((stored, guard));
            }
        }
    }
}

pub(super) fn acquire(
    registry: &Registry,
    request: &api::Reference,
    caller: &Caller,
) -> Result<(StoredRelocation, File), ProtocolError> {
    root_only()?;
    let stored = registry.relocation_reference(request, caller)?;
    let proof = stored.native.copy_proof.as_ref().ok_or_else(|| {
        fail(
            "historical copied relocation lacks content-pinned custody; both copies were preserved",
        )
    })?;
    let old = Path::new(&stored.receipt.old_path);
    let new = Path::new(&stored.receipt.new_path);
    verify_parents(proof, old, new)?;
    let directory = open_private(&evidence_path(old, proof)?)?;
    let guard = lock(&directory)?;
    let stored = registry.relocation_reference(request, caller)?;
    Ok((stored, guard))
}

pub(super) fn cancel_allowed(proof: &Proof) -> Result<(), ProtocolError> {
    if proof.phase != Phase::Prepared {
        return Err(fail(
            "copied relocation already holds protected data; complete its recovery before cancellation",
        ));
    }
    Ok(())
}

pub(super) fn cleanup(stored: &StoredRelocation) -> Result<(), ProtocolError> {
    if !matches!(stored.receipt.state.as_str(), "committed" | "cancelled") {
        return Err(fail(
            "copy custody cleanup requires a terminal relocation receipt",
        ));
    }
    let Some(proof) = &stored.native.copy_proof else {
        return Ok(());
    };
    let old = Path::new(&stored.receipt.old_path);
    let new = Path::new(&stored.receipt.new_path);
    let mut directories = vec![(evidence_path(old, proof)?, proof.evidence.clone(), "source")];
    if let Some(identity) = &proof.target_custody {
        directories.push((
            custody_path(parent(new)?, &proof.id, "target"),
            identity.clone(),
            "target",
        ));
    }
    if let Some(identity) = &proof.admin_custody {
        let admin = admin_path(&stored.native)
            .ok_or_else(|| fail("copy admin custody cleanup proof missing"))?;
        directories.push((
            custody_path(admin_custody_parent(&admin)?, &proof.id, "admin"),
            identity.clone(),
            "admin",
        ));
    }
    cleanup_directories(directories, &proof.id)
}

/// This is called only when prepare did not reach a possible COMMIT, or its
/// successful transaction returned another idempotent winner. It cannot retire
/// held source/target data and never treats a transport error as rollback.
pub(super) fn discard_unused(old: &Path, proof: &Proof) -> Result<(), ProtocolError> {
    if proof.phase != Phase::Prepared
        || proof.target_custody.is_some()
        || proof.admin_custody.is_some()
    {
        return Err(fail(
            "copy evidence may already own a transfer; unused cleanup refused",
        ));
    }
    let path = evidence_path(old, proof)?;
    if crate::storage::fs::absent(&path)? {
        return Ok(());
    }
    let directory = open_private(&path)?;
    if directory_identity(parent(old)?)? != proof.source_parent
        || directory_identity(&path)? != proof.evidence
        || read_private(&directory, "owner")? != marker(&proof.id, "source")
    {
        return Err(fail(
            "unused copy evidence identity changed; cleanup preserved it",
        ));
    }
    cleanup_directories(vec![(path, proof.evidence.clone(), "source")], &proof.id)
}

#[cfg(not(target_os = "linux"))]
fn cleanup_directories(_: Vec<(PathBuf, String, &str)>, _: &str) -> Result<(), ProtocolError> {
    Err(fail("verified copy custody cleanup requires Linux"))
}

#[cfg(target_os = "linux")]
fn cleanup_directories(
    directories: Vec<(PathBuf, String, &str)>,
    id: &str,
) -> Result<(), ProtocolError> {
    for (path, identity, role) in directories {
        if crate::storage::fs::absent(&path)? {
            continue;
        }
        let directory = open_private(&path)?;
        if directory_identity(&path)? != identity {
            return Err(fail(
                "terminal copy custody was replaced; cleanup preserved it",
            ));
        }
        let mut names = Vec::new();
        for entry in unix::Dir::read_from(&directory)
            .map_err(|_| fail("terminal copy custody cannot be listed"))?
        {
            let entry = entry.map_err(|_| fail("terminal copy custody changed during cleanup"))?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let name = std::str::from_utf8(bytes)
                .map_err(|_| fail("terminal copy custody contains unplanned data"))?
                .to_owned();
            if !matches!(
                name.as_str(),
                "owner"
                    | "lock"
                    | "source.json"
                    | "admin-source.json"
                    | "target.json"
                    | "admin-target.json"
            ) {
                return Err(fail(
                    "terminal copy custody contains unplanned data; cleanup preserved it",
                ));
            }
            if role != "source" && name != "owner" {
                return Err(fail(
                    "terminal copy custody contains unplanned data; cleanup preserved it",
                ));
            }
            let file = File::from(
                unix::openat(
                    &directory,
                    name.as_str(),
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                    Mode::empty(),
                )
                .map_err(|_| fail("terminal copy custody entry identity unavailable"))?,
            );
            let metadata = file
                .metadata()
                .map_err(|_| fail("terminal copy custody entry metadata unavailable"))?;
            if !metadata.is_file()
                || metadata.uid() != 0
                || metadata.nlink() != 1
                || metadata.mode() & 0o077 != 0
            {
                return Err(fail(
                    "terminal copy custody contains an unowned entry; cleanup preserved it",
                ));
            }
            if name == "owner" && read_private(&directory, "owner")? != marker(id, role) {
                return Err(fail(
                    "terminal copy custody marker changed; cleanup preserved it",
                ));
            }
            names.push((name, metadata.dev(), metadata.ino()));
        }
        names.sort_by_key(|(name, _, _)| name == "owner");
        for (name, device, inode) in names {
            let metadata = unix::statat(&directory, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| fail("terminal copy custody entry changed before cleanup"))?;
            if metadata.st_dev != device || metadata.st_ino != inode {
                return Err(fail(
                    "terminal copy custody entry was replaced; cleanup preserved it",
                ));
            }
            unix::unlinkat(&directory, name.as_str(), AtFlags::empty())
                .map_err(|_| fail("terminal copy custody cleanup was interrupted"))?;
        }
        directory
            .sync_all()
            .map_err(|_| fail("terminal copy custody cleanup cannot be synchronized"))?;
        if directory_identity(&path)? != identity {
            return Err(fail(
                "terminal copy custody was replaced; cleanup preserved it",
            ));
        }
        let parent = crate::storage::fs::open_directory(parent(&path)?)?;
        unix::unlinkat(&parent, name(&path)?, AtFlags::REMOVEDIR)
            .map_err(|_| fail("terminal copy custody directory cleanup was interrupted"))?;
        parent
            .sync_all()
            .map_err(|_| fail("terminal copy custody parent cleanup cannot be synchronized"))?;
    }
    Ok(())
}
