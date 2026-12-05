//! Move the source of a never-applied finite Compose study while retaining every
//! saved input and any existing exited container. This observation confers no
//! control or cleanup authority over a container lacking Coordinator labels.
use super::*;
use crate::docker::{DockerCli, DockerControl};
use std::os::unix::fs::MetadataExt;

fn invalid() -> DatabaseError {
    blocked("the saved finite Compose deployment cannot preserve its existing native identity through the original source locator").into()
}

pub(super) fn observe(
    connection: &Connection,
    deployment: (&str, &str),
    state: &str,
    old: &Path,
    moved: Option<&Path>,
    specification: &serde_json::Value,
    component: &mut RelocationComponent,
) -> Result<String, DatabaseError> {
    let (id, name) = deployment;
    let physical = moved.unwrap_or(old);
    if specification["name"].as_str() != Some(name)
        || specification["source"] != "worktree"
        || !crate::repository_config::list_deployment_names(physical)
            .is_ok_and(|names| !names.iter().any(|n| n == name))
    {
        return Err(invalid());
    }
    let specs = crate::repository_config::decode_saved_components(&specification["components"])
        .map_err(|_| invalid())?;
    let [spec] = specs.as_slice() else {
        return Err(invalid());
    };
    let [service] = spec.services.as_slice() else {
        return Err(invalid());
    };
    if spec.kind.as_str() != "compose"
        || spec.name != component.name
        || spec.services != spec.finite_services
        || !spec.independent_services.is_empty()
        || spec.compose_files.is_empty()
        || component.kind != "compose"
        || component.spec_fingerprint
            != crate::deployment_state::DeploymentStore::component_fingerprint(spec)
        || component.binding_kind.as_deref() != Some("compose")
        || component.generation.is_none()
        || !matches!(
            (
                state,
                component.state.as_str(),
                component.desired_state.as_str()
            ),
            ("failed", "failed", "running") | ("stopped", "stopped", "stopped")
        )
    {
        return Err(invalid());
    }
    let project = crate::docker::compose_project(id, &component.name);
    if component.binding_identity.as_deref() != Some(&project)
        || super::super::compose_rebind::binding(connection, id, &component.name)?.is_some()
    {
        return Err(invalid());
    }
    let routes = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1)",
        [id],
        |r| r.get::<_, bool>(0),
    )?;
    if routes {
        return Err(invalid());
    }
    let mut inputs = Vec::new();
    for relative in inputs::files(specification)? {
        let value = inputs::read_evidence(&physical.join(&relative))?
            .map(|data| (data.identity, digest(&serde_json::json!(data.bytes))));
        if relative == Path::new(".devcoordinator.toml") && value.is_none() {
            return Err(invalid());
        }
        inputs.push((relative, value));
    }
    let docker = DockerCli::system();
    let ids = docker
        .compose_container_ids(&project)
        .map_err(|_| invalid())?;
    if ids.len() > 1
        || !crate::docker::compose_absence::except_observed(
            &docker,
            id,
            &component.name,
            &project,
            ids.first(),
        )
        .map_err(|_| invalid())?
    {
        return Err(invalid());
    }
    let mut inventory = Vec::new();
    for ident in ids {
        let original = docker.inspect(&ident).map_err(|_| invalid())?;
        let mut info = original.clone();
        let pointer = |key: &str| original.pointer(key);
        if original["Id"] != ident.as_str()
            || !matches!(
                original["State"]["Status"].as_str(),
                Some("exited" | "created")
            )
            || original["State"]["Pid"] != 0
            || ["Running", "Paused", "Restarting", "Dead"]
                .iter()
                .any(|k| original["State"][k] != false)
            || pointer("/HostConfig/RestartPolicy/Name").and_then(|v| v.as_str()) != Some("no")
            || pointer("/HostConfig/AutoRemove").and_then(|v| v.as_bool()) != Some(false)
            || pointer("/HostConfig/NetworkMode").and_then(|v| v.as_str()) != Some("none")
            || pointer("/HostConfig/Privileged").and_then(|v| v.as_bool()) != Some(false)
            || pointer("/HostConfig/PortBindings")
                .is_none_or(|v| !v.is_null() && !v.as_object().is_some_and(|o| o.is_empty()))
        {
            return Err(invalid());
        }
        let labels = info
            .pointer_mut("/Config/Labels")
            .and_then(|v| v.as_object_mut())
            .ok_or_else(invalid)?;
        if labels.keys().any(|key| key.starts_with("devcoordinator2."))
            || labels
                .get("com.docker.compose.project")
                .and_then(|v| v.as_str())
                != Some(&project)
            || labels
                .get("com.docker.compose.service")
                .and_then(|v| v.as_str())
                != Some(service)
        {
            return Err(invalid());
        }
        let working = labels
            .remove("com.docker.compose.project.working_dir")
            .and_then(|v| v.as_str().map(PathBuf::from))
            .ok_or_else(invalid)?;
        let file = labels
            .remove("com.docker.compose.project.config_files")
            .and_then(|v| v.as_str().map(PathBuf::from))
            .ok_or_else(invalid)?;
        let relative = working.strip_prefix(old).map_err(|_| invalid())?;
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            || old.join(relative) != working
            || file.parent() != Some(&working)
            || !spec.compose_files.iter().any(|f| old.join(f) == file)
        {
            return Err(invalid());
        }
        let bound = physical.join(relative);
        if bound.canonicalize().ok().as_deref() != Some(&bound) {
            return Err(invalid());
        }
        let metadata = bound.symlink_metadata().map_err(|_| invalid())?;
        if !metadata.is_dir() {
            return Err(invalid());
        }
        let mounts = info["Mounts"].as_array_mut().ok_or_else(invalid)?;
        let [mount] = mounts.as_mut_slice() else {
            return Err(invalid());
        };
        if mount["Type"] != "bind"
            || mount["Source"].as_str().map(Path::new) != Some(&working)
            || mount["Propagation"] != "rprivate"
        {
            return Err(invalid());
        }
        let destination = mount["Destination"].as_str().ok_or_else(invalid)?;
        let mode = mount["Mode"].as_str().ok_or_else(invalid)?;
        if !Path::new(destination).is_absolute() || !matches!(mode, "ro" | "rw") {
            return Err(invalid());
        }
        let bind = format!("{}:{destination}:{mode}", working.display());
        mount.as_object_mut().ok_or_else(invalid)?.remove("Source");
        if info["HostConfig"]["Binds"] != serde_json::json!([bind]) {
            return Err(invalid());
        }
        info["HostConfig"]
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove("Binds");
        if value_bound(&info, old) {
            return Err(invalid());
        }
        component.container_ids.push(ident.as_str().to_owned());
        inventory.push((
            ident.as_str().to_owned(),
            digest(&original),
            (
                metadata.dev(),
                metadata.ino(),
                metadata.mode(),
                metadata.uid(),
                metadata.gid(),
            ),
        ));
    }
    component.runtime_fingerprint = digest(&serde_json::json!([project, inventory]));
    Ok(digest(&serde_json::json!(inputs)))
}
