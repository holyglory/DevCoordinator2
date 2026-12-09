//! Exact native comparison and private Compose recipe construction. No runtime
//! file contents or expanded environment values enter ordinary metadata.
use super::*;
use crate::docker::DockerInvocation;
use crate::repository::relocation::{
    consumers::RelocationComponent, preserved_payload_fingerprint, preserved_volume_fingerprint,
};

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, ProtocolError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| failed("native Compose identity field is missing"))
}
fn inspect(docker: &dyn DockerControl, args: Vec<String>) -> Result<Value, ProtocolError> {
    let output = docker
        .invoke(
            DockerInvocation::new(
                args.into_iter().map(OsString::from).collect(),
                Duration::from_secs(120),
            )
            .map_err(private_error)?,
        )
        .map_err(private_error)?;
    if !output.success() || output.stdout_truncated {
        return Err(failed("native Compose resource inspection is incomplete"));
    }
    let values: Value = serde_json::from_str(&output.stdout).map_err(private_error)?;
    values
        .as_array()
        .and_then(|values| values.first())
        .cloned()
        .ok_or_else(|| failed("native Compose resource identity is missing"))
}
fn stopped(info: &Value) -> Result<(), ProtocolError> {
    if ["Running", "Paused", "Restarting"].iter().any(|field| {
        info.get("State")
            .and_then(|state| state.get(field))
            .and_then(Value::as_bool)
            != Some(false)
    }) {
        return Err(failed(
            "Compose rebinding requires every exact owned container to be actually stopped",
        ));
    }
    Ok(())
}
fn owner(
    info: &Value,
    id: &str,
    consumer: &crate::repository::relocation::consumers::RelocationConsumer,
    component: &str,
    generation: u32,
    project: &str,
) -> Result<(), ProtocolError> {
    stopped(info)?;
    let labels = info
        .pointer("/Config/Labels")
        .ok_or_else(|| failed("native ownership labels are missing"))?;
    let generation = labels
        .get("devcoordinator2.generation")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|number| {
            consumer.generation_paths.iter().any(|(candidate, path)| {
                candidate == number
                    && path.to_str() == labels["com.docker.compose.project.working_dir"].as_str()
            })
        })
        .unwrap_or(generation);
    if info["Id"].as_str() != Some(id)
        || [
            (
                "devcoordinator2.deployment",
                consumer.deployment_id.as_str(),
            ),
            (
                "devcoordinator2.repository",
                consumer.repository_id.as_str(),
            ),
            ("devcoordinator2.worktree", consumer.worktree_id.as_str()),
            ("devcoordinator2.component", component),
            ("com.docker.compose.project", project),
        ]
        .iter()
        .any(|(key, value)| {
            labels
                .get(key)
                .is_some_and(|actual| actual.as_str() != Some(value))
        })
        || labels
            .get("devcoordinator2.generation")
            .is_some_and(|actual| actual.as_str() != Some(generation.to_string().as_str()))
    {
        return Err(failed(
            "native Compose container ownership differs from its exact saved deployment",
        ));
    }
    let root = consumer
        .generation_paths
        .iter()
        .find(|(_, path)| {
            path.to_str() == labels["com.docker.compose.project.working_dir"].as_str()
        })
        .or_else(|| {
            consumer
                .generation_paths
                .iter()
                .find(|(number, _)| *number == generation)
        })
        .map(|(_, root)| root)
        .ok_or_else(|| failed("saved Compose generation is absent"))?;
    let files = consumer.specification["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|spec| spec["name"].as_str() == Some(component))
        .and_then(|spec| spec["compose_files"].as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .ok_or_else(|| failed("saved Compose files are missing"))?;
    authority::owned_compose(
        info,
        id,
        &consumer.deployment_id,
        &consumer.repository_id,
        &consumer.worktree_id,
        component,
        generation,
        project,
        root,
        &files,
    )?;
    Ok(())
}
fn normalized(info: &Value, state: &authority::State) -> Value {
    let mut config = info["Config"].clone();
    config["Image"] = json!("immutable-preserved-image");
    if let Some(labels) = config.get_mut("Labels").and_then(Value::as_object_mut) {
        for key in [
            "com.docker.compose.project",
            "com.docker.compose.config-hash",
            "com.docker.compose.image",
            "com.docker.compose.project.working_dir",
            "com.docker.compose.project.config_files",
            "com.docker.compose.project.environment_file",
            "devcoordinator2.source-rebind",
            "devcoordinator2.source-rebind-container",
            "devcoordinator2.deployment",
            "devcoordinator2.repository",
            "devcoordinator2.worktree",
            "devcoordinator2.component",
            "devcoordinator2.generation",
        ] {
            labels.remove(key);
        }
    }
    let mut host = info["HostConfig"].clone();
    if let Some(values) = host.as_object_mut() {
        values.remove("Binds");
        values.remove("Mounts");
        // Docker reports its default OOM flag as null on an unstarted create
        // and false after a container has run. Both mean the default is active.
        if values.get("OomKillDisable").is_none_or(Value::is_null) {
            values.insert("OomKillDisable".into(), json!(false));
        }
        // Compose/Docker may spell an exact named network by its name or ID.
        // Resource verification separately binds both spellings to the same
        // inspected immutable ID before any replacement is accepted.
        if values
            .get("NetworkMode")
            .and_then(Value::as_str)
            .is_some_and(|mode| {
                !matches!(mode, "none" | "bridge" | "host") && !mode.starts_with("container:")
            })
        {
            let networks = info
                .pointer("/NetworkSettings/Networks")
                .and_then(Value::as_object)
                .map(|entries| entries.keys().cloned().collect::<BTreeSet<_>>())
                .unwrap_or_default();
            values.insert(
                "NetworkMode".into(),
                json!({"exact_named_networks":networks}),
            );
        }
    }
    let mut mounts=info["Mounts"].as_array().into_iter().flatten().map(|mount|{
        let mut source=mount["Source"].as_str().unwrap_or("").to_owned();
        for prefix in [&state.receipt.old_path,&state.receipt.new_path]{if let Ok(relative)=Path::new(&source).strip_prefix(prefix){source=format!("prepared-source/{}",relative.display());break;}}
        json!({"type":mount["Type"],"name":mount["Name"],"source":source,"target":mount["Destination"],"rw":mount["RW"],"propagation":mount["Propagation"]})
    }).collect::<Vec<_>>();
    mounts.sort_by_key(Value::to_string);
    let id = info["Id"].as_str().unwrap_or("");
    let networks = info
        .pointer("/NetworkSettings/Networks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, network)| {
            let mut aliases = network["Aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|alias| *alias != id && !id.starts_with(*alias))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            aliases.sort();
            aliases.dedup();
            (
                name.clone(),
                json!({"aliases":aliases,"ipam":network["IPAMConfig"],"links":network["Links"]}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    json!([config, host, mounts, networks])
}
fn image_layers(
    docker: &dyn DockerControl,
    image: &str,
    relocation: &str,
    container: &str,
) -> Result<String, ProtocolError> {
    let value = inspect(docker, vec!["image".into(), "inspect".into(), image.into()])?;
    if value["Id"].as_str() != Some(image)
        || value
            .pointer("/Config/Labels/devcoordinator2.source-rebind")
            .and_then(Value::as_str)
            != Some(relocation)
        || value
            .pointer("/Config/Labels/devcoordinator2.source-rebind-container")
            .and_then(Value::as_str)
            != Some(container)
        || !value.pointer("/RootFS/Layers").is_some_and(Value::is_array)
    {
        return Err(failed(
            "private immutable layer snapshot ownership cannot be proven",
        ));
    }
    Ok(value_sha(&value["RootFS"]))
}
fn resource_identity(value: &Value, network: bool) -> String {
    if network {
        value_sha(&json!([
            value["Id"],
            value["Name"],
            value["Driver"],
            value["Scope"],
            value["IPAM"],
            value["Options"],
            value["Labels"]
        ]))
    } else {
        value_sha(value)
    }
}
fn resource_consumers(
    docker: &dyn DockerControl,
    volume: &str,
    allowed: &BTreeSet<String>,
) -> Result<(), ProtocolError> {
    let output = docker
        .invoke(
            DockerInvocation::new(
                vec![
                    "ps".into(),
                    "--all".into(),
                    "--quiet".into(),
                    "--no-trunc".into(),
                    "--filter".into(),
                    format!("volume={volume}").into(),
                ],
                Duration::from_secs(30),
            )
            .map_err(private_error)?,
        )
        .map_err(private_error)?;
    if !output.success()
        || output.stdout_truncated
        || output
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .any(|id| !allowed.contains(id))
    {
        return Err(failed(
            "a named volume also belongs to an external or ambiguous container",
        ));
    }
    Ok(())
}
fn retained_bind(
    owner: &Deployments,
    consumer: &crate::repository::relocation::consumers::RelocationConsumer,
    source: &Path,
    old: &Path,
) -> Result<(), ProtocolError> {
    if source.starts_with(old) {
        return Ok(());
    }
    let (_, root) = consumer
        .generation_paths
        .iter()
        .find(|(_, root)| source.starts_with(root))
        .ok_or_else(|| failed("an external bind source cannot be rebound"))?;
    let gid = primary_gid(consumer.owner_uid).map_err(private_error)?;
    let info = crate::repository::resolve_worktree(root, Some((consumer.owner_uid, gid)))?;
    let expected = owner
        .database
        .read(|connection| {
            connection
                .query_row(
                    "SELECT root_path FROM repositories WHERE repository_id=$1",
                    [&consumer.repository_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(DatabaseError::from)
        })
        .map_err(database_error)?;
    if info.worktree_root != *root || info.repository_root != Path::new(&expected) {
        return Err(failed(
            "bind source does not belong to its verified retained Git generation",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn freeze(
    owner_service: &Deployments,
    reference: &api::Reference,
    state: &authority::State,
    consumer: &crate::repository::relocation::consumers::RelocationConsumer,
    saved: &RelocationComponent,
    context: &ComposeContext,
    mut base: Value,
    generation: u32,
) -> Result<Component, ProtocolError> {
    if base
        .get("configs")
        .and_then(Value::as_object)
        .is_some_and(|v| !v.is_empty())
        || base
            .get("secrets")
            .and_then(Value::as_object)
            .is_some_and(|v| !v.is_empty())
    {
        return Err(failed(
            "Compose configs/secrets require a separately verified rebind; ordinary bind mounts are supported",
        ));
    }
    let docker = owner_service.docker.as_ref();
    let all_bytes = serde_json::to_vec(&base).unwrap();
    let all_path = owner_service
        .files
        .source_rebind_file(
            &consumer.deployment_id,
            &reference.relocation_id,
            &format!("{}-resolved.json", saved.name),
            &all_bytes,
        )
        .map_err(private_error)?;
    let hash_context = ComposeContext {
        project: context.project.clone(),
        files: vec![all_path],
        cwd: context.cwd.clone(),
        env_files: Vec::new(),
    };
    let service_hashes = docker
        .compose_service_hashes(&hash_context)
        .map_err(private_error)?;
    let actual = docker
        .compose_container_ids(&context.project)
        .map_err(private_error)?
        .into_iter()
        .map(|id| id.to_string())
        .collect::<BTreeSet<_>>();
    let allowed = saved.container_ids.iter().cloned().collect::<BTreeSet<_>>();
    if actual != allowed || actual.is_empty() {
        return Err(failed(
            "stopped Compose container inventory changed before freezing",
        ));
    }
    let mut containers = Vec::new();
    let mut payloads = BTreeMap::new();
    let mut volumes = BTreeMap::<String, Value>::new();
    let mut networks = BTreeMap::<String, Value>::new();
    let mut services = BTreeSet::new();
    for id in &actual {
        state.checkpoint()?;
        let exact = ExactContainerId::parse(id.clone()).map_err(private_error)?;
        let info = docker.inspect(&exact).map_err(private_error)?;
        owner(
            &info,
            id,
            consumer,
            &saved.name,
            generation,
            &context.project,
        )?;
        let service = info
            .pointer("/Config/Labels/com.docker.compose.service")
            .and_then(Value::as_str)
            .ok_or_else(|| failed("Compose service identity is missing"))?
            .to_owned();
        if !services.insert(service.clone()) {
            return Err(failed(
                "scaled or mixed-generation Compose services need a separate rebind plan",
            ));
        }
        if service_hashes.get(&service).map(String::as_str)
            != info
                .pointer("/Config/Labels/com.docker.compose.config-hash")
                .and_then(Value::as_str)
        {
            return Err(failed(
                "resolved recorded Compose inputs differ from the native service configuration; reconcile and reapply before rebinding",
            ));
        }
        let declared = base
            .get("services")
            .and_then(|v| v.get(&service))
            .ok_or_else(|| {
                failed("native Compose service is absent from resolved recorded inputs")
            })?;
        if let Some(completion) = owner_service
            .store
            .compose_completions(&consumer.deployment_id, &saved.name, generation)?
            .get(&service)
            && (completion.container_id != *id
                || completion
                    .image_id
                    .as_deref()
                    .is_some_and(|image| Some(image) != info["Image"].as_str())
                || completion.exit_code != 0
                || info.pointer("/State/ExitCode").and_then(Value::as_i64) != Some(0)
                || info.pointer("/State/Status").and_then(Value::as_str) != Some("exited")
                || info
                    .pointer("/State/StartedAt")
                    .and_then(Value::as_str)
                    .is_none_or(|value| value.starts_with("0001-"))
                || completion.started_at.as_deref().is_some_and(|time| {
                    Some(time) != info.pointer("/State/StartedAt").and_then(Value::as_str)
                })
                || completion.finished_at.as_deref().is_some_and(|time| {
                    Some(time) != info.pointer("/State/FinishedAt").and_then(Value::as_str)
                }))
        {
            return Err(failed(
                "finite Compose completion no longer matches its retained native execution; do not substitute a new run",
            ));
        }
        if declared.get("volumes_from").is_some()
            || declared.get("devices").is_some()
            || declared
                .get("network_mode")
                .and_then(Value::as_str)
                .is_some_and(|value| !matches!(value, "none" | "bridge"))
        {
            return Err(failed(
                "Compose device, volumes-from or shared network namespaces require a separate exact rebind",
            ));
        }
        for mount in info["Mounts"]
            .as_array()
            .ok_or_else(|| failed("native mount inventory is incomplete"))?
        {
            if mount["Type"].as_str() == Some("bind")
                && mount
                    .get("Mode")
                    .and_then(Value::as_str)
                    .is_some_and(|mode| {
                        mode.split(',').any(|part| {
                            !matches!(
                                part,
                                "" | "ro"
                                    | "rw"
                                    | "rprivate"
                                    | "private"
                                    | "rslave"
                                    | "slave"
                                    | "rshared"
                                    | "shared"
                            )
                        })
                    })
            {
                return Err(failed(
                    "bind access options require a separately verified source rebind",
                ));
            }
            match text(mount, "Type")? {
                "bind" => {
                    let source = PathBuf::from(text(mount, "Source")?);
                    retained_bind(
                        owner_service,
                        consumer,
                        &source,
                        Path::new(&state.receipt.old_path),
                    )?;
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        payloads.entry((source.clone(), false))
                    {
                        entry.insert(preserved_payload_fingerprint(&source)?);
                    }
                }
                "volume" => {
                    let name = text(mount, "Name")?;
                    let value =
                        inspect(docker, vec!["volume".into(), "inspect".into(), name.into()])?;
                    let labelled = value
                        .pointer("/Labels/com.docker.compose.project")
                        .and_then(Value::as_str)
                        == Some(context.project.as_str());
                    let target = text(mount, "Destination")?;
                    let implicit = name.len() == 64
                        && name.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && value
                            .pointer("/Labels/com.docker.compose.project")
                            .is_none()
                        && !declared
                            .get("volumes")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .any(|entry| entry["target"].as_str() == Some(target))
                        && inspect(
                            docker,
                            vec![
                                "image".into(),
                                "inspect".into(),
                                text(&info, "Image")?.into(),
                            ],
                        )?
                        .pointer("/Config/Volumes")
                        .and_then(Value::as_object)
                        .is_some_and(|entries| entries.contains_key(target));
                    if (!labelled && !implicit)
                        || value["Driver"].as_str() != Some("local")
                        || value
                            .get("Options")
                            .and_then(Value::as_object)
                            .is_some_and(|options| !options.is_empty())
                    {
                        return Err(failed(
                            "external or mixed-owner named volumes cannot be rebound automatically",
                        ));
                    }
                    resource_consumers(docker, name, &allowed)?;
                    let logical = value
                        .pointer("/Labels/com.docker.compose.volume")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let source = PathBuf::from(text(&value, "Mountpoint")?);
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        payloads.entry((source.clone(), true))
                    {
                        entry.insert(preserved_volume_fingerprint(&source)?);
                    }
                    volumes.insert(name.into(),json!({"key":logical,"name":name,"identity":resource_identity(&value,false),"implicit":implicit,"service":service,"target":target}));
                }
                _ => {
                    return Err(failed(
                        "a non-bind/non-volume Compose mount requires a separate preservation proof",
                    ));
                }
            }
        }
        for (name, network) in info
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if network
                .get("IPAMConfig")
                .and_then(Value::as_object)
                .is_some_and(|config| !config.is_empty())
            {
                return Err(failed(
                    "static endpoint addresses require a separately verified network handoff; original stopped endpoints are preserved",
                ));
            }
            let value = inspect(
                docker,
                vec!["network".into(), "inspect".into(), name.clone()],
            )?;
            let builtin = matches!(
                (name.as_str(), value["Driver"].as_str()),
                ("none", Some("null")) | ("bridge", Some("bridge"))
            ) && info
                .pointer("/HostConfig/NetworkMode")
                .and_then(Value::as_str)
                == Some(name.as_str());
            if (network["NetworkID"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
                && value["Id"] != network["NetworkID"])
                || (!builtin
                    && value
                        .pointer("/Labels/com.docker.compose.project")
                        .and_then(Value::as_str)
                        != Some(context.project.as_str()))
            {
                return Err(failed(
                    "external or ambiguous Compose network ownership cannot be rebound",
                ));
            }
            let logical = value
                .pointer("/Labels/com.docker.compose.network")
                .and_then(Value::as_str);
            if !builtin && logical.is_none() {
                return Err(failed("Compose network key is missing"));
            }
            networks.insert(name.clone(),json!({"key":logical,"name":name,"id":value["Id"],"builtin":builtin,"identity":resource_identity(&value,true)}));
        }
        let tag = format!(
            "dc2-rebind-{}-{}:frozen",
            reference.relocation_id,
            &sha(id)[..12]
        );
        let snapshot = docker
            .snapshot_stopped_container(&exact, &tag, &reference.relocation_id)
            .map_err(private_error)?;
        let layers = image_layers(docker, &snapshot, &reference.relocation_id, id)?;
        let name = text(&info, "Name")?.trim_start_matches('/').to_owned();
        let normalized = normalized(&info, state);
        let proof_bytes = serde_json::to_vec(&normalized).unwrap();
        let proof = owner_service
            .files
            .source_rebind_file(
                &consumer.deployment_id,
                &reference.relocation_id,
                &format!("{}-{}-native.json", saved.name, &sha(id)[..12]),
                &proof_bytes,
            )
            .map_err(private_error)?;
        containers.push(Container {
            id: id.clone(),
            service,
            name: name.clone(),
            recovery_name: format!("{name}-recovery-{}", reference.relocation_id),
            image: text(&info, "Image")?.into(),
            snapshot,
            layers,
            runtime: value_sha(&normalized),
            native_recipe: proof,
            native_sha: sha(&proof_bytes),
            mounts: info["Mounts"].clone(),
            hostname: info
                .pointer("/Config/Hostname")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
        });
    }
    let absent = absent::preserve_services(
        owner_service,
        consumer,
        saved,
        context,
        &base,
        &services,
        &allowed,
        &mut volumes,
        &networks,
        &mut payloads,
    )?;
    let service_values = base["services"]
        .as_object_mut()
        .ok_or_else(|| failed("resolved Compose services are missing"))?;
    service_values.retain(|name, _| services.contains(name));
    for service in service_values.values() {
        if service
            .get("depends_on")
            .and_then(Value::as_object)
            .is_some_and(|values| {
                values
                    .keys()
                    .any(|name| !services.contains(name) && !absent.contains_key(name))
            })
        {
            return Err(failed(
                "a Compose dependency outside the exact stopped inventory cannot be recreated",
            ));
        }
    }
    let project = format!(
        "{}-{}",
        crate::docker::compose_project(&consumer.deployment_id, &saved.name),
        reference.relocation_id
    );
    let base_bytes = serde_json::to_vec(&base).unwrap();
    let base_path = owner_service
        .files
        .source_rebind_file(
            &consumer.deployment_id,
            &reference.relocation_id,
            &format!("{}-original.json", saved.name),
            &base_bytes,
        )
        .map_err(private_error)?;
    let resources = json!({"original_project":context.project,"absent_services":absent,"volumes":volumes.values().collect::<Vec<_>>(),"networks":networks.values().collect::<Vec<_>>()});
    let mut component = Component {
        deployment_id: consumer.deployment_id.clone(),
        binding: Binding {
            component: saved.name.clone(),
            project,
            override_path: PathBuf::new(),
            override_sha: String::new(),
        },
        original_project: context.project.clone(),
        generation,
        source: context.cwd.clone(),
        base_recipe: base_path,
        base_sha: sha(&base_bytes),
        recipe: None,
        recipe_sha: None,
        native_log: None,
        containers,
        payloads: payloads
            .into_iter()
            .map(|((path, named_volume), fingerprint)| Payload {
                path,
                fingerprint,
                named_volume,
            })
            .collect(),
        resources,
    };
    let override_value = resource_override(&base, &component)?;
    let bytes = serde_json::to_vec(&override_value).unwrap();
    component.binding.override_path = owner_service
        .files
        .source_rebind_file(
            &consumer.deployment_id,
            &reference.relocation_id,
            &format!("{}-resources.json", saved.name),
            &bytes,
        )
        .map_err(private_error)?;
    component.binding.override_sha = sha(&bytes);
    verify_originals(owner_service, reference, state, &component, false)?;
    verify_payloads(&component, state, false)?;
    Ok(component)
}

fn preserved_key(name: &str) -> String {
    format!("preserved-{}", &sha(name)[..16])
}

fn resource_override(base: &Value, component: &Component) -> Result<Value, ProtocolError> {
    let mut result = json!({"services":{},"volumes":{},"networks":{},"x-devcoordinator-rebind":component.resources});
    for resource in component.resources["networks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(key) = resource["key"].as_str() {
            result["networks"][key] = json!({"external":true,"name":resource["name"]});
        }
    }
    for volume in component.resources["volumes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = text(volume, "name")?;
        result["volumes"][preserved_key(name)] = json!({"external":true,"name":name});
    }
    if let Some(absent) = component.resources["absent_services"].as_object() {
        for (name, value) in absent {
            result["services"][name] = value.clone();
        }
    }
    for container in &component.containers {
        let mut volumes = Vec::new();
        for mount in container.mounts.as_array().unwrap() {
            if mount["Type"].as_str() != Some("volume") {
                continue;
            }
            let name = text(mount, "Name")?;
            let key = preserved_key(name);
            volumes.push(json!({"type":"volume","source":key,"target":mount["Destination"],"read_only":!mount["RW"].as_bool().ok_or_else(||failed("native mount access mode is missing"))?,"volume":{"nocopy":true}}));
        }
        let mut service = json!({"container_name":container.name});
        if !volumes.is_empty() {
            service["volumes"] = json!(volumes);
        }
        if let Some(networks) = base["services"][&container.service].get("networks") {
            service["networks"] = networks.clone();
        }
        result["services"][&container.service] = service;
    }
    Ok(result)
}

pub(super) fn resource_compatible(
    desired: &Value,
    resources: &Value,
    selected: &[String],
) -> Result<(), ProtocolError> {
    let preserved = &resources["x-devcoordinator-rebind"];
    let services = if selected.is_empty() {
        desired["services"]
            .as_object()
            .into_iter()
            .flat_map(|values| values.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
    } else {
        selected.iter().cloned().collect()
    };
    let expected = resources["services"]
        .as_object()
        .into_iter()
        .flat_map(|values| values.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    if services != expected {
        return Err(failed(
            "the owned Compose service inventory changed; reconcile its preserved resource bindings explicitly",
        ));
    }
    for service in services {
        let prior = &resources["services"][&service];
        let current = &desired["services"][&service];
        if current
            .get("container_name")
            .is_some_and(|name| name != &prior["container_name"])
            || current.get("networks") != prior.get("networks")
        {
            return Err(failed(
                "the declared container name or service network settings changed; reconcile its preserved bindings explicitly",
            ));
        }
        let explicit = prior["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|mount| {
                let name = mount["source"]
                    .as_str()
                    .map(|key| &resources["volumes"][key]["name"]);
                !preserved["volumes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|resource| {
                        Some(&resource["name"]) == name
                            && resource["implicit"].as_bool() == Some(true)
                    })
            })
            .map(|mount| {
                (
                    mount["target"].as_str().unwrap_or(""),
                    mount["read_only"].as_bool().unwrap_or(false),
                )
            })
            .collect::<BTreeSet<_>>();
        let declared = current["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|mount| mount["type"].as_str() == Some("volume"))
            .map(|mount| {
                (
                    mount["target"].as_str().unwrap_or(""),
                    mount["read_only"].as_bool().unwrap_or(false),
                )
            })
            .collect::<BTreeSet<_>>();
        if explicit != declared {
            return Err(failed(
                "the named-volume mount targets or access modes changed; reconcile persistent data explicitly",
            ));
        }
    }
    for resource in preserved["volumes"].as_array().into_iter().flatten() {
        if let Some(key) = resource["key"].as_str()
            && desired["volumes"][key]["name"] != resource["name"]
        {
            return Err(failed(
                "declared named-volume ownership changed; reconcile it explicitly instead of substituting persistent data",
            ));
        }
        if resource["implicit"].as_bool() == Some(true) {
            let service = text(resource, "service")?;
            let target = text(resource, "target")?;
            if desired["services"][service]
                .get("volumes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|entry| entry["target"].as_str() == Some(target))
            {
                return Err(failed(
                    "an implicit preserved image volume now has a different explicit declaration; reconcile its data first",
                ));
            }
        }
    }
    for resource in preserved["networks"].as_array().into_iter().flatten() {
        if let Some(key) = resource["key"].as_str()
            && desired["networks"][key]["name"] != resource["name"]
        {
            return Err(failed(
                "declared network ownership changed; reconcile it explicitly before applying",
            ));
        }
    }
    Ok(())
}

pub(super) fn replacement_recipe(
    base: &Value,
    component: &Component,
    state: &authority::State,
) -> Result<Value, ProtocolError> {
    let owner = state
        .consumers
        .iter()
        .find(|consumer| consumer.deployment_id == component.deployment_id)
        .ok_or_else(|| failed("saved deployment identity is absent"))?;
    let mut recipe = base.clone();
    recipe["name"] = json!(component.binding.project);
    let resources = resource_override(base, component)?;
    recipe["volumes"] = resources["volumes"].clone();
    recipe["networks"] = resources["networks"].clone();
    if let Some(absent) = component.resources["absent_services"].as_object() {
        // Compose emits the original dependency labels only when the missing
        // service is selected. Zero replicas keeps it absent. This private
        // no-start recipe uses an existing frozen image and no host resources.
        let frozen = &component
            .containers
            .first()
            .ok_or_else(|| failed("no stopped service to preserve"))?
            .snapshot;
        for name in absent.keys() {
            recipe["services"][name] = json!({"image":frozen,"scale":0,"network_mode":"none"});
        }
    }
    for container in &component.containers {
        let service = &mut recipe["services"][&container.service];
        service
            .as_object_mut()
            .ok_or_else(|| failed("prepared service configuration is invalid"))?
            .remove("build");
        service["image"] = json!(container.snapshot);
        service["container_name"] = json!(container.name);
        service["hostname"] = json!(container.hostname);
        service["labels"]["devcoordinator2.source-rebind"] = json!(state.receipt.relocation_id);
        service["labels"]["devcoordinator2.source-rebind-container"] = json!(container.id);
        for (key, value) in [
            ("devcoordinator2.deployment", owner.deployment_id.clone()),
            ("devcoordinator2.repository", owner.repository_id.clone()),
            ("devcoordinator2.worktree", owner.worktree_id.clone()),
            (
                "devcoordinator2.component",
                component.binding.component.clone(),
            ),
            (
                "devcoordinator2.generation",
                component.generation.to_string(),
            ),
        ] {
            service["labels"][key] = json!(value);
        }
        let mut volumes = Vec::new();
        for mount in container.mounts.as_array().unwrap() {
            let target = text(mount, "Destination")?;
            let rw = mount["RW"]
                .as_bool()
                .ok_or_else(|| failed("native mount mode is absent"))?;
            if mount["Type"].as_str() == Some("bind") {
                let source = crate::repository::relocation::consumers::relocated_path(
                    Path::new(text(mount, "Source")?),
                    Path::new(&state.receipt.old_path),
                    Some(Path::new(&state.receipt.new_path)),
                );
                volumes.push(json!({"type":"bind","source":source,"target":target,"read_only":!rw,"bind":{"create_host_path":false,"propagation":mount["Propagation"]}}));
            } else {
                let key = format!("preserved-{}", &sha(text(mount, "Name")?)[..16]);
                volumes.push(json!({"type":"volume","source":key,"target":target,"read_only":!rw,"volume":{"nocopy":true}}));
            }
        }
        service["volumes"] = json!(volumes);
    }
    Ok(recipe)
}

pub(super) fn verify_payloads(
    component: &Component,
    state: &authority::State,
    moved: bool,
) -> Result<(), ProtocolError> {
    for payload in &component.payloads {
        state.checkpoint()?;
        let path = crate::repository::relocation::consumers::relocated_path(
            &payload.path,
            Path::new(&state.receipt.old_path),
            moved.then_some(Path::new(&state.receipt.new_path)),
        );
        let current = if payload.named_volume {
            preserved_volume_fingerprint(&path)?
        } else {
            preserved_payload_fingerprint(&path)?
        };
        if current != payload.fingerprint {
            return Err(failed(
                "a bind or named-volume payload changed; preserve the data and prepare a fresh exact recovery plan",
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_original(
    info: &Value,
    container: &Container,
    component: &Component,
    _moved: bool,
    state: &authority::State,
) -> Result<(), ProtocolError> {
    let consumer = state
        .consumers
        .iter()
        .find(|consumer| consumer.deployment_id == component.deployment_id)
        .ok_or_else(|| failed("original Compose deployment identity is absent"))?;
    owner(
        info,
        &container.id,
        consumer,
        &component.binding.component,
        component.generation,
        &component.original_project,
    )?;
    if info["Image"].as_str() != Some(container.image.as_str())
        || value_sha(&normalized(info, state)) != container.runtime
    {
        return Err(failed(
            "original stopped container configuration changed since freeze",
        ));
    }
    if ![
        format!("/{}", container.name),
        format!("/{}", container.recovery_name),
    ]
    .iter()
    .any(|name| info["Name"].as_str() == Some(name.as_str()))
    {
        return Err(failed(
            "original stopped container name changed outside the saved recovery plan",
        ));
    }
    Ok(())
}

pub(super) fn verify_originals(
    owner_service: &Deployments,
    reference: &api::Reference,
    state: &authority::State,
    component: &Component,
    fresh_layer: bool,
) -> Result<(), ProtocolError> {
    let allowed = component
        .containers
        .iter()
        .map(|container| container.id.clone())
        .collect::<BTreeSet<_>>();
    let observed = owner_service
        .docker
        .compose_container_ids(&component.original_project)
        .map_err(private_error)?
        .into_iter()
        .map(|id| id.to_string())
        .collect::<BTreeSet<_>>();
    if allowed != observed {
        return Err(failed(
            "original Compose project gained or lost a container after freeze",
        ));
    }
    for container in &component.containers {
        state.checkpoint()?;
        let id = ExactContainerId::parse(container.id.clone()).map_err(private_error)?;
        let info = owner_service.docker.inspect(&id).map_err(private_error)?;
        verify_original(&info, container, component, fresh_layer, state)?;
        if fresh_layer {
            let tag = format!(
                "dc2-rebind-{}-{}:checked",
                reference.relocation_id,
                &sha(&container.id)[..12]
            );
            let image = owner_service
                .docker
                .snapshot_stopped_container(&id, &tag, &reference.relocation_id)
                .map_err(private_error)?;
            if image_layers(
                owner_service.docker.as_ref(),
                &image,
                &reference.relocation_id,
                &container.id,
            )? != container.layers
            {
                return Err(failed(
                    "original container writable-layer data changed after freeze; its new layer and original recovery container were retained",
                ));
            }
        }
    }
    Ok(())
}

fn same_replacement_configuration(
    info: &Value,
    state: &authority::State,
    container: &Container,
) -> Result<bool, ProtocolError> {
    let mut actual = normalized(info, state);
    if value_sha(&actual) == container.runtime {
        return Ok(true);
    }
    let mut expected = private_json(&container.native_recipe, &container.native_sha)?;
    if value_sha(&expected) != container.runtime {
        return Err(failed("original private container identity changed"));
    }
    // Compose serializes its dependency map into a comma-separated label.
    // Different map iteration order changes no dependency or condition.
    for value in [&mut expected, &mut actual] {
        if let Some(label) = value[0]["Labels"].get_mut("com.docker.compose.depends_on")
            && let Some(raw) = label.as_str()
        {
            let mut dependencies = raw.split(',').collect::<Vec<_>>();
            dependencies.sort_unstable();
            *label = json!(dependencies.join(","));
        }
    }
    Ok(expected == actual)
}

pub(super) fn verify_new_container(
    info: &Value,
    component: &Component,
    state: &authority::State,
    _partial: bool,
) -> Result<(), ProtocolError> {
    let mode = info
        .pointer("/HostConfig/NetworkMode")
        .and_then(Value::as_str)
        .ok_or_else(|| failed("replacement network mode is missing"))?;
    if !matches!(mode, "none" | "bridge")
        && !component.resources["networks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|network| {
                network["builtin"].as_bool() != Some(true)
                    && (network["name"].as_str() == Some(mode)
                        || network["id"].as_str() == Some(mode))
            })
    {
        return Err(failed(
            "replacement network mode does not identify its exact preserved native network",
        ));
    }
    let service = info
        .pointer("/Config/Labels/com.docker.compose.service")
        .and_then(Value::as_str)
        .ok_or_else(|| failed("replacement service identity is missing"))?;
    let container = component
        .containers
        .iter()
        .find(|container| container.service == service)
        .ok_or_else(|| failed("replacement project contains an unplanned service"))?;
    let consumer = state
        .consumers
        .iter()
        .find(|consumer| consumer.deployment_id == component.deployment_id)
        .ok_or_else(|| failed("replacement deployment receipt is missing"))?;
    let id = text(info, "Id")?;
    owner(
        info,
        id,
        consumer,
        &component.binding.component,
        component.generation,
        &component.binding.project,
    )?;
    if info["Image"].as_str() != Some(container.snapshot.as_str())
        || info
            .pointer("/Config/Labels/devcoordinator2.source-rebind")
            .and_then(Value::as_str)
            != Some(state.receipt.relocation_id.as_str())
        || info
            .pointer("/Config/Labels/devcoordinator2.source-rebind-container")
            .and_then(Value::as_str)
            != Some(container.id.as_str())
        || !same_replacement_configuration(info, state, container)?
    {
        let expected = private_json(&container.native_recipe, &container.native_sha)?;
        let actual = normalized(info, state);
        let fields = |index: usize| {
            expected[index]
                .as_object()
                .into_iter()
                .flat_map(|values| values.keys())
                .chain(
                    actual[index]
                        .as_object()
                        .into_iter()
                        .flat_map(|values| values.keys()),
                )
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|name| expected[index][*name] != actual[index][*name])
                .cloned()
                .collect::<Vec<_>>()
        };
        return Err(failed(
            "replacement image, configuration, ports, networks or mount identities differ from the exact frozen component",
        ).with_detail(format!("config_fields={:?}; host_fields={:?}; mounts_differ={}; networks_differ={}",fields(0),fields(1),expected[2]!=actual[2],expected[3]!=actual[3])));
    }
    Ok(())
}

pub(super) fn validate_candidate_project(
    docker: &dyn DockerControl,
    component: &Component,
    state: &authority::State,
    partial: bool,
) -> Result<(), ProtocolError> {
    let ids = docker
        .compose_container_ids(&component.binding.project)
        .map_err(private_error)?;
    let mut services = BTreeSet::new();
    for id in &ids {
        let info = docker.inspect(id).map_err(private_error)?;
        verify_new_container(&info, component, state, partial)?;
        let service = info
            .pointer("/Config/Labels/com.docker.compose.service")
            .and_then(Value::as_str)
            .unwrap();
        if !services.insert(service.to_owned()) {
            return Err(failed("replacement project contains ambiguous replicas"));
        }
    }
    if !partial
        && services
            != component
                .containers
                .iter()
                .map(|container| container.service.clone())
                .collect()
    {
        return Err(failed(
            "replacement Compose service inventory is incomplete; originals remain preserved",
        ));
    }
    let mut allowed = component
        .containers
        .iter()
        .map(|container| container.id.clone())
        .collect::<BTreeSet<_>>();
    allowed.extend(ids.into_iter().map(|id| id.to_string()));
    for resource in component.resources["volumes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = text(resource, "name")?;
        let value = inspect(docker, vec!["volume".into(), "inspect".into(), name.into()])?;
        if resource_identity(&value, false) != text(resource, "identity")? {
            return Err(failed(
                "preserved named-volume identity or ownership changed",
            ));
        }
        resource_consumers(docker, name, &allowed)?;
    }
    for resource in component.resources["networks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let value = inspect(
            docker,
            vec![
                "network".into(),
                "inspect".into(),
                text(resource, "name")?.into(),
            ],
        )?;
        if resource_identity(&value, true) != text(resource, "identity")? {
            return Err(failed(
                "preserved Compose network identity or configuration changed",
            ));
        }
    }
    Ok(())
}

mod absent;
