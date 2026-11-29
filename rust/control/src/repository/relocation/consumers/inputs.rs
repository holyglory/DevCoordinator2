//! Bounded, no-follow source inputs. Only digests enter relocation receipts.
use super::*;
use std::io::Read;

fn locations(source: &Path, generations: &[(u32, PathBuf)]) -> Vec<PathBuf> {
    let mut roots = vec![source.to_path_buf()];
    roots.extend(generations.iter().map(|(_, path)| path.clone()));
    roots.sort();
    roots.dedup();
    roots
}

fn files(specification: &serde_json::Value) -> Result<Vec<PathBuf>, DatabaseError> {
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

fn bound(bytes: &[u8], root: &Path, old: &Path) -> bool {
    let text = String::from_utf8_lossy(bytes);
    if text_bound(&text, old) {
        return true;
    }
    // Relative references inside the moving tree keep their meaning. A sibling
    // configuration reaching into that tree does depend on its old location.
    if root.starts_with(old) {
        return false;
    }
    text.split(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '\'' | '"' | '[' | ']' | '{' | '}' | ',' | '=' | ':' | ';'
            )
    })
    .filter(|token| token.starts_with("./") || token.starts_with("../") || token.starts_with('/'))
    .any(|token| {
        let candidate = root.join(token);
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
        path_bound(&normalized, old)
    })
}

pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>, DatabaseError> {
    let parent = path
        .parent()
        .ok_or_else(|| DatabaseError::Domain(blocked("deployment input path is invalid")))?;
    if crate::storage::fs::absent(path).map_err(DatabaseError::Domain)? {
        return Ok(None);
    }
    let parent = crate::storage::fs::open_directory(parent).map_err(DatabaseError::Domain)?;
    let file = rustix::fs::openat(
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
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DatabaseError::Domain(blocked("deployment input cannot be read")))?;
    if bytes.len() > 1024 * 1024 {
        return Err(blocked("deployment input exceeds its inspected bound").into());
    }
    Ok(Some(bytes))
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
) -> Result<String, DatabaseError> {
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
    let mut snapshots = Vec::new();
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
        let saved = crate::repository_config::normalized_saved_specification(specification)
            .map_err(|_| {
                DatabaseError::Domain(blocked(
                    "saved deployment component specification is invalid",
                ))
            })?;
        if root == source && declared.canonical(source_kind) != saved {
            return Err(blocked("deployment source configuration changed since apply; reconcile it before relocation").into());
        }
        for relative in files(&declared.canonical(source_kind))? {
            let logical = root.join(&relative);
            let physical = relocated_path(&logical, old, relocated);
            let bytes = read(&physical)?.ok_or_else(|| {
                DatabaseError::Domain(blocked("retained deployment input is missing"))
            })?;
            if bound(&bytes, &root, old) {
                return Err(blocked("deployment configuration or environment still refers to the old source path; rebind it before relocation").into());
            }
            let sha = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            snapshots.push((logical, sha));
        }
    }
    Ok(digest(&serde_json::json!(snapshots)))
}
