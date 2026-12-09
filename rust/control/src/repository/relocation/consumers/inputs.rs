//! Bounded, no-follow source inputs. Only digests enter relocation receipts.
use super::*;
use std::io::Read;
use std::os::unix::fs::MetadataExt;

pub(super) struct InputEvidence {
    pub bytes: Vec<u8>,
    pub identity: (u64, u64, u32, u32, u32),
}

pub(super) struct VerifiedInputs {
    pub fingerprint: String,
    pub unapplied_draft: bool,
}

pub(super) fn locations(source: &Path, generations: &[(u32, PathBuf)]) -> Vec<PathBuf> {
    let mut roots = vec![source.to_path_buf()];
    roots.extend(generations.iter().map(|(_, path)| path.clone()));
    roots.sort();
    roots.dedup();
    roots
}

pub(super) fn files(specification: &serde_json::Value) -> Result<Vec<PathBuf>, DatabaseError> {
    let mut files = vec![PathBuf::from(".devcoordinator.toml")];
    if let Some(components) = specification
        .get("components")
        .and_then(serde_json::Value::as_array)
    {
        for component in components {
            if let Some(names) = component
                .get("compose_files")
                .and_then(serde_json::Value::as_array)
            {
                files.extend(
                    names
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(PathBuf::from),
                );
            }
            if let Some(name) = component
                .get("compose_env_file")
                .and_then(serde_json::Value::as_str)
            {
                files.push(PathBuf::from(name));
            }
        }
    }
    for file in &files {
        if file.as_os_str().is_empty()
            || file
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(blocked("saved deployment configuration path is invalid").into());
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

#[derive(Clone, Copy)]
pub(super) enum Reference {
    Literal,
    Resolved,
    Unresolved(&'static str),
}

impl Reference {
    pub(super) fn diagnostic(self) -> &'static str {
        match self {
            Self::Literal => "The declaration contains the moving path.",
            Self::Resolved => "A declaration argument resolves into the moving checkout.",
            Self::Unresolved(reason) => reason,
        }
    }
}

pub(super) fn bound(bytes: &[u8], root: &Path, old: &Path) -> bool {
    reference(bytes, root, old, false, None).is_some()
}

pub(super) fn scoped_bound(bytes: &[u8], root: &Path, old: &Path) -> bool {
    scoped_reference(bytes, root, old, None).is_some()
}

pub(super) fn scoped_reference(
    bytes: &[u8],
    root: &Path,
    old: &Path,
    relocated: Option<&Path>,
) -> Option<Reference> {
    reference(bytes, root, old, true, relocated)
}

fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '\'' | '"' | '[' | ']' | '{' | '}' | ',' | '=' | ':' | ';'
            )
    })
}

/// The legacy scanner stops at its first possible reference. Recheck all
/// tokens before excusing an unresolved one, so an earlier miss cannot hide
/// a later real dependency. Fingerprint each actual unresolved lookup.
pub(super) fn missing_argument_proof(
    bytes: &[u8],
    root: &Path,
    old: &Path,
    new: &Path,
) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text_bound(text, old)
        || text_bound(text, new)
        || root.starts_with(old)
        || root.starts_with(new)
    {
        return None;
    }
    let mut hits = Vec::new();
    let distinct = tokens(text)
        .filter(|token| !token.is_empty())
        .collect::<std::collections::BTreeSet<_>>();
    for token in distinct {
        let candidate = root.join(token);
        let lexical = normalized(&candidate);
        if path_bound(&candidate, old)
            || path_bound(&candidate, new)
            || path_bound(&lexical, old)
            || path_bound(&lexical, new)
        {
            return None;
        }
        match crate::repository_config::canonicalize_allow_missing(&candidate) {
            Ok(path) if path.starts_with(old) || path.starts_with(new) => return None,
            Ok(_) => {}
            Err(()) if unresolved_reference(&candidate).is_none() => {}
            Err(()) => {
                hits.push((token, super::missing_argument::prove(&candidate, old, new)?));
            }
        }
    }
    (!hits.is_empty()).then(|| digest(&serde_json::json!(hits)))
}

/// A configuration can reach the source through an installed skill link. Pin
/// each external test argument to the same relative target and native object
/// before and after the move. Missing tails retain their closest existing parent.
pub(super) fn test_alias_fingerprint(
    bytes: &[u8],
    root: &Path,
    old: &Path,
    physical: &Path,
) -> Result<Option<String>, DatabaseError> {
    if root.starts_with(old) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(bytes);
    let mut targets = std::collections::BTreeMap::new();
    for token in tokens(&text)
        .filter(|token| !token.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let path = root.join(token);
        if path.starts_with(old) {
            continue;
        }
        let Ok(resolved) = crate::repository_config::canonicalize_allow_missing(&path) else {
            continue;
        };
        let Ok(relative) = resolved.strip_prefix(physical) else {
            continue;
        };
        let mut existing = resolved.as_path();
        let metadata = loop {
            match std::fs::metadata(existing) {
                Ok(metadata) => break metadata,
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound && existing != physical =>
                {
                    existing = existing.parent().expect("contained target has a parent")
                }
                Err(_) => {
                    return Err(
                        blocked("the resolved deployment test target is unavailable").into(),
                    );
                }
            }
        };
        let anchor = existing
            .strip_prefix(physical)
            .expect("contained existing parent");
        targets.insert(
            token,
            (
                relative.to_owned(),
                anchor.to_owned(),
                metadata.dev(),
                metadata.ino(),
                metadata.mode(),
                metadata.uid(),
                metadata.gid(),
            ),
        );
    }
    Ok((!targets.is_empty()).then(|| digest(&serde_json::json!(targets))))
}

fn normalized(candidate: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in candidate.components() {
        match part {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            part => normalized.push(part.as_os_str()),
        }
    }
    normalized
}

fn reference(
    bytes: &[u8],
    root: &Path,
    old: &Path,
    bare_relative: bool,
    relocated: Option<&Path>,
) -> Option<Reference> {
    let text = String::from_utf8_lossy(bytes);
    if text_bound(&text, old) {
        return Some(Reference::Literal);
    }
    // Relative references inside the moving tree keep their meaning. A sibling
    // configuration reaching into that tree does depend on its old location.
    if root.starts_with(old) {
        return None;
    }
    tokens(&text)
        .filter(|token| {
            !token.is_empty()
                && (bare_relative
                    || token.starts_with("./")
                    || token.starts_with("../")
                    || token.starts_with('/'))
        })
        .find_map(|token| {
            let candidate = root.join(token);
            let normalized = normalized(&candidate);
            if path_bound(&normalized, old) {
                return Some(Reference::Resolved);
            }
            if !bare_relative {
                return None;
            }
            match crate::repository_config::canonicalize_allow_missing(&normalized) {
                Ok(path) => (path.starts_with(old)
                    || relocated.is_some_and(|p| path.starts_with(p)))
                .then_some(Reference::Resolved),
                Err(()) => unresolved_reference(&normalized),
            }
        })
}

// A regular file cannot act as a directory, and the filesystem itself enforces
// its component length limit. Verify the offending component beneath a parent
// opened from / without following any symlinks. If an alias, permission error,
// or other unknown prevents that proof, preserve the possible dependency.
fn unresolved_reference(path: &Path) -> Option<Reference> {
    use rustix::io::Errno;
    let error = std::fs::symlink_metadata(path).err();
    let code = error.as_ref().and_then(std::io::Error::raw_os_error);
    if code.is_some_and(|code| {
        code == Errno::NOTDIR.raw_os_error() || code == Errno::NAMETOOLONG.raw_os_error()
    }) && has_unusable_component(path)
    {
        return None;
    }
    let reason = match error.map(|e| e.kind()) {
        Some(std::io::ErrorKind::PermissionDenied) => {
            "A declaration argument could not be inspected with the daemon's permissions."
        }
        Some(std::io::ErrorKind::NotFound) | None => {
            "A declaration argument has an unresolved ancestor or symbolic link."
        }
        Some(std::io::ErrorKind::NotADirectory) => {
            "A declaration argument traverses a non-directory through an unverified parent or alias."
        }
        _ => "The filesystem could not establish the target of a declaration argument.",
    };
    Some(Reference::Unresolved(reason))
}

fn has_unusable_component(path: &Path) -> bool {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};
    use rustix::io::Errno;
    use std::path::Component;

    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return false;
    }
    let Ok(mut parent) = crate::storage::fs::open_directory(Path::new("/")) else {
        return false;
    };
    let flags =
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    while let Some(Component::Normal(name)) = parts.next() {
        match openat(&parent, name, flags, Mode::empty()) {
            Ok(child) => parent = child.into(),
            Err(Errno::NAMETOOLONG) => return true,
            Err(Errno::NOTDIR) if parts.peek().is_some() => {
                return statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)
                    .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::RegularFile);
            }
            Err(_) => return false,
        }
    }
    false
}

pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>, DatabaseError> {
    Ok(read_evidence(path)?.map(|input| input.bytes))
}

pub(super) fn read_evidence(path: &Path) -> Result<Option<InputEvidence>, DatabaseError> {
    let parent = path
        .parent()
        .ok_or_else(|| DatabaseError::Domain(blocked("deployment input path is invalid")))?;
    if crate::storage::fs::absent(path).map_err(DatabaseError::Domain)? {
        return Ok(None);
    }
    let parent = crate::storage::fs::open_directory(parent).map_err(DatabaseError::Domain)?;
    let mut file = rustix::fs::openat(
        &parent,
        path.file_name().unwrap(),
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|_| {
        DatabaseError::Domain(blocked(
            "deployment input cannot be opened without following links",
        ))
    })?;
    let metadata = file
        .metadata()
        .map_err(|_| DatabaseError::Domain(blocked("deployment input metadata is unavailable")))?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return Err(blocked("deployment input is not a bounded regular file").into());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DatabaseError::Domain(blocked("deployment input cannot be read")))?;
    if bytes.len() > 1024 * 1024 {
        return Err(blocked("deployment input exceeds its inspected bound").into());
    }
    let after = file
        .metadata()
        .map_err(|_| DatabaseError::Domain(blocked("deployment input metadata is unavailable")))?;
    let snapshot = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.mode(),
            m.uid(),
            m.gid(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if bytes.len() as u64 != metadata.len() || snapshot(&metadata) != snapshot(&after) {
        return Err(blocked("deployment input changed during inspection").into());
    }
    Ok(Some(InputEvidence {
        bytes,
        identity: (
            metadata.dev(),
            metadata.ino(),
            metadata.mode(),
            metadata.uid(),
            metadata.gid(),
        ),
    }))
}

pub(super) fn configuration_bound(
    source: &Path,
    generations: &[(u32, PathBuf)],
    specification: &serde_json::Value,
    old: &Path,
    relocated: Option<&Path>,
) -> Result<bool, DatabaseError> {
    for root in locations(source, generations) {
        for relative in files(specification)? {
            let path = relocated_path(&root.join(relative), old, relocated);
            if let Some(bytes) = read(&path)?
                && bound(&bytes, &root, old)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify(
    source: &Path,
    generations: &[(u32, PathBuf)],
    specification: &serde_json::Value,
    name: &str,
    source_kind: &str,
    old: &Path,
    relocated: Option<&Path>,
    allow_draft: bool,
    current: Option<u32>,
    scoped_configuration: bool,
    allow_stopped_rebind: bool,
    external_reads: Option<&super::external_reads::Reads>,
    owned_environment: Option<&super::owned_environment::OwnedEnvironment>,
) -> Result<VerifiedInputs, DatabaseError> {
    if specification
        .get("name")
        .and_then(serde_json::Value::as_str)
        != Some(name)
        || specification
            .get("source")
            .and_then(serde_json::Value::as_str)
            != Some(source_kind)
    {
        return Err(blocked("saved deployment specification does not match its identity").into());
    }
    let saved =
        crate::repository_config::normalized_saved_specification(specification).map_err(|_| {
            DatabaseError::Domain(blocked(
                "saved deployment component specification is invalid",
            ))
        })?;
    let mut snapshots = Vec::new();
    let mut draft = None;
    let mut retained_current = None;
    for root in locations(source, generations) {
        let physical = relocated_path(&root, old, relocated);
        let declared =
            crate::repository_config::load_deployment_spec(&physical, name).map_err(|_| {
                DatabaseError::Domain(blocked(
                    "retained deployment source configuration is unavailable or invalid",
                ))
            })?;
        if !declared.sources.iter().any(|source| source == source_kind) {
            return Err(
                blocked("retained deployment configuration no longer declares its source").into(),
            );
        }
        let canonical = declared.canonical(source_kind);
        if root == source && canonical != saved {
            if !allow_draft {
                return Err(blocked("deployment source configuration changed since apply; reconcile it before relocation").into());
            }
            draft = Some(digest(&canonical));
        }
        if root != source
            && generations
                .iter()
                .any(|(number, path)| Some(*number) == current && path == &root)
        {
            retained_current = Some(canonical.clone());
        }
        let mut referenced = files(&canonical)?;
        if root == source && draft.is_some() {
            referenced.extend(files(specification)?);
            referenced.sort();
            referenced.dedup();
        }
        for relative in referenced {
            let logical = root.join(&relative);
            let physical = relocated_path(&logical, old, relocated);
            let bytes = read(&physical)?.ok_or_else(|| {
                DatabaseError::Domain(blocked("retained deployment input is missing"))
            })?;
            let application_bound = if scoped_configuration
                && relative == Path::new(".devcoordinator.toml")
                && scoped_bound(&bytes, &root, old)
            {
                match crate::repository_config::deployment_input_view(
                    &relocated_path(&root, old, relocated),
                    &bytes,
                    name,
                ) {
                    Ok(view) => match (owned_environment, external_reads) {
                        (Some(environment), _) => environment.application_bound(&view, &root, old),
                        (_, Some(reads)) => reads.application_bound(&view, &root, old),
                        _ => super::scoped_inputs::application_bound(&view, &root, old, None),
                    },
                    Err(_) if allow_stopped_rebind => false,
                    Err(_) => {
                        return Err(DatabaseError::Domain(blocked(
                            "retained deployment input ownership is unavailable",
                        )));
                    }
                }
            } else if scoped_configuration {
                scoped_bound(&bytes, &root, old)
                    || scoped_bound(&bytes, logical.parent().unwrap(), old)
            } else {
                bound(&bytes, &root, old)
            };
            if application_bound {
                return Err(blocked("deployment configuration or environment still refers to the old source path; rebind it before relocation").into());
            }
            let sha = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            snapshots.push((logical, sha));
        }
    }
    if let Some(draft) = draft {
        if retained_current
            .as_ref()
            .is_some_and(|current| current != &saved)
        {
            return Err(blocked(
                "retained applied configuration differs from its saved specification",
            )
            .into());
        }
        Ok(VerifiedInputs {
            fingerprint: digest(
                &serde_json::json!({"version":2,"saved_specification":digest(specification),"draft_specification":draft,"inputs":snapshots}),
            ),
            unapplied_draft: true,
        })
    } else {
        Ok(VerifiedInputs {
            fingerprint: digest(&serde_json::json!(snapshots)),
            unapplied_draft: false,
        })
    }
}

/// A removed declaration and its saved recipe can remain as stopped history.
/// Pin every selected regular file and every already absent saved input.
pub(super) fn inactive_source(
    specification: &serde_json::Value,
    name: &str,
    source: &str,
    old: &Path,
    relocated: Option<&Path>,
) -> Result<Option<VerifiedInputs>, DatabaseError> {
    if specification["name"].as_str() != Some(name)
        || specification["source"].as_str() != Some(source)
    {
        return Ok(None);
    }
    let declared = crate::repository_config::decode_saved_components(&specification["components"])
        .map_err(|_| {
            DatabaseError::Domain(blocked("inactive deployment saved components are invalid"))
        })?;
    if declared.is_empty() || declared.iter().any(|c| c.kind.as_str() != "compose") {
        return Ok(None);
    }
    let mut pinned = Vec::new();
    for relative in files(specification)? {
        let logical = old.join(&relative);
        let physical = relocated_path(&logical, old, relocated);
        let identity = match read_evidence(&physical)? {
            Some(data) => {
                if scoped_bound(&data.bytes, old, old)
                    || scoped_bound(&data.bytes, logical.parent().unwrap(), old)
                {
                    return Err(blocked(
                        "inactive deployment input contains an old absolute source reference",
                    )
                    .into());
                }
                Some((data.identity, digest(&serde_json::json!(data.bytes))))
            }
            None if relative == Path::new(".devcoordinator.toml") => return Ok(None),
            None => None,
        };
        pinned.push((logical, identity));
    }
    Ok(Some(VerifiedInputs {
        fingerprint: digest(&serde_json::json!([
            "inactive_saved_worktree",
            specification,
            pinned
        ])),
        unapplied_draft: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provably_unusable_arguments_can_be_ignored_but_aliases_stay_protected() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let selected = root.join("sibling");
        std::fs::create_dir(&selected).unwrap();
        let token = "A".repeat(900);
        assert!(!scoped_bound(token.as_bytes(), &root, &selected));
        assert!(scoped_bound(
            selected.join(&token).as_os_str().as_encoded_bytes(),
            &root,
            &selected
        ));
        std::os::unix::fs::symlink(&selected, root.join("live-alias")).unwrap();
        assert!(scoped_bound(b"live-alias", &root, &selected));
        std::os::unix::fs::symlink("missing", root.join("broken-alias")).unwrap();
        assert!(scoped_bound(b"broken-alias", &root, &selected));
        std::fs::create_dir(root.join("dir")).unwrap();
        assert!(!scoped_bound(
            format!("dir/{token}").as_bytes(),
            &root,
            &selected
        ));
    }
}
