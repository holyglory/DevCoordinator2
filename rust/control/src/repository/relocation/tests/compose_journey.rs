//! Real stopped Compose source binding, writable-layer and interruption coverage.
//! Every container, layer, network and volume belongs to this disposable world.
use super::*;
use crate::docker::{
    DockerCli, DockerControl, DockerError, DockerInvocation, DockerOutput, ExactContainerId,
    LogFollower,
};
use devcoordinator2_api::project::relocation::{Rebind, RebindAction};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

struct InterruptedDocker {
    real: DockerCli,
    replacement: OnceLock<String>,
    reply_lost: AtomicBool,
}
impl DockerControl for InterruptedDocker {
    fn default_bridge_preflight(&self) -> Result<(), DockerError> {
        self.real.default_bridge_preflight()
    }
    fn invoke(&self, request: DockerInvocation) -> Result<DockerOutput, DockerError> {
        let interrupt = self.replacement.get().is_some_and(|expected| {
            matches!(request.args(), [command, flag, project, ..]
                if command == "compose" && flag == "--project-name"
                    && project == expected.as_str())
                && request.args().iter().any(|arg| arg == "--no-start")
        });
        let result = self.real.invoke(request)?;
        if interrupt && result.success() && !self.reply_lost.swap(true, Ordering::AcqRel) {
            return Err(DockerError::InvalidOutput(
                "fixture lost its reply after successful stopped-container creation".into(),
            ));
        }
        Ok(result)
    }
    fn spawn_follow_logs(&self, id: &ExactContainerId) -> Result<LogFollower, DockerError> {
        self.real.spawn_follow_logs(id)
    }
}

struct Cleanup {
    projects: Vec<String>,
    relocation: Option<String>,
    images: Vec<String>,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        let docker = DockerCli::system();
        let mut native_volumes = std::collections::BTreeSet::new();
        for project in &self.projects {
            if let Ok(ids) = docker.compose_container_ids(project) {
                for id in ids {
                    if let Ok(info) = docker.inspect(&id) {
                        for mount in info["Mounts"].as_array().into_iter().flatten() {
                            if mount["Type"].as_str() == Some("volume")
                                && let Some(name) = mount["Name"].as_str()
                            {
                                native_volumes.insert(name.to_owned());
                            }
                        }
                    }
                    let _ = docker.remove_container_verified(&id, true);
                }
            }
        }
        for name in native_volumes {
            let _ = docker.invoke(
                DockerInvocation::new(
                    vec!["volume".into(), "rm".into(), name.into()],
                    Duration::from_secs(30),
                )
                .unwrap(),
            );
        }
        for project in &self.projects {
            for (resource, label) in [
                ("network", "com.docker.compose.project"),
                ("volume", "com.docker.compose.project"),
            ] {
                let args = vec![
                    resource.into(),
                    "ls".into(),
                    "--quiet".into(),
                    "--filter".into(),
                    format!("label={label}={project}").into(),
                ];
                if let Ok(request) = DockerInvocation::new(args, Duration::from_secs(30))
                    && let Ok(output) = docker.invoke(request)
                {
                    for id in output.stdout.lines().filter(|line| !line.is_empty()) {
                        let _ = docker.invoke(
                            DockerInvocation::new(
                                vec![resource.into(), "rm".into(), id.into()],
                                Duration::from_secs(30),
                            )
                            .unwrap(),
                        );
                    }
                }
            }
        }
        if let Some(relocation) = &self.relocation {
            let output = docker.invoke(
                DockerInvocation::new(
                    vec![
                        "image".into(),
                        "ls".into(),
                        "--all".into(),
                        "--quiet".into(),
                        "--no-trunc".into(),
                        "--filter".into(),
                        format!("label=devcoordinator2.source-rebind={relocation}").into(),
                    ],
                    Duration::from_secs(30),
                )
                .unwrap(),
            );
            if let Ok(output) = output {
                let mut pending = output
                    .stdout
                    .lines()
                    .map(str::to_owned)
                    .collect::<std::collections::BTreeSet<_>>();
                // Restore snapshots descend from frozen images. Docker will
                // not remove a parent until its children are gone. Retry only
                // this exact owned set after retiring a leaf; never prune or
                // widen the native fixture's ownership filter.
                for _ in 0..pending.len() + 1 {
                    let before = pending.len();
                    pending.retain(|image| {
                        !docker
                            .invoke(
                                DockerInvocation::new(
                                    vec![
                                        "image".into(),
                                        "rm".into(),
                                        "--force".into(),
                                        image.into(),
                                    ],
                                    Duration::from_secs(30),
                                )
                                .unwrap(),
                            )
                            .is_ok_and(|output| output.success())
                    });
                    if pending.is_empty() || pending.len() == before {
                        break;
                    }
                }
                assert!(
                    pending.is_empty() || std::thread::panicking(),
                    "exact owned fixture snapshot cleanup is incomplete"
                );
            }
        }
        for image in &self.images {
            let _ = docker.invoke(
                DockerInvocation::new(
                    vec!["image".into(), "rm".into(), "--force".into(), image.into()],
                    Duration::from_secs(30),
                )
                .unwrap(),
            );
        }
    }
}

fn declaration() -> &'static str {
    "schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['stack']\n[deployment.service.component.stack]\ntype='compose'\nfile='compose.yaml'\nenv_file='private.env'\nservices=['bootstrap','worker','isolated','bridge_worker']\nfinite_services=['bootstrap']\nport=true\nroute=false\ntimeout_seconds=30\n"
}
fn compose(world: &World, labels: bool, external: Option<&Path>) -> String {
    let mut value = serde_json::json!({"services":{"worker":{"image":"postgres:16-alpine","entrypoint":["/bin/sh","-c"],"command":["test -e /layer-preserved || printf initial-layer > /layer-preserved; test -e /data/valuable || printf bind-data > /data/valuable; test -e /var/lib/postgresql/data/valuable || printf named-data > /var/lib/postgresql/data/valuable; exec sleep 300"],"environment":{"FIXTURE_PRIVATE":"${FIXTURE_PRIVATE:?fixture secret required}"},"volumes":[{"type":"bind","source":"./readonly","target":"/readonly","read_only":true},{"type":"bind","source":"./data","target":"/data"},{"type":"volume","source":"state","target":"/var/lib/postgresql/data"}],"ports":["127.0.0.1:${PORT:?fixture needs leased port}:8080"]}},"volumes":{"state":{}},"networks":{"default":{"ipam":{"config":[{"subnet":"172.16.250.0/24"}]}}}});
    value["networks"]["secondary"] = serde_json::json!({"internal":true});
    value["services"]["worker"]["networks"] =
        serde_json::json!({"default":{}, "secondary":{"aliases":["worker-secondary"]}});
    value["services"]["worker"]["environment"]["SORT_LAST"] =
        serde_json::json!("value=with=equals");
    value["services"]["worker"]["environment"]["SORT_FIRST"] = serde_json::json!("");
    value["services"]["bootstrap"] = serde_json::json!({"image":"postgres:16-alpine","entrypoint":["/bin/sh","-c"],"command":["n=$$(cat /data/finite-runs 2>/dev/null || echo 0); expr $$n + 1 > /data/finite-runs"],"volumes":[{"type":"bind","source":"./data","target":"/data"},{"type":"volume","source":"state","target":"/var/lib/postgresql/data"}]});
    value["services"]["worker"]["depends_on"] = serde_json::json!({"bootstrap":{"condition":"service_completed_successfully"},"bridge_worker":{"condition":"service_started"}});
    for (name, mode) in [("isolated", "none"), ("bridge_worker", "bridge")] {
        value["services"][name] = serde_json::json!({"image":"postgres:16-alpine","entrypoint":["/bin/sh","-c"],"command":["exec sleep 300"],"network_mode":mode});
    }
    // Cover the image's VOLUME with the store that must survive disappearance.
    // Only the isolated service needs an implicit volume for the rebind check.
    value["volumes"]["dormant"] = serde_json::json!({});
    value["services"]["bridge_worker"]["volumes"] = serde_json::json!([{"type":"volume","source":"dormant","target":"/var/lib/postgresql/data"}]);
    if labels {
        for name in ["worker", "bootstrap", "isolated", "bridge_worker"] {
            value["services"][name]["labels"] = serde_json::json!({"devcoordinator2.deployment":"${DC2_DEPLOYMENT}","devcoordinator2.repository":world.registered.repository_id,"devcoordinator2.worktree":world.registered.worktree_id,"devcoordinator2.component":"${DC2_COMPONENT}","devcoordinator2.generation":"${DC2_GENERATION}"});
        }
    }
    if let Some(external) = external {
        value["services"]["worker"]["volumes"].as_array_mut().unwrap().push(serde_json::json!({"type":"bind","source":external,"target":"/external","read_only":true}));
    }
    value.to_string()
}
fn setup(
    world: &World,
    labels: bool,
    external: Option<&Path>,
) -> (
    crate::deployments::Deployments,
    Arc<InterruptedDocker>,
    Cleanup,
    String,
) {
    for name in ["readonly", "data"] {
        std::fs::create_dir(world.old.join(name)).unwrap();
        own(&world.old.join(name));
    }
    write_owned(
        world.old.join("readonly/config"),
        "read-only configuration\n",
    );
    write_owned(world.old.join(".devcoordinator.toml"), declaration());
    write_owned(
        world.old.join("compose.yaml"),
        compose(world, labels, external),
    );
    write_owned(
        world.old.join("private.env"),
        "FIXTURE_PRIVATE=fixture-private-value-must-not-enter-receipts\n",
    );
    write_owned(world.old.join(".gitignore"), "ignored/\nprivate.env\n");
    git(
        &world.old,
        &[
            "add",
            ".devcoordinator.toml",
            "compose.yaml",
            ".gitignore",
            "readonly",
        ],
    );
    git(&world.old, &["commit", "-qm", "Compose source fixture"]);
    let mut config = super::deployment_journey::config(world);
    config.port_range = (30750, 30799);
    config
        .compose_env_authorizations
        .insert((world.registered.repository_id.clone(), "private.env".into()));
    let adapter = Arc::new(InterruptedDocker {
        real: DockerCli::system(),
        replacement: OnceLock::new(),
        reply_lost: AtomicBool::new(false),
    });
    let deployments = crate::deployments::Deployments::with_adapters(
        config,
        world.database.clone(),
        world.registry.clone(),
        adapter.clone(),
        Arc::new(crate::systemd::SystemdCli::default()),
        Arc::new(crate::deployments::HostNetworkProbe),
        Arc::new(crate::platform::HostClock),
    );
    let id = crate::deployment_state::DeploymentStore::deployment_id(
        &world.registered.worktree_id,
        "service",
        "worktree",
    );
    let project = crate::docker::compose_project(&id, "stack");
    (
        deployments,
        adapter,
        Cleanup {
            projects: vec![project],
            relocation: None,
            images: Vec::new(),
        },
        id,
    )
}

#[test]
#[ignore = "root native Docker/PostgreSQL with explicit non-root Git fixture UID/GID"]
fn real_absent_recorded_compose_stop_preserves_saved_generation_without_runtime_inputs() {
    verify_inactive_finite_compose_alias();
    let world = World::new();
    write_owned(
        world.old.join(".devcoordinator.toml"),
        "schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['stack']\n[deployment.service.component.stack]\ntype='compose'\nfile='compose.yaml'\nenv_file='private.env'\nservices=['worker']\n",
    );
    write_owned(
        world.old.join("compose.yaml"),
        "services:\n  worker:\n    image: postgres:16-alpine\n    environment:\n      PRESERVED_INPUT: ${PRESERVED_INPUT:?required}\n",
    );
    write_owned(
        world.old.join("private.env"),
        "PRESERVED_INPUT=private-fixture-input\n",
    );
    write_owned(world.old.join(".gitignore"), "ignored/\nprivate.env\n");
    let specification =
        crate::repository_config::load_deployment_spec(&world.old, "service").unwrap();
    let id = crate::deployment_state::DeploymentStore::deployment_id(
        &world.registered.worktree_id,
        "service",
        "worktree",
    );
    let project = crate::docker::compose_project(&id, "stack");
    let fingerprint = crate::deployment_state::DeploymentStore::component_fingerprint(
        &specification.components[0],
    );
    let head = git(&world.old, &["rev-parse", "HEAD"]);
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,created_at,created_by_uid,client,updated_at) VALUES($1,$2,$3,'service','worktree','retained',$4,'degraded',1,'t',$5,'fixture','t')", (&id,&world.registered.repository_id,&world.registered.worktree_id,specification.canonical("worktree").to_string(),world.caller.uid))?;
        connection.execute("INSERT INTO generations(deployment_id,number,commit_hash,path,fingerprint,created_at,state) VALUES($1,1,$2,$3,'retained','t','current')", (&id,&head,world.old.to_string_lossy().into_owned()))?;
        connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES($1,'stack','compose',0,$2,'running','failed','healthy',0,'compose',$3,'t')", (&id,&fingerprint,&project))?;
        Ok(())
    }).unwrap();
    // The saved generation is authority for runtime controls. The current
    // draft no longer declares this profile; its absence is not data loss.
    write_owned(world.old.join(".devcoordinator.toml"), "schema=2\n");
    let mut configuration = super::deployment_journey::config(&world);
    configuration
        .compose_env_authorizations
        .insert((world.registered.repository_id.clone(), "private.env".into()));
    assert!(!configuration.deployments_dir().join(&id).exists());
    let snapshot = || {
        world.database.read(|connection| {
        let specification: String=connection.query_row("SELECT spec_json::text FROM deployments WHERE deployment_id=$1",[&id],|row|row.get(0))?;
        let generation: String=connection.query_row("SELECT row_to_json(g)::text FROM generations g WHERE deployment_id=$1 AND number=1",[&id],|row|row.get(0))?;
        Ok((specification,generation))
    }).unwrap()
    };
    let before = snapshot();
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let _cleanup = Cleanup {
        projects: vec![project.clone()],
        relocation: None,
        images: Vec::new(),
    };
    let docker = DockerCli::system();
    let volume = format!("{project}_retained-absence-proof");
    let create_volume = || {
        docker
            .invoke(
                DockerInvocation::new(
                    vec![
                        "volume".into(),
                        "create".into(),
                        "--label".into(),
                        format!("com.docker.compose.project={project}").into(),
                        volume.clone().into(),
                    ],
                    Duration::from_secs(30),
                )
                .unwrap(),
            )
            .unwrap()
    };
    assert!(create_volume().success());
    let observe_volume = || {
        let output = docker
            .invoke(
                DockerInvocation::new(
                    vec!["volume".into(), "inspect".into(), volume.clone().into()],
                    Duration::from_secs(30),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(output.success() && !output.stdout_truncated);
        serde_json::from_str::<serde_json::Value>(&output.stdout).unwrap()
    };
    let original_volume = observe_volume();
    assert!(
        deployments
            .control("stop", None, None, Some(&id), None, &world.caller)
            .is_err(),
        "a retained native volume cannot acquire the completely-absent shortcut"
    );
    assert_eq!(snapshot(), before);
    assert_eq!(observe_volume(), original_volume);
    let remove_volume = || {
        assert!(
            docker
                .invoke(
                    DockerInvocation::new(
                        vec!["volume".into(), "rm".into(), volume.clone().into()],
                        Duration::from_secs(30),
                    )
                    .unwrap()
                )
                .unwrap()
                .success()
        );
    };
    remove_volume();
    let stopped = deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .expect("an exactly owned, completely absent Compose runtime can be stopped without recreating missing inputs");
    assert_eq!(stopped.state, "stopped");
    assert_eq!(snapshot(), before);
    let repeated = deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    assert_eq!(repeated.state, "stopped");
    assert_eq!(snapshot(), before);
    assert!(!configuration.deployments_dir().join(&id).exists());
    assert!(
        DockerCli::system()
            .compose_container_ids(&project)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read(world.old.join("private.env")).unwrap(),
        b"PRESERVED_INPUT=private-fixture-input\n"
    );
    let missing = world.old.join("compose.yaml");
    std::fs::remove_file(&missing).unwrap();
    let mut request = world.request.clone();
    request.allow_stopped_compose_rebind = true;
    let prepared = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    assert_eq!(prepared.pending_deployments, vec![id.clone()]);
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    let reference = World::reference(&prepared);
    assert!(create_volume().success());
    let refused = world
        .registry
        .relocate_verify(reference.clone(), &world.caller);
    remove_volume();
    assert!(
        refused.is_err(),
        "a reappearing native volume must stop the move"
    );
    let appeared = world.new.join("compose.yaml");
    write_owned(&appeared, "services: {}\n");
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    std::fs::remove_file(appeared).unwrap();
    let verified = world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(verified.state, "verified");
    let committed = world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    let (preserved_spec, updated_generation) = snapshot();
    assert_eq!(preserved_spec, before.0);
    let mut expected: serde_json::Value = serde_json::from_str(&before.1).unwrap();
    expected["path"] = serde_json::json!(world.new);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&updated_generation).unwrap(),
        expected
    );
    assert!(!world.old.exists());
    assert!(!world.new.join("compose.yaml").exists());
    assert_eq!(
        std::fs::read(world.new.join("private.env")).unwrap(),
        b"PRESERVED_INPUT=private-fixture-input\n"
    );
    assert!(
        DockerCli::system()
            .compose_container_ids(&project)
            .unwrap()
            .is_empty()
    );
}
#[track_caller]
fn one(project: &str) -> ExactContainerId {
    service_id(project, "worker")
}
#[track_caller]
fn service_id(project: &str, service: &str) -> ExactContainerId {
    let docker = DockerCli::system();
    let ids = docker
        .compose_container_ids(project)
        .unwrap()
        .into_iter()
        .filter(|id| {
            docker
                .inspect(id)
                .unwrap()
                .pointer("/Config/Labels/com.docker.compose.service")
                .and_then(serde_json::Value::as_str)
                == Some(service)
        })
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 1, "expected exactly one {service} container");
    ids[0].clone()
}
#[track_caller]
fn data_volume(container: &ExactContainerId) -> String {
    let info = DockerCli::system().inspect(container).unwrap();
    let mounts = info["Mounts"].as_array().unwrap();
    assert_eq!(mounts.len(), 1, "unexpected extra storage on the service");
    let mount = &mounts[0];
    assert_eq!(mount["Type"], "volume");
    assert_eq!(mount["Destination"], "/var/lib/postgresql/data");
    mount["Name"].as_str().unwrap().to_owned()
}
fn request(receipt: &api::Receipt, action: RebindAction) -> Rebind {
    Rebind {
        relocation_id: receipt.relocation_id.clone(),
        expected_fingerprint: receipt.fingerprint.clone(),
        action,
    }
}
fn exec(id: &ExactContainerId, script: &str) {
    assert!(DockerCli::system().exec_ok(
        id,
        &["/bin/sh".into(), "-c".into(), script.into()],
        Duration::from_secs(30)
    ));
}

fn retention_proof(
    world: &World,
    _id: &str,
    original: &ExactContainerId,
    unrelated: &ExactContainerId,
    unrelated_image: &str,
) {
    use crate::storage::native::Backend;
    let config = super::deployment_journey::config(world);
    let service = crate::storage::StorageService::new(
        config.clone(),
        world.database.clone(),
        Arc::new(crate::platform::HostClock),
        crate::capacity::CapacityBroker::new(world.database.clone(), config.socket_path.clone())
            .unwrap(),
        crate::events::EventService::new(world.database.clone()).unwrap(),
    );
    let context = service.context().unwrap();
    assert!(
        context
            .current_container_ids
            .iter()
            .any(|value| value == original.as_str())
    );
    assert!(
        !context
            .current_container_ids
            .iter()
            .any(|value| value == unrelated.as_str())
    );
    assert!(
        !context
            .current_images
            .iter()
            .any(|value| value == unrelated_image)
    );
    let backend = crate::storage::native::HostBackend::new(config, world.database.clone());
    let docker = DockerCli::system();
    let record = |kind: &str, identity: &str, created: &str| -> crate::storage::model::Record {
        serde_json::from_value(serde_json::json!({"artifact":{"artifact_id":format!("fixture-{kind}"),"revision":1,"name":"isolated-retention-fixture","kind":kind,"effect":"runtime_resource","ownership":"fixture_owned","observed_since_ms":0,"safety":"safe","reasons":[],"protected":false,"deletable":true,"automatic_eligible":true,"dependencies":[],"aliases":[]},"locator":{"type":"docker","object_type":kind,"identity":identity,"created":created},"resource_key":format!("docker:{kind}:{identity}"),"fingerprint":"fixture","last_activity_signature":"fixture","discovered_effect":"runtime_resource","disposal_approved":true,"blockers":[],"recovery_verified":false,"private_aliases":[]})).unwrap()
    };
    for (identity, protected) in [(original, true), (unrelated, false)] {
        let info = docker.inspect(identity).unwrap();
        let record = record(
            "container",
            identity.as_str(),
            info["Created"].as_str().unwrap(),
        );
        let result = backend.validate(
            &record,
            &context,
            std::slice::from_ref(&record.artifact.artifact_id),
        );
        if protected {
            assert_eq!(result.unwrap_err().message, "current_deployment");
        } else {
            result.expect("a different inactive fixture container remains reclaimable");
        }
    }
    let snapshots = world
        .database
        .read(|connection| super::super::compose_rebind::retained_resources(connection))
        .unwrap()
        .1;
    assert!(!snapshots.is_empty());
    for (image, protected) in [(snapshots[0].as_str(), true), (unrelated_image, false)] {
        let output = docker
            .invoke(
                DockerInvocation::new(
                    vec!["image".into(), "inspect".into(), image.into()],
                    Duration::from_secs(30),
                )
                .unwrap(),
            )
            .unwrap();
        let info: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        let record = record("image", image, info[0]["Created"].as_str().unwrap());
        let result = backend.validate(
            &record,
            &context,
            std::slice::from_ref(&record.artifact.artifact_id),
        );
        if protected {
            assert_eq!(result.unwrap_err().message, "current_deployment");
        } else {
            result.expect("an unrelated unused fixture image remains reclaimable");
        }
    }
}

fn verify_inactive_finite_compose_alias() {
    let mut world = World::new();
    let dir = world.old.join("study");
    std::fs::create_dir(&dir).unwrap();
    own(&dir);
    write_owned(dir.join("valuable"), "unchanged data");
    let file = dir.join("compose.yaml");
    write_owned(&file, "services: {study: {image: postgres:16-alpine}}\n");
    write_owned(
        world.old.join(".devcoordinator.toml"),
        "schema=2\n[deployment.finite]\nsource='worktree'\ncomponents=['stack']\n[deployment.finite.component.stack]\ntype='compose'\nfile='study/compose.yaml'\nservices=['study']\nfinite_services=['study']\n",
    );
    let spec = crate::repository_config::load_deployment_spec(&world.old, "finite").unwrap();
    let id = crate::deployment_state::DeploymentStore::deployment_id(
        &world.registered.worktree_id,
        "finite",
        "worktree",
    );
    let project = crate::docker::compose_project(&id, "stack");
    let _cleanup = Cleanup {
        projects: vec![project.clone()],
        relocation: None,
        images: Vec::new(),
    };
    let docker = DockerCli::system();
    let invoke = |args: Vec<String>| {
        let output = docker
            .invoke(
                DockerInvocation::new(
                    args.into_iter().map(Into::into).collect(),
                    Duration::from_secs(30),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(
            output.success(),
            "fixture Docker operation failed: {}",
            output.stderr
        );
        output.stdout.trim().to_owned()
    };
    let id_string = invoke(vec![
        "create".into(),
        "--pull=never".into(),
        "--network=none".into(),
        "--restart=always".into(),
        "--name".into(),
        format!("{project}-study-1"),
        "--label".into(),
        format!("com.docker.compose.project={project}"),
        "--label".into(),
        "com.docker.compose.service=study".into(),
        "--label".into(),
        format!("com.docker.compose.project.working_dir={}", dir.display()),
        "--label".into(),
        format!("com.docker.compose.project.config_files={}", file.display()),
        "--volume".into(),
        format!("{}:/var/lib/postgresql/data:rw", dir.display()),
        "postgres:16-alpine".into(),
    ]);
    let identity = crate::docker::ExactContainerId::parse(id_string.clone()).unwrap();
    let saved = spec.canonical("worktree").to_string();
    let fp = crate::deployment_state::DeploymentStore::component_fingerprint(&spec.components[0]);
    let head = git(&world.old, &["rev-parse", "HEAD"]);
    world.database.transaction(|c|{
        c.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES($1,$2,$3,'finite','worktree','saved',$4,'failed','t',$5,'fixture','t')",(&id,&world.registered.repository_id,&world.registered.worktree_id,&saved,world.caller.uid))?;
        c.execute("INSERT INTO generations(deployment_id,number,commit_hash,path,fingerprint,created_at,state) VALUES($1,1,$2,$3,'saved','t','candidate')",(&id,&head,world.old.to_str().unwrap()))?;
        c.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES($1,'stack','compose',0,$2,'running','failed','unknown',1,'compose',$3,'t')",(&id,&fp,&project))?;
        Ok(())
    }).unwrap();
    write_owned(world.old.join(".devcoordinator.toml"), "schema=2\n");
    std::fs::remove_file(&file).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    world.request.preserve_inactive_finite_compose = true;
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    invoke(vec!["update".into(), "--restart=no".into(), id_string]);
    let original = docker.inspect(&identity).unwrap();
    let prepared = world.prepare();
    let reference = World::reference(&prepared);
    std::fs::rename(&world.old, &world.new).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    std::os::unix::fs::symlink(&world.new, &world.old).unwrap();
    std::os::unix::fs::lchown(&world.old, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    let committed = world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert_eq!(original, docker.inspect(&identity).unwrap());
    assert_eq!(
        std::fs::read(dir.join("valuable")).unwrap(),
        b"unchanged data"
    );
    assert!(!file.exists());
    let state=world.database.read(|c|c.query_row("SELECT d.state,c.desired_state,c.state,g.path,d.spec_json::text FROM deployments d JOIN components c USING(deployment_id) JOIN generations g USING(deployment_id) WHERE d.deployment_id=$1",[&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).map_err(DatabaseError::from)).unwrap();
    assert_eq!(
        (&state.0, &state.1, &state.2, &state.3),
        (
            &"failed".to_owned(),
            &"running".to_owned(),
            &"failed".to_owned(),
            &world.new.to_string_lossy().to_string()
        )
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&saved).unwrap(),
        serde_json::from_str::<serde_json::Value>(&state.4).unwrap()
    );
}

#[test]
#[ignore = "requires root Git/PostgreSQL/Docker fixtures and reserved 30750-30799 / 172.16.250.0/24"]
fn real_compose_bind_rebind_preserves_layers_data_generations_and_recovers_lost_reply() {
    journeys(false, false);
}

// An earlier safety hold is not evidence that the volume was checked.
#[track_caller]
fn expect_changed_payload(error: ProtocolError, phase: &str) {
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            devcoordinator2_api::ErrorCode::ConfigurationConflict,
            "a bind or named-volume payload changed; preserve the data and prepare a fresh exact recovery plan"
        ),
        "named-volume check during {phase}"
    );
}

pub(super) fn journeys(mounted: bool, missing: bool) {
    for &restore in if mounted {
        &[false][..]
    } else {
        &[true, false][..]
    } {
        let (world, mut binding) = if mounted {
            let (world, binding) = super::mounted_compose::Client::world();
            (world, Some(binding))
        } else {
            (World::new(), None)
        };
        let (deployments, adapter, mut cleanup, id) = setup(&world, true, None);
        deployments
            .apply(world.old.to_str(), Some("service"), None, &world.caller)
            .unwrap();
        deployments
            .control("stop", None, None, Some(&id), None, &world.caller)
            .unwrap();
        let original_refusal = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .unwrap_err();
        assert!(
            original_refusal
                .message
                .contains("still binds the old source path")
                || original_refusal.message.contains("ownership differs"),
            "legacy callers retain the original real bind refusal: {}",
            original_refusal.message
        );
        // Retain an actual immutable candidate as the previous generation.
        // Its declaration deliberately needs no ignored private input, which
        // the Git freeze correctly does not copy into retained source.
        write_owned(
            world.old.join(".devcoordinator.toml"),
            declaration().replace("env_file='private.env'\n", ""),
        );
        let mut frozen: serde_json::Value =
            serde_json::from_str(&compose(&world, false, None)).unwrap();
        frozen["services"]["worker"]["environment"]["FIXTURE_PRIVATE"] =
            serde_json::json!("initial-public-fixture");
        write_owned(world.old.join("compose.yaml"), frozen.to_string());
        git(
            &world.old,
            &[
                "add",
                ".devcoordinator.toml",
                "compose.yaml",
                "tracked.txt",
                "untracked.txt",
                "data",
            ],
        );
        git(&world.old, &["commit", "-qm", "retained immutable source"]);
        let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
            path: world.old.to_string_lossy().into_owned(),
            commit: git(&world.old, &["rev-parse", "HEAD"]),
        };
        let retained = deployments
            .apply_with_candidate(None, None, Some(&id), Some(&candidate), &world.caller)
            .unwrap();
        let store = crate::deployment_state::DeploymentStore::new(world.database.clone());
        let previous = store
            .generation(&id, retained.current_generation.unwrap())
            .unwrap()
            .unwrap();
        world
            .registry
            .register(&previous.path, world.caller.uid, world.caller.gid)
            .unwrap();
        // Freeze the clean immutable candidate first. The subsequent ordinary
        // worktree move preserves real dirty, untracked and ignored submodule
        // data with its v5 proof; the mounted variant retains v3 unchanged.
        let module_proof = (!mounted).then(|| {
            let module = super::submodules::modules(&world, 1).remove(0);
            ["payload.txt", "untracked.txt", "ignored/cache.bin"].map(|name| {
                let file = module.join(name);
                let m = std::fs::metadata(&file).unwrap();
                (
                    file.strip_prefix(&world.old).unwrap().to_owned(),
                    m.dev(),
                    m.ino(),
                    m.mode(),
                    std::fs::read(&file).unwrap(),
                )
            })
        });
        // Return to stock worktree Compose ownership without managed labels.
        write_owned(world.old.join(".devcoordinator.toml"), declaration());
        write_owned(world.old.join("compose.yaml"), compose(&world, false, None));
        git(&world.old, &["add", "compose.yaml", ".devcoordinator.toml"]);
        git(&world.old, &["commit", "-qm", "legacy Compose ownership"]);
        deployments
            .apply(world.old.to_str(), Some("service"), None, &world.caller)
            .unwrap();
        let original_project = cleanup.projects[0].clone();
        let original = one(&original_project);
        let witness_project = format!("{original_project}-unrelated");
        cleanup.projects.push(witness_project.clone());
        let docker = DockerCli::system();
        let output = docker
            .invoke(
                DockerInvocation::new(
                    vec![
                        "create".into(),
                        "--network=none".into(),
                        "--label".into(),
                        format!("com.docker.compose.project={witness_project}").into(),
                        "postgres:16-alpine".into(),
                        "/bin/true".into(),
                    ],
                    Duration::from_secs(30),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(output.success());
        let witness = ExactContainerId::parse(output.stdout.trim().to_owned()).unwrap();
        let witness_image = docker
            .snapshot_stopped_container(
                &witness,
                &format!("dc2-retention-witness-{}:fixture", &witness.as_str()[..12]),
                "fixture-unrelated",
            )
            .unwrap();
        cleanup.images.push(witness_image.clone());
        exec(
            &original,
            "printf valuable-container-layer > /layer-preserved; test \"$FIXTURE_PRIVATE\" = fixture-private-value-must-not-enter-receipts; test -f /data/valuable; test -f /var/lib/postgresql/data/valuable",
        );
        if let Some(binding) = &binding {
            binding.assert_container(&world.old, &original);
        }
        let bridge = |project: &str| {
            let container = service_id(project, "bridge_worker");
            assert_eq!(
                data_volume(&container),
                format!("{original_project}_dormant")
            );
            container
        };
        let implicit = missing.then(|| {
            let name = data_volume(&service_id(&original_project, "isolated"));
            assert_eq!(name.len(), 64);
            assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
            exec(
                &bridge(&original_project),
                "printf dormant > /var/lib/postgresql/data/original-data",
            );
            name
        });
        deployments
            .control("stop", None, None, Some(&id), None, &world.caller)
            .unwrap();
        if missing {
            // Its durable data still exists after the originally stopped
            // service is removed outside Compose, just like a missing database.
            DockerCli::system()
                .remove_container_verified(&service_id(&original_project, "bridge_worker"), false)
                .unwrap();
        }
        let state_and_services = || {
            let status = deployments
                .status(None, None, Some(&id), &world.caller)
                .unwrap();
            let components = status
                .components
                .into_iter()
                .map(|component| (component.name, component.state, component.services))
                .collect::<Vec<_>>();
            (
                status.state,
                status.current_generation,
                status.previous_generation,
                components,
            )
        };
        // A status observation is safe during the relocation's directory
        // fingerprint, including when Git could refresh its index stat cache.
        let git_admin = world.old.join(".git");
        let admin_state = || {
            use std::os::unix::fs::MetadataExt;
            let root = std::fs::metadata(&git_admin).unwrap();
            (
                root.dev(),
                root.ino(),
                root.mtime(),
                root.mtime_nsec(),
                root.ctime(),
                root.ctime_nsec(),
                std::fs::read(git_admin.join("index")).unwrap(),
            )
        };
        let before_status = admin_state();
        let original_status = state_and_services();
        assert!(
            admin_state() == before_status,
            "deployment.status modified Git administration"
        );
        let original_missing_status = missing.then_some(original_status);
        let prior = store.get(&id).unwrap().unwrap();
        assert!(prior.previous_generation.is_some());
        assert_eq!(prior.previous_generation, Some(previous.number));
        let previous = store.generation(&id, previous.number).unwrap().unwrap();
        let before_origin = store
            .generation_origin(&id, previous.number)
            .unwrap()
            .unwrap();
        assert_eq!(
            before_origin.worktree_id, world.registered.worktree_id,
            "candidate source identity must be the actual source checkout"
        );
        assert_eq!(
            before_origin.path, world.old,
            "candidate source provenance must point to its actual source before the move"
        );
        world.database.transaction(|connection|{connection.execute("INSERT INTO users(user_id,email,created_at,created_by) VALUES('rebind-viewer','fixture@example.invalid','t','fixture')",[])?;connection.execute("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('rebind-viewer',$1,'viewer','t','fixture')",[&id])?;Ok(())}).unwrap();
        let metadata = world
            .database
            .read(|connection| super::super::compose_rebind::metadata(connection, &id))
            .unwrap();
        let finite_receipts = store
            .compose_completions(&id, "stack", prior.current_generation.unwrap())
            .unwrap();
        assert_eq!(
            finite_receipts.len(),
            1,
            "the fixture retains a real finite execution receipt"
        );
        let finite_runs = std::fs::read(world.old.join("data/finite-runs")).unwrap();
        let mut prepare = world.request.clone();
        prepare.allow_stopped_compose_rebind = true;
        let observe = || {
            world
                .database
                .read(|connection| {
                    super::super::consumers::collect_for_rebind(
                        connection,
                        &world.registered.repository_id,
                        &world.registered.worktree_id,
                        &world.old,
                        true,
                        None,
                    )
                })
                .unwrap()
        };
        let stable = observe();
        for _ in 0..8 {
            assert_eq!(
                stable,
                observe(),
                "native map iteration order must not invalidate unchanged stopped mounts"
            );
        }
        let inspect_fields = || {
            let docker = DockerCli::system();
            docker
                .compose_container_ids(&original_project)
                .unwrap()
                .into_iter()
                .map(|id| {
                    let info = docker.inspect(&id).unwrap();
                    let values = info
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(key, value)| {
                            (
                                key.clone(),
                                super::super::lower_hex(&Sha256::digest(
                                    serde_json::to_vec(value).unwrap(),
                                )),
                            )
                        })
                        .collect::<std::collections::BTreeMap<_, _>>();
                    (id.to_string(), values)
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before_native = inspect_fields();
        let prepared = world
            .registry
            .relocate_prepare(prepare, &world.caller)
            .unwrap_or_else(|error| {
                let after_native = inspect_fields();
                let mut changed = std::collections::BTreeSet::new();
                for (id, fields) in &before_native {
                    for (key, value) in fields {
                        if after_native.get(id).and_then(|fields| fields.get(key)) != Some(value) {
                            changed.insert(key.clone());
                        }
                    }
                }
                panic!("prepare refused: {error:?}; native_changed_fields={changed:?}");
            });
        cleanup.relocation = Some(prepared.relocation_id.clone());
        let stored = world
            .database
            .read(|connection| load_relocation(connection, &prepared.relocation_id))
            .unwrap();
        assert_eq!(
            stored.native.fingerprint_version,
            if mounted { 3 } else { 5 }
        );
        assert_eq!(
            prepared.method,
            if mounted {
                "retarget_bind_mount"
            } else {
                "rename"
            }
        );
        cleanup
            .projects
            .push(format!("{original_project}-{}", prepared.relocation_id));
        let before_move = world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .unwrap_err();
        if !mounted {
            assert!(before_move.message.contains("explicit relocation rebind"));
        }
        if let Some(binding) = &mut binding {
            binding.mount_named_volume(&original);
        }
        let premature_restore = deployments
            .relocate_rebind(request(&prepared, RebindAction::Restore), &world.caller)
            .unwrap_err();
        assert!(
            premature_restore
                .message
                .contains("has not been frozen or replaced"),
            "expected the pre-freeze guard, got {:?}: {}",
            premature_restore.code,
            premature_restore.message
        );
        deployments
            .relocate_rebind(request(&prepared, RebindAction::Freeze), &world.caller)
            .unwrap();
        retention_proof(&world, &id, &original, &witness, &witness_image);
        let journal=world.database.read(|connection|connection.query_row("SELECT snapshot_json::text FROM relocation_consumers WHERE relocation_id=$1",[&prepared.relocation_id],|row|row.get::<_,String>(0)).map_err(DatabaseError::from)).unwrap();
        assert!(!journal.contains("fixture-private-value-must-not-enter-receipts"));
        if let Some(binding) = &mut binding {
            binding.retarget(&world);
        } else {
            std::fs::rename(&world.old, &world.new).unwrap();
        }
        git(&world.new, &["worktree", "repair"]);
        deployments
            .control("stop", None, None, Some(&id), None, &world.caller)
            .unwrap();
        // An earlier safety refusal also returns an error. It cannot prove
        // recovery after a successful create whose reply never arrived.
        let replacement_project = cleanup.projects.last().unwrap().clone();
        adapter
            .replacement
            .set(replacement_project.clone())
            .unwrap();
        let interrupted = deployments
            .relocate_rebind(request(&prepared, RebindAction::Apply), &world.caller)
            .unwrap_err();
        assert!(
            adapter.reply_lost.load(Ordering::Acquire),
            "no successful stopped replacement before {:?}: {}",
            interrupted.code,
            interrupted.message
        );
        assert_eq!(
            interrupted.code,
            devcoordinator2_api::ErrorCode::ConfigurationConflict
        );
        let replacement = one(&replacement_project);
        if let Some(name) = implicit {
            assert_eq!(
                data_volume(&service_id(&replacement_project, "isolated")),
                name
            );
            let ids = DockerCli::system()
                .compose_container_ids(&replacement_project)
                .unwrap();
            assert!(ids.iter().all(|id| DockerCli::system().inspect(id).unwrap()["Config"]["Labels"]["com.docker.compose.service"]!="bridge_worker"));
            let worker = DockerCli::system().inspect(&replacement).unwrap();
            assert!(
                worker["Config"]["Labels"]["com.docker.compose.depends_on"]
                    .as_str()
                    .unwrap()
                    .contains("bridge_worker:service_started:false")
            );
            let volume = DockerCli::system()
                .invoke(
                    DockerInvocation::new(
                        vec![
                            "volume".into(),
                            "inspect".into(),
                            format!("{original_project}_dormant").into(),
                        ],
                        Duration::from_secs(30),
                    )
                    .unwrap(),
                )
                .unwrap();
            assert!(volume.success());
        }
        assert_ne!(original, replacement);
        assert_eq!(
            DockerCli::system()
                .inspect(&replacement)
                .unwrap()
                .pointer("/State/Running")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        if restore {
            std::fs::rename(&world.new, &world.old).unwrap();
            git(&world.old, &["worktree", "repair"]);
            deployments
                .relocate_rebind(request(&prepared, RebindAction::Restore), &world.caller)
                .unwrap();
            assert!(
                DockerCli::system()
                    .compose_container_ids(&replacement_project)
                    .unwrap()
                    .is_empty()
            );
            world
                .registry
                .relocate_cancel(World::reference(&prepared), &world.caller)
                .unwrap();
            retention_proof(&world, &id, &original, &witness, &witness_image);
            deployments
                .control("start", None, None, Some(&id), None, &world.caller)
                .unwrap();
            assert_eq!(one(&original_project), original);
            exec(
                &original,
                "test \"$(cat /layer-preserved)\" = valuable-container-layer; test \"$(cat /data/valuable)\" = bind-data; test \"$(cat /var/lib/postgresql/data/valuable)\" = named-data",
            );
            deployments
                .control("stop", None, None, Some(&id), None, &world.caller)
                .unwrap();
            assert_eq!(
                std::fs::read(world.old.join("data/finite-runs")).unwrap(),
                finite_runs,
                "restore and start must not rerun completed finite work"
            );
        } else {
            deployments
                .relocate_rebind(request(&prepared, RebindAction::Apply), &world.caller)
                .unwrap();
            assert_eq!(
                one(&replacement_project),
                replacement,
                "resume adopts the exact existing stopped replacement"
            );
            let native = DockerCli::system().inspect(&replacement).unwrap();
            let named = PathBuf::from(
                native["Mounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|mount| {
                        mount["Type"].as_str() == Some("volume")
                            && mount["Destination"].as_str() == Some("/var/lib/postgresql/data")
                    })
                    .unwrap()["Source"]
                    .as_str()
                    .unwrap(),
            )
            .join("valuable");
            let named_bytes = std::fs::read(&named).unwrap();
            std::fs::write(&named, b"changed-after-rebind").unwrap();
            let changed = world
                .registry
                .relocate_verify(World::reference(&prepared), &world.caller)
                .unwrap_err();
            std::fs::write(&named, &named_bytes).unwrap();
            expect_changed_payload(changed, "verification");
            world
                .registry
                .relocate_verify(World::reference(&prepared), &world.caller)
                .unwrap();
            std::fs::write(&named, b"changed-after-verification").unwrap();
            let changed = world
                .registry
                .relocate_commit(World::reference(&prepared), &world.caller)
                .unwrap_err();
            std::fs::write(&named, &named_bytes).unwrap();
            expect_changed_payload(changed, "commit");
            let committed = world
                .registry
                .relocate_commit(World::reference(&prepared), &world.caller)
                .unwrap();
            assert_eq!(committed.method, prepared.method);
            if let Some(original) = &original_missing_status {
                assert_eq!(
                    &state_and_services(),
                    original,
                    "the same service remains missing and all desired states are preserved"
                );
            }
            retention_proof(&world, &id, &original, &witness, &witness_image);
            let after = store.get(&id).unwrap().unwrap();
            assert_eq!(
                (
                    after.current_generation,
                    after.previous_generation,
                    after.spec_fingerprint
                ),
                (
                    prior.current_generation,
                    prior.previous_generation,
                    prior.spec_fingerprint
                )
            );
            assert_eq!(
                world
                    .database
                    .read(|connection| super::super::compose_rebind::metadata(connection, &id))
                    .unwrap(),
                metadata
            );
            // A plain start requires all previously configured services to
            // exist. The absent case remains stopped until a subsequent normal
            // rollback explicitly requests a full Compose apply.
            if !missing {
                deployments
                    .control("start", None, None, Some(&id), None, &world.caller)
                    .unwrap();
                exec(
                    &replacement,
                    "test \"$(cat /layer-preserved)\" = valuable-container-layer; test \"$(cat /data/valuable)\" = bind-data; test \"$(cat /var/lib/postgresql/data/valuable)\" = named-data; test \"$FIXTURE_PRIVATE\" = fixture-private-value-must-not-enter-receipts",
                );
                if let Some(binding) = &binding {
                    binding.assert_container(&world.new, &replacement);
                }
                assert_eq!(
                    store
                        .compose_completions(&id, "stack", prior.current_generation.unwrap())
                        .unwrap(),
                    finite_receipts,
                    "native execution IDs and timestamps remain the original successful receipts"
                );
                assert_eq!(
                    store.generation(&id, previous.number).unwrap().unwrap(),
                    previous,
                    "the actual previous immutable generation remains intact"
                );
                assert_eq!(
                    std::fs::read_to_string(previous.path.join("readonly/config")).unwrap(),
                    "read-only configuration\n"
                );
                assert_eq!(
                    std::fs::read_to_string(previous.path.join("data/valuable")).unwrap(),
                    "bind-data"
                );
                assert_eq!(
                    std::fs::read(world.new.join("data/finite-runs")).unwrap(),
                    finite_runs,
                    "rebind and start must not rerun finite work"
                );
                assert!(
                    !DockerCli::system().exec_ok(
                        &replacement,
                        &["touch".into(), "/readonly/not-allowed".into()],
                        Duration::from_secs(30),
                    ),
                    "the read-only bind remains read-only"
                );
                deployments
                    .control("stop", None, None, Some(&id), None, &world.caller)
                    .unwrap();
                assert_eq!(
                    DockerCli::system()
                        .inspect(&original)
                        .unwrap()
                        .pointer("/State/Running")
                        .and_then(serde_json::Value::as_bool),
                    Some(false)
                );
            }
            let origin = store
                .generation_origin(&id, previous.number)
                .unwrap()
                .unwrap();
            assert_eq!(
                origin.path.to_str(),
                world.new.to_str(),
                "the persisted root origin must use the exact canonical registered spelling, including no invented trailing separator"
            );
            let origin_path = world
                .registry
                .current_origin_path(
                    &world.registered.repository_id,
                    &origin.worktree_id,
                    &origin.path,
                )
                .unwrap_or_else(|error|{
                    let current=world.database.read(|connection|connection.query_row("SELECT worktree_path FROM worktrees WHERE worktree_id=$1",[&origin.worktree_id],|row|row.get::<_,String>(0)).map_err(DatabaseError::from)).unwrap();
                    let aliases=world.database.read(|connection|connection.query_row("SELECT count(*) FROM registry_path_aliases WHERE repository_id=$1 AND worktree_id=$2",(&world.registered.repository_id,&origin.worktree_id),|row|row.get::<_,u32>(0)).map_err(DatabaseError::from)).unwrap();
                    panic!("retained origin registration failed: {error:?}; origin_primary={}; origin_old={}; origin_new={}; current_old={}; current_new={}; current_retained={}; aliases={aliases}",origin.worktree_id==world.registered.worktree_id,origin.path==world.old,origin.path==world.new,Path::new(&current)==world.old,Path::new(&current)==world.new,Path::new(&current)==previous.path);
                });
            assert_eq!(origin_path, world.new);
            let origin_info =
                resolve_worktree(&origin_path, Some((world.caller.uid, world.caller.gid)))
                    .expect("retained origin native Git location must be repaired");
            let origin_identity = world
                .registry
                .identity_for_info(&origin_info)
                .expect("retained origin native registration must remain executable");
            assert_eq!(
                origin_identity,
                (
                    world.registered.repository_id.clone(),
                    origin.worktree_id.clone()
                )
            );
            let rolled = deployments
                .rollback(None, None, Some(&id), &world.caller)
                .unwrap();
            assert_eq!(rolled.state, "running");
            if missing {
                exec(
                    &bridge(&replacement_project),
                    "test \"$(cat /var/lib/postgresql/data/original-data)\" = dormant",
                );
            }

            let rollback = one(&replacement_project);
            exec(
                &rollback,
                "test \"$FIXTURE_PRIVATE\" = initial-public-fixture; test \"$(cat /data/valuable)\" = bind-data; test \"$(cat /var/lib/postgresql/data/valuable)\" = named-data",
            );
            deployments
                .control("stop", None, None, Some(&id), None, &world.caller)
                .unwrap();
            let refused = deployments
                .remove(None, None, Some(&id), true, &world.caller)
                .unwrap_err();
            assert!(refused.message.contains("exact recovery retirement"));
            let removed = deployments
                .remove(None, None, Some(&id), false, &world.caller)
                .unwrap();
            assert!(removed.removed && !removed.data_deleted);
            assert!(
                DockerCli::system()
                    .compose_container_ids(&replacement_project)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                DockerCli::system().inspect(&original).is_ok(),
                "ordinary removal retains the exact original recovery container"
            );
            assert_eq!(
                std::fs::read(&named).unwrap(),
                named_bytes,
                "ordinary removal preserves persistent named-volume data"
            );
            let resources = world
                .database
                .read(|connection| super::super::compose_rebind::retained_resources(connection))
                .unwrap();
            assert!(resources.0.iter().any(|id| id == original.as_str()));
            assert!(!resources.1.is_empty());
            retention_proof(&world, &id, &original, &witness, &witness_image);
        }
        if let Some(proof) = module_proof {
            let root = if restore { &world.old } else { &world.new };
            for (relative, dev, ino, mode, bytes) in proof {
                let file = root.join(relative);
                let metadata = std::fs::metadata(&file).unwrap();
                assert_eq!(
                    (metadata.dev(), metadata.ino(), metadata.mode()),
                    (dev, ino, mode)
                );
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    bytes,
                    "Compose rebind must preserve tracked, untracked and ignored submodule data"
                );
            }
        }
        if let Some(binding) = &mut binding {
            binding.release_volume();
        }
        drop(cleanup);
        drop(binding);
    }
}

#[test]
#[ignore = "requires root Git/PostgreSQL/Docker fixtures and reserved 30750-30799 / 172.16.250.0/24"]
fn real_compose_rebind_refuses_external_bind_and_conflicting_native_owner() {
    for conflicting in [false, true] {
        let world = World::new();
        let external = world.old.with_file_name("external-data");
        std::fs::create_dir(&external).unwrap();
        own(&external);
        write_owned(external.join("valuable"), "external data\n");
        let (deployments, _adapter, cleanup, id) =
            setup(&world, true, (!conflicting).then_some(external.as_path()));
        if conflicting {
            let mut value: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(world.old.join("compose.yaml")).unwrap(),
            )
            .unwrap();
            value["services"]["worker"]["labels"]["devcoordinator2.repository"] =
                serde_json::json!("unrelated-repository");
            write_owned(world.old.join("compose.yaml"), value.to_string());
        }
        deployments
            .apply(world.old.to_str(), Some("service"), None, &world.caller)
            .unwrap();
        deployments
            .control("stop", None, None, Some(&id), None, &world.caller)
            .unwrap();
        let original = one(&cleanup.projects[0]);
        let mut prepare = world.request.clone();
        prepare.allow_stopped_compose_rebind = true;
        let error = world
            .registry
            .relocate_prepare(prepare, &world.caller)
            .unwrap_err();
        assert!(if conflicting {
            error.message.contains("owner")
        } else {
            error.message.contains("external")
        });
        assert_eq!(one(&cleanup.projects[0]), original);
        assert_eq!(
            std::fs::read_to_string(external.join("valuable")).unwrap(),
            "external data\n"
        );
        assert!(!world.new.exists());
        drop(cleanup);
    }
}

pub(super) fn declare_copy_destination(world: &World, destination: &Path) {
    world.database.transaction(|connection|{connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','compose-copy-destination','source','Copy fixture',$1)",[destination.to_string_lossy().into_owned()])?;Ok(())}).unwrap();
}

#[test]
#[ignore = "requires root Git/PostgreSQL/Docker fixtures and reserved 30750-30799 / 172.16.250.0/24"]
fn real_cross_device_affected_compose_refuses_before_plan_or_copy_custody() {
    let world = World::new();
    let (deployments, _adapter, cleanup, id) = setup(&world, true, None);
    deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    let destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(destination.path());
    declare_copy_destination(&world, destination.path());
    assert_ne!(
        std::fs::metadata(&world.old).unwrap().dev(),
        std::fs::metadata(destination.path()).unwrap().dev()
    );
    let names = |path: &Path| {
        let mut names = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let before = names(world._temporary.path());
    let original = one(&cleanup.projects[0]);
    let mut request = world.request.clone();
    request.new_path = destination
        .path()
        .join("refused-compose-copy")
        .to_string_lossy()
        .into_owned();
    request.allow_stopped_compose_rebind = true;
    let error = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap_err();
    assert!(
        error.message.contains("affected Compose"),
        "{}",
        error.message
    );
    assert_eq!(
        names(world._temporary.path()),
        before,
        "unsupported transfers create no source custody or evidence paths"
    );
    assert!(
        names(destination.path()).is_empty(),
        "the copy destination remains untouched"
    );
    assert_eq!(one(&cleanup.projects[0]), original);
    assert_eq!(
        std::fs::read_to_string(world.old.join("data/valuable")).unwrap(),
        "bind-data"
    );
    assert_eq!(
        world
            .database
            .read(|connection| connection
                .query_row("SELECT count(*) FROM repository_relocations", [], |row| row
                    .get::<_, u32>(0))
                .map_err(DatabaseError::from))
            .unwrap(),
        0
    );
    drop(cleanup);
}

#[test]
#[ignore = "requires root Git/PostgreSQL/Docker fixtures and reserved 30750-30799 / 172.16.250.0/24"]
fn real_cross_device_idle_sibling_copy_keeps_unrelated_compose_running() {
    let world = World::new();
    let source = world.old.with_file_name("idle-copy-source");
    let linked = world.add_linked(&source);
    let (deployments, _adapter, cleanup, id) = setup(&world, true, None);
    deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    let native = one(&cleanup.projects[0]);
    let destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(destination.path());
    declare_copy_destination(&world, destination.path());
    let target = destination.path().join("copied-idle-sibling");
    let mut request = world.request.clone();
    request.worktree_id = linked.worktree_id.clone();
    request.old_path = source.to_string_lossy().into_owned();
    request.new_path = target.to_string_lossy().into_owned();
    request.allow_stopped_compose_rebind = true;
    let prepared = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    assert_eq!(prepared.method, "verified_copy");
    assert!(prepared.pending_deployments.is_empty());
    world
        .registry
        .ensure_deployment_execution_available(
            &world.registered.repository_id,
            &world.registered.worktree_id,
            &id,
        )
        .expect("an unrelated actual Compose consumer remains admitted while the sibling copies");
    assert!(
        Command::new("/usr/bin/cp")
            .args(["-a", "--"])
            .arg(&source)
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    git(&target, &["worktree", "repair"]);
    git(
        &world.old,
        &["worktree", "repair", target.to_str().unwrap()],
    );
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(!source.exists());
    assert_eq!(
        world.observe(&target).unwrap(),
        (linked.repository_id, linked.worktree_id)
    );
    assert_eq!(one(&cleanup.projects[0]), native);
    assert_eq!(
        DockerCli::system()
            .inspect(&native)
            .unwrap()
            .pointer("/State/Running")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    exec(
        &native,
        "test \"$FIXTURE_PRIVATE\" = fixture-private-value-must-not-enter-receipts; test \"$(cat /data/valuable)\" = bind-data; test \"$(cat /var/lib/postgresql/data/valuable)\" = named-data",
    );
    deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    drop(cleanup);
}
