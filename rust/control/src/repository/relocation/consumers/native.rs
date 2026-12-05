//! Native stopped identity proof. This module observes runtime resources only;
//! it never stops, removes or recreates a deployment during source relocation.
use super::*;
use crate::docker::{DockerControl, ExactContainerId};
use crate::systemd::SystemdControl;
use std::collections::BTreeMap;

pub(super) fn references(
    components: &[RelocationComponent],
    old: &Path,
) -> Result<bool, DatabaseError> {
    for component in components {
        match (
            component.binding_kind.as_deref(),
            component.binding_identity.as_deref(),
        ) {
            (Some("container"), Some(identity)) => {
                let identity = ExactContainerId::parse(identity.to_owned()).map_err(|_| {
                    DatabaseError::Domain(blocked("deployment container identity is invalid"))
                })?;
                let info = crate::docker::DockerCli::system()
                    .inspect(&identity)
                    .map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment container path dependencies cannot be inspected",
                        ))
                    })?;
                if value_bound(&info, old) {
                    return Ok(true);
                }
            }
            (Some("compose"), Some(project)) => {
                let docker = crate::docker::DockerCli::system();
                for identity in docker.compose_container_ids(project).map_err(|_| {
                    DatabaseError::Domain(blocked(
                        "deployment Compose path dependencies cannot be inspected",
                    ))
                })? {
                    let info = docker.inspect(&identity).map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment Compose container path dependencies cannot be inspected",
                        ))
                    })?;
                    if value_bound(&info, old) {
                        return Ok(true);
                    }
                }
            }
            (Some("unit"), Some(identity)) => {
                let values = crate::systemd::SystemdCli::default()
                    .show_unit(
                        identity,
                        &[
                            "LoadState",
                            "WorkingDirectory",
                            "ExecStart",
                            "EnvironmentFiles",
                        ],
                    )
                    .map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment process path dependencies cannot be inspected",
                        ))
                    })?;
                if values.is_empty() {
                    return Err(
                        blocked("deployment process path dependencies cannot be proven").into(),
                    );
                }
                if values.iter().any(|(_, value)| text_bound(value, old)) {
                    return Ok(true);
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify(
    deployment: &str,
    repository: &str,
    worktree: &str,
    uid: u32,
    generations: &[(u32, PathBuf)],
    specification: &serde_json::Value,
    old: &Path,
    relocated: Option<&Path>,
    components: &mut [RelocationComponent],
    allow_compose_rebind: bool,
    inactive_history: bool,
    expected_projects: &BTreeMap<String, String>,
    current_generation: Option<u32>,
    input_context: Option<&DeploymentInputContext>,
    allow_unbound_failed_process: bool,
) -> Result<(), DatabaseError> {
    let declared = specification.get("components").cloned().ok_or_else(|| {
        DatabaseError::Domain(blocked(
            "saved deployment component specification is missing",
        ))
    })?;
    let declared = crate::repository_config::decode_saved_components(&declared).map_err(|_| {
        DatabaseError::Domain(blocked(
            "saved deployment component specification is invalid",
        ))
    })?;
    if declared.len() != components.len() {
        return Err(blocked("saved deployment component inventory changed").into());
    }
    for component in components {
        let spec = declared
            .iter()
            .find(|spec| spec.name == component.name && spec.kind.as_str() == component.kind)
            .ok_or_else(|| {
                DatabaseError::Domain(blocked(
                    "saved deployment component identity differs from its specification",
                ))
            })?;
        let raw = specification["components"]
            .as_array()
            .and_then(|values| {
                values.iter().find(|value| {
                    value.get("name").and_then(serde_json::Value::as_str)
                        == Some(component.name.as_str())
                })
            })
            .ok_or_else(|| {
                DatabaseError::Domain(blocked("saved component source identity is missing"))
            })?;
        let expected = if raw.get("compose_file").is_some() {
            // The strict decoder above proved the exact historic process form.
            // Its existing receipt hashes the raw shape, not newly added no-op
            // Compose fields. Never rewrite that historical identity.
            crate::deployment_state::DeploymentStore::fingerprint(raw)
        } else {
            crate::deployment_state::DeploymentStore::component_fingerprint(spec)
        };
        if component.spec_fingerprint != expected {
            return Err(blocked(
                "deployment component fingerprint differs from its saved specification",
            )
            .into());
        }
        if !crate::deployment_state::DeploymentStore::is_owned(spec) {
            continue;
        }
        if component.desired_state != "stopped" || component.state != "stopped" {
            return Err(blocked(
                "deployment-bound relocation requires every affected owned component to be stopped",
            )
            .into());
        }
        match (
            component.binding_kind.as_deref(),
            component.binding_identity.as_deref(),
        ) {
            (None, None)
                if generations.is_empty()
                    && allow_unbound_failed_process
                    && component.kind == "process"
                    && component.generation.is_none() =>
            {
                let proof = super::unbound::prove(input_context, deployment, &component.name, uid)?;
                component
                    .runtime_fields
                    .insert("unbound_process_absence".into(), proof.clone());
                component.runtime_fingerprint = proof;
            }
            (None, None) if generations.is_empty() => {}
            (None, None)
                if allow_unbound_failed_process
                    && component.kind == "process"
                    && component.generation.is_none() =>
            {
                let proof = super::unbound::prove(input_context, deployment, &component.name, uid)?;
                component
                    .runtime_fields
                    .insert("unbound_process_absence".into(), proof.clone());
                component.runtime_fingerprint = proof;
            }
            (Some("unit"), Some(identity)) if component.kind == "process" => {
                let generation = component.generation.ok_or_else(|| {
                    DatabaseError::Domain(blocked(
                        "deployment process generation identity is missing",
                    ))
                })?;
                let suffix = format!("-{deployment}-{}-g{generation}.service", component.name);
                if !identity.ends_with(&suffix)
                    || identity.contains('/')
                    || identity.len() <= suffix.len()
                {
                    return Err(blocked(
                        "deployment process binding does not match its recorded identity",
                    )
                    .into());
                }
                let systemd = crate::systemd::SystemdCli::default();
                let values = systemd
                    .show_unit(
                        identity,
                        &[
                            "Id",
                            "LoadState",
                            "ActiveState",
                            "MainPID",
                            "ControlGroup",
                            "WorkingDirectory",
                            "User",
                            "EnvironmentFiles",
                            "ExecStart",
                        ],
                    )
                    .map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment process runtime identity is unavailable",
                        ))
                    })?;
                let values: BTreeMap<_, _> = values.into_iter().collect();
                let load = values.get("LoadState").map(String::as_str);
                if values.get("Id").map(String::as_str) != Some(identity)
                    || !matches!(load, Some("loaded" | "not-found"))
                {
                    return Err(
                        blocked("deployment process runtime identity cannot be proven").into(),
                    );
                }
                let mut environments = Vec::new();
                if load == Some("loaded") {
                    if !matches!(
                        values.get("ActiveState").map(String::as_str),
                        Some("inactive" | "failed")
                    ) || values.get("MainPID").map(String::as_str) != Some("0")
                    {
                        return Err(blocked(
                            "deployment process is active despite its stopped record",
                        )
                        .into());
                    }
                    let cgroup = systemd.control_group_path(identity).map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment process cgroup cannot be inspected",
                        ))
                    })?;
                    if !systemd.prove_cgroup_empty(cgroup.as_deref(), std::time::Duration::ZERO) {
                        return Err(
                            blocked("deployment process still has running descendants").into()
                        );
                    }
                    if values
                        .get("User")
                        .and_then(|value| value.parse::<u32>().ok())
                        != Some(uid)
                    {
                        return Err(blocked(
                            "deployment process runtime owner differs from its recorded owner",
                        )
                        .into());
                    }
                    let root = generations
                        .iter()
                        .find(|(number, _)| *number == generation)
                        .map(|(_, path)| path)
                        .ok_or_else(|| {
                            DatabaseError::Domain(blocked(
                                "deployment process generation receipt is missing",
                            ))
                        })?;
                    let expected = root.join(&spec.cwd);
                    let working = values
                        .get("WorkingDirectory")
                        .map(PathBuf::from)
                        .ok_or_else(|| {
                            DatabaseError::Domain(blocked(
                                "deployment process working directory is unavailable",
                            ))
                        })?;
                    if working != expected && working != relocated_path(&expected, old, relocated) {
                        return Err(blocked("deployment process working directory differs from its retained generation").into());
                    }
                    // An unchanged service can be recreated by start_persistent.
                    // Absolute command/environment dependencies need explicit rebinding.
                    if values
                        .get("ExecStart")
                        .is_some_and(|value| text_bound(value, old))
                    {
                        return Err(blocked(
                            "deployment process command still contains an old source path",
                        )
                        .into());
                    }
                    if let Some(environment) = values.get("EnvironmentFiles") {
                        for entry in environment.split(" (ignore_errors=") {
                            let path = entry
                                .split_once(") ")
                                .map_or(entry, |(_, path)| path)
                                .trim();
                            if !path.starts_with('/') {
                                continue;
                            }
                            let path = Path::new(path);
                            let bytes = inputs::read(path)?.ok_or_else(|| {
                                DatabaseError::Domain(blocked(
                                    "deployment process saved environment is missing",
                                ))
                            })?;
                            if text_bound(&String::from_utf8_lossy(&bytes), old) {
                                return Err(blocked("deployment process saved environment contains an old source path").into());
                            }
                            environments
                                .push((path.to_path_buf(), digest(&serde_json::json!(bytes))));
                        }
                    }
                }
                component.runtime_fingerprint = digest(&serde_json::json!([values, environments]));
            }
            (Some("container"), Some(identity)) => {
                let stopped_rebind_container = allow_compose_rebind
                    && component.state != "running"
                    && component.kind != "postgres";
                let identity = ExactContainerId::parse(identity.to_owned()).map_err(|_| {
                    DatabaseError::Domain(blocked("deployment container identity is invalid"))
                })?;
                let info = match crate::docker::DockerCli::system().inspect(&identity) {
                    Ok(info) => info,
                    Err(_) if stopped_rebind_container || component.kind == "postgres" => {
                        if stopped_rebind_container {
                            component.compose_rebind_required = true;
                        }
                        component.runtime_fingerprint = digest(&serde_json::json!({
                            "missing_stopped_container": identity.to_string()
                        }));
                        continue;
                    }
                    Err(_) => {
                        return Err(blocked(
                            "deployment container runtime identity is unavailable",
                        )
                        .into());
                    }
                };
                if !stopped_rebind_container && component.kind != "postgres" {
                    verify_container_identity(
                        &info, &identity, deployment, repository, worktree, component,
                    )?;
                } else if stopped_rebind_container {
                    component.compose_rebind_required = true;
                }
                if value_bound(&info, old) {
                    return Err(blocked("deployment container still binds the old source path; recreate its binding before relocation").into());
                }
                component.container_ids = vec![identity.to_string()];
                component.runtime_fingerprint = digest(&info);
            }
            (Some("compose"), Some(project)) => {
                if expected_projects.get(&component.name).map(String::as_str) != Some(project) {
                    return Err(blocked(
                        "deployment Compose project differs from its recorded identity",
                    )
                    .into());
                }
                let docker = crate::docker::DockerCli::system();
                let mut identities = docker.compose_container_ids(project).map_err(|_| {
                    DatabaseError::Domain(blocked(
                        "deployment Compose runtime identity is unavailable",
                    ))
                })?;
                identities.sort_by(|left, right| left.as_str().cmp(right.as_str()));
                if inactive_history {
                    if !identities.is_empty()
                        || !docker
                            .compose_runtime_absent(deployment, &component.name, project)
                            .map_err(|_| {
                                DatabaseError::Domain(blocked(
                                    "inactive deployment resource inventory is unavailable",
                                ))
                            })?
                    {
                        return Err(blocked("inactive deployment resources reappeared; retain their exact runtime binding").into());
                    }
                    component.runtime_fingerprint = digest(&serde_json::json!([
                        "absent_compose",
                        deployment,
                        &component.name,
                        project
                    ]));
                    continue;
                }
                if identities.is_empty() {
                    return Err(blocked(
                        "deployment Compose runtime has no verified retained containers",
                    )
                    .into());
                }
                let mut fingerprints = Vec::new();
                for identity in identities {
                    let info = docker.inspect(&identity).map_err(|_| {
                        DatabaseError::Domain(blocked(
                            "deployment Compose container identity is unavailable",
                        ))
                    })?;
                    if allow_compose_rebind {
                        let mut generation = component
                            .generation
                            .filter(|value| *value > 0)
                            .or(current_generation)
                            .ok_or_else(|| {
                                DatabaseError::Domain(blocked(
                                    "Compose generation identity is missing",
                                ))
                            })?;
                        let native_root = info
                            .pointer("/Config/Labels/com.docker.compose.project.working_dir")
                            .and_then(serde_json::Value::as_str)
                            .map(Path::new);
                        if let Some(recorded) = info
                            .pointer("/Config/Labels/devcoordinator2.generation")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|value| value.parse::<u32>().ok())
                            .filter(|number| {
                                generations.iter().any(|(candidate, path)| {
                                    candidate == number && Some(path.as_path()) == native_root
                                })
                            })
                        {
                            generation = recorded;
                        }
                        let root = generations
                            .iter()
                            .find(|(_, path)| Some(path.as_path()) == native_root)
                            .or_else(|| {
                                generations.iter().find(|(number, _)| *number == generation)
                            })
                            .map(|(_, path)| path)
                            .ok_or_else(|| {
                                DatabaseError::Domain(blocked(
                                    "Compose generation source is missing",
                                ))
                            })?;
                        super::super::compose_rebind::owned_compose(
                            &info,
                            identity.as_str(),
                            deployment,
                            repository,
                            worktree,
                            &component.name,
                            generation,
                            project,
                            root,
                            &spec.compose_files,
                        )
                        .map_err(DatabaseError::Domain)?;
                    } else {
                        verify_container_identity(
                            &info, &identity, deployment, repository, worktree, component,
                        )?;
                    }
                    if info
                        .pointer("/Config/Labels/com.docker.compose.project")
                        .and_then(serde_json::Value::as_str)
                        != Some(project)
                    {
                        return Err(blocked(
                            "deployment Compose container belongs to a different project",
                        )
                        .into());
                    }
                    if value_bound(&info, old) && !allow_compose_rebind {
                        return Err(blocked("deployment Compose container still binds the old source path; recreate its binding before relocation").into());
                    }
                    if value_bound(&info, old) {
                        super::super::compose_rebind::classify(&info, old, generations)
                            .map_err(DatabaseError::Domain)?;
                        component.compose_rebind_required = true;
                    }
                    let mut proof = info.clone();
                    if allow_compose_rebind {
                        // Docker constructs Mounts from an unordered native
                        // map. Preserve every mount field while hashing its
                        // set in a deterministic order; list iteration order
                        // is not part of a stopped container's identity.
                        if let Some(mounts) = proof
                            .get_mut("Mounts")
                            .and_then(serde_json::Value::as_array_mut)
                        {
                            mounts.sort_by_key(serde_json::Value::to_string);
                        }
                        if let Some(fields) = proof.as_object() {
                            for (key, value) in fields {
                                component
                                    .runtime_fields
                                    .insert(format!("{}/{key}", fingerprints.len()), digest(value));
                            }
                        }
                    }
                    fingerprints.push(digest(&proof));
                    component.container_ids.push(identity.to_string());
                }
                component.runtime_fingerprint = digest(&serde_json::json!(fingerprints));
            }
            _ => {
                return Err(blocked(
                    "deployment runtime binding is missing or unsupported for relocation",
                )
                .into());
            }
        }
    }
    Ok(())
}

fn verify_container_identity(
    info: &serde_json::Value,
    identity: &ExactContainerId,
    deployment: &str,
    repository: &str,
    worktree: &str,
    component: &RelocationComponent,
) -> Result<(), DatabaseError> {
    let generation = component
        .generation
        .map(|generation| generation.to_string());
    if info.get("Id").and_then(serde_json::Value::as_str) != Some(identity.as_str())
        || info
            .pointer("/Config/Labels/devcoordinator2.deployment")
            .and_then(serde_json::Value::as_str)
            != Some(deployment)
        || info
            .pointer("/Config/Labels/devcoordinator2.repository")
            .and_then(serde_json::Value::as_str)
            != Some(repository)
        || info
            .pointer("/Config/Labels/devcoordinator2.worktree")
            .and_then(serde_json::Value::as_str)
            != Some(worktree)
        || info
            .pointer("/Config/Labels/devcoordinator2.component")
            .and_then(serde_json::Value::as_str)
            != Some(component.name.as_str())
        || generation.is_none()
        || info
            .pointer("/Config/Labels/devcoordinator2.generation")
            .and_then(serde_json::Value::as_str)
            != generation.as_deref()
    {
        return Err(
            blocked("deployment container ownership differs from its recorded identity").into(),
        );
    }
    if info
        .pointer("/State/Running")
        .and_then(serde_json::Value::as_bool)
        != Some(false)
        || info
            .pointer("/State/Paused")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || info
            .pointer("/State/Restarting")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
    {
        return Err(blocked("deployment container is active despite its stopped record").into());
    }
    Ok(())
}
