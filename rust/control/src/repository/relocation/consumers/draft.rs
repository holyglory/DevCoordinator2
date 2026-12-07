//! Separate proof of an applied, stopped recipe and an unapplied source draft.
//! It never writes configuration, desired state, environments or native units.
use super::*;

pub(super) type Generation = (u32, PathBuf, Option<String>, bool, String, String);

#[allow(clippy::too_many_arguments)]
pub(super) fn applied_inputs(
    context: Option<&DeploymentInputContext>,
    deployment: &str,
    current: Option<u32>,
    previous: Option<u32>,
    saved_fingerprint: &str,
    generations: &[Generation],
    required_inputs: &[(u32, PathBuf)],
    components: &[RelocationComponent],
    old: &Path,
    allow_stopped_rebind: bool,
    external_reads: Option<&external_reads::Reads>,
) -> Result<String, DatabaseError> {
    if components.is_empty()
        || components.iter().any(|component| {
            component.kind != "process"
                && !(allow_stopped_rebind
                    && component.kind == "postgres"
                    && component.state == "stopped")
        })
    {
        return Err(blocked(
            "unapplied draft relocation currently requires exact stopped process components",
        )
        .into());
    }
    if let Some(current) = current {
        if !generations.iter().any(|(number, _, _, _, fingerprint, _)| {
            *number == current && fingerprint == saved_fingerprint
        }) {
            return Err(blocked(
                "saved applied generation fingerprint does not match its deployment",
            )
            .into());
        }
    } else if previous.is_some()
        || !required_inputs.is_empty()
        || components.iter().any(|component| {
            component.generation.is_some()
                || component.binding_kind.is_some()
                || component.binding_identity.is_some()
        })
    {
        return Err(blocked(
            "unselected deployment still has required generation or runtime inputs",
        )
        .into());
    }
    let mut files = Vec::new();
    for component in components {
        let Some(generation) = component.generation.filter(|number| *number > 0) else {
            continue;
        };
        let context = context.ok_or_else(|| {
            DatabaseError::Domain(blocked(
                "saved process input context is unavailable; preserve its applied environment",
            ))
        })?;
        let canonical = context.deployments.canonicalize().map_err(|_| {
            DatabaseError::Domain(blocked("canonical deployment input root is unavailable"))
        })?;
        let root = crate::storage::fs::open_directory(&canonical).map_err(DatabaseError::Domain)?;
        let root_meta = root.metadata().map_err(|_| {
            DatabaseError::Domain(blocked("deployment input root identity is unavailable"))
        })?;
        use std::os::unix::fs::MetadataExt;
        let root_identity = (
            root_meta.dev(),
            root_meta.ino(),
            root_meta.mode(),
            root_meta.uid(),
            root_meta.gid(),
        );
        let layout = crate::deployment_files::DeploymentFiles::new(
            context.deployments.clone(),
            context.secrets.clone(),
        );
        let path = layout
            .environment_path(deployment, &component.name, generation)
            .map_err(|_| {
                DatabaseError::Domain(blocked("saved process input locator is invalid"))
            })?;
        if path_bound(&path, old) {
            return Err(blocked("saved process input location is affected by the move; retain it for an explicit runtime rebind").into());
        }
        let relative = path.strip_prefix(&context.deployments).map_err(|_| {
            DatabaseError::Domain(blocked("saved process input escaped its configured root"))
        })?;
        let physical = canonical.join(relative);
        let input = inputs::read_evidence(&physical)?.ok_or_else(|| {
            DatabaseError::Domain(blocked("saved applied process environment is missing"))
        })?;
        let safe = match external_reads.filter(|_| component.kind == "process") {
            Some(reads) => reads.saved_environment_matches(&component.name, &input.bytes, old),
            None => !text_bound(&String::from_utf8_lossy(&input.bytes), old),
        };
        if !safe {
            return Err(blocked(
                "saved applied process environment has an unverified source binding",
            )
            .into());
        }
        files.push((
            path,
            root_identity,
            input.identity,
            digest(&serde_json::json!(input.bytes)),
        ));
    }
    Ok(digest(
        &serde_json::json!({"version":2,"applied_process_inputs":files}),
    ))
}
