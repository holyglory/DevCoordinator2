//! A production-era saved process row predates Compose option fields. It is
//! preserved as recorded; loading it must not apply today's source declaration.
use super::*;
use crate::deployment_state::DeploymentStore;

struct Cleanup {
    deployments: crate::deployments::Deployments,
    id: String,
    caller: Caller,
    configuration: crate::config::Config,
    bindings: std::cell::RefCell<Vec<String>>,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        use crate::systemd::SystemdControl;
        let stopped =
            self.deployments
                .control("stop", None, None, Some(&self.id), None, &self.caller);
        let systemd = crate::systemd::SystemdCli::default();
        if stopped.is_err() {
            // The red regression deliberately makes the old normal decoder
            // refuse stop. Retire only the exact originally-created fixture
            // unit, with its unchanged principal/command/name still proven.
            for unit in self.bindings.borrow().iter() {
                let expected = format!(
                    "{}-{}-worker-g1.service",
                    self.configuration.deploy_unit_prefix(),
                    self.id
                );
                if unit != &expected {
                    continue;
                }
                if let Ok(values) = systemd.show_unit(unit, &["Id", "User", "ExecStart"]) {
                    let values = values
                        .into_iter()
                        .collect::<std::collections::BTreeMap<_, _>>();
                    if values.get("Id") == Some(unit)
                        && values.get("User") == Some(&self.caller.uid.to_string())
                        && values.get("ExecStart").is_some_and(|v| {
                            v.contains("path=/usr/bin/sleep")
                                && v.contains("argv[]=/usr/bin/sleep 300")
                        })
                    {
                        let _ = systemd.stop_unit(unit);
                    }
                }
            }
        }
        for slice in [
            format!(
                "{}-{}.slice",
                self.configuration.deploy_unit_prefix(),
                self.id
            ),
            format!("{}.slice", self.configuration.deploy_unit_prefix()),
            self.configuration.slice_name.clone(),
        ] {
            if let Ok(group) = systemd.control_group_path(&slice)
                && systemd.prove_cgroup_empty(group.as_deref(), Duration::ZERO)
            {
                let _ = systemd.stop_unit(&slice);
            }
        }
    }
}

pub(super) fn historic(component: &mut serde_json::Value) {
    let object = component.as_object_mut().unwrap();
    for key in [
        "compose_files",
        "compose_env_file",
        "compose_build",
        "finite_services",
        "independent_services",
        "compose_timeout_seconds",
        "allow_new_privileges",
    ] {
        object.remove(key);
    }
    object.insert("compose_file".into(), serde_json::Value::Null);
}

#[test]
#[ignore = "root native Git/PostgreSQL/systemd; exact historical process serialization"]
fn real_historic_process_profile_stops_and_relocates_without_rewriting_saved_semantics() {
    let world = World::new();
    let configuration = super::deployment_journey::config(&world);
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let declaration = "schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='process'\ncommand=['/usr/bin/sleep','300']\n";
    write_owned(world.old.join(".devcoordinator.toml"), declaration);
    git(&world.old, &["add", ".devcoordinator.toml"]);
    git(&world.old, &["commit", "-qm", "historical process fixture"]);
    let id = DeploymentStore::deployment_id(&world.registered.worktree_id, "service", "worktree");
    let store = DeploymentStore::new(world.database.clone());
    let cleanup = Cleanup {
        deployments: deployments.clone(),
        id: id.clone(),
        caller: world.caller.clone(),
        configuration,
        bindings: Default::default(),
    };
    deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    *cleanup.bindings.borrow_mut() = store
        .components(&id)
        .unwrap()
        .into_iter()
        .filter_map(|c| c.binding_identity)
        .collect();
    let modern = store.get(&id).unwrap().unwrap();
    let generation = modern.current_generation.unwrap();
    let retained = store.generation(&id, generation).unwrap().unwrap();
    let mut specification: serde_json::Value = serde_json::from_str(&modern.spec_json).unwrap();
    for component in specification["components"].as_array_mut().unwrap() {
        historic(component);
    }
    let modern_value: serde_json::Value = serde_json::from_str(&modern.spec_json).unwrap();
    assert_eq!(
        crate::repository_config::normalized_saved_specification(&specification).unwrap(),
        modern_value,
        "known historic process defaults must preserve the exact original process semantics"
    );
    let mut unknown_modern = modern_value.clone();
    unknown_modern["components"][0]["unknown_future_option"] = true.into();
    assert_eq!(
        crate::repository_config::normalized_saved_specification(&unknown_modern).unwrap(),
        unknown_modern,
        "normalizing a historical form must never erase an unknown modern option"
    );
    let component_fingerprint = DeploymentStore::fingerprint(&specification["components"][0]);
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",
                (specification.to_string(), &id),
            )?;
            connection.execute(
                "UPDATE components SET spec_fingerprint=$1 WHERE deployment_id=$2",
                (&component_fingerprint, &id),
            )?;
            Ok(())
        })
        .unwrap();
    use crate::systemd::SystemdControl;
    let unit = cleanup.bindings.borrow()[0].clone();
    for case in [
        "absent",
        "missing-field",
        "positive-compose-file",
        "mixed-forms",
        "compose-kind",
        "positive-image",
        "positive-services",
        "positive-volumes",
        "extra-privileges",
        "duplicate-component",
        "mixed-component-schemas",
        "ambiguous-order",
    ] {
        let mut rejected = specification.clone();
        let component = &mut rejected["components"][0];
        match case {
            "absent" => rejected = serde_json::json!({}),
            "missing-field" => {
                component.as_object_mut().unwrap().remove("env");
            }
            "positive-compose-file" => component["compose_file"] = "compose.yaml".into(),
            "mixed-forms" => component["compose_files"] = serde_json::json!([]),
            "compose-kind" => component["type"] = "compose".into(),
            "positive-image" => component["image"] = "postgres:16-alpine".into(),
            "positive-services" => component["services"] = serde_json::json!(["setup"]),
            "positive-volumes" => component["volumes"] = serde_json::json!(["valuable:/data"]),
            "extra-privileges" => component["allow_new_privileges"] = true.into(),
            "duplicate-component" => {
                let duplicate = component.clone();
                rejected["components"]
                    .as_array_mut()
                    .unwrap()
                    .push(duplicate);
            }
            "mixed-component-schemas" => {
                rejected["components"]
                    .as_array_mut()
                    .unwrap()
                    .push(modern_value["components"][0].clone());
            }
            "ambiguous-order" => component["order"] = 99.into(),
            _ => unreachable!(),
        }
        world
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",
                    (rejected.to_string(), &id),
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            deployments
                .control("stop", None, None, Some(&id), None, &world.caller)
                .is_err(),
            "ambiguous legacy form must remain refused: {case}"
        );
        assert_eq!(
            crate::systemd::SystemdCli::default()
                .process_state(&unit)
                .unwrap()
                .state,
            "running",
            "a refused decoder must not touch the native process: {case}"
        );
    }
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",
                (specification.to_string(), &id),
            )?;
            Ok(())
        })
        .unwrap();
    let stopped = deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    assert_eq!(stopped.state, "stopped");
    let before = store.get(&id).unwrap().unwrap();
    let components = store.components(&id).unwrap();
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE components SET spec_fingerprint='mismatch' WHERE deployment_id=$1",
                [&id],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err(),
        "historical shape does not waive component fingerprint proof"
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE components SET spec_fingerprint=$1 WHERE deployment_id=$2",
                (&component_fingerprint, &id),
            )?;
            Ok(())
        })
        .unwrap();
    write_owned(
        world.old.join(".devcoordinator.toml"),
        declaration.replace("'300'", "'301'"),
    );
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err(),
        "current user draft must not replace the historical saved recipe"
    );
    write_owned(world.old.join(".devcoordinator.toml"), declaration);
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        store.get(&id).unwrap().unwrap(),
        before,
        "relocation must preserve the raw historical spec and failed/runtime history"
    );
    assert_eq!(
        store.components(&id).unwrap(),
        components,
        "historical component fingerprint/desired state must stay recorded"
    );
    let moved = store.generation(&id, generation).unwrap().unwrap();
    assert_eq!(moved.path, world.new);
    assert_eq!(
        (moved.number, moved.commit_hash, moved.fingerprint),
        (retained.number, retained.commit_hash, retained.fingerprint)
    );
    assert_eq!(
        std::fs::read_to_string(world.new.join(".devcoordinator.toml")).unwrap(),
        declaration
    );
}
