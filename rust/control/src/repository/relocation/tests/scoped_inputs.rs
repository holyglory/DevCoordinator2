//! Frozen QA inputs must not turn an unrelated checkout into an app source.
//! The real app, current/rollback generations and immutable QA bytes stay live.
use super::*;
use crate::deployment_state::DeploymentStore;
use crate::systemd::SystemdControl;

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_frozen_qa_reference_keeps_running_deployment_and_history_during_idle_move() {
    frozen_qa_reference_journey(false);
}

#[test]
#[ignore = "requires root driver; exact known historic process schema and frozen QA references"]
fn real_historic_process_schema_keeps_frozen_qa_and_running_service_during_idle_move() {
    frozen_qa_reference_journey(true);
}

fn frozen_qa_reference_journey(historic: bool) {
    let world = World::new();
    let idle = world.old.with_file_name("idle-qa-source");
    let linked = world.add_linked(&idle);
    let destination = world.old.with_file_name("moved-qa-source");
    let payload = "immutable historical QA payload\n";
    write_owned(idle.join("manifest.json"), payload);
    let installed_skill = world._temporary.path().join("installed-skill");
    for name in ["qa-tool", "other-tool"] {
        write_owned(idle.join(name), "tool fixture\n");
    }
    std::os::unix::fs::symlink(idle.join("qa-tool"), &installed_skill).unwrap();
    let data = world._temporary.path().join("app-data");
    std::fs::create_dir(&data).unwrap();
    own(&data);
    let configuration = deployment_journey::config(&world);
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let declaration = format!(
        "schema=2\n[test.qa]\nenv={{MANIFEST={},HOLD={},SKILL={}}}\n[[test.qa.check]]\nname='read'\ntier='development'\ncommand=['/bin/sh','-c','cat \"$MANIFEST\"; while test -e \"$HOLD\"; do /usr/bin/sleep 0.1; done']\n[deployment.service]\nsource='checkout'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='process'\ncommand=['/bin/sh','-c','cat version.txt >> \"$DATA_ROOT/history\"; exec /usr/bin/sleep 300']\nenv={{DATA_ROOT={}}}\n",
        serde_json::to_string(idle.join("manifest.json").to_str().unwrap()).unwrap(),
        serde_json::to_string(data.join("hold-qa").to_str().unwrap()).unwrap(),
        serde_json::to_string(installed_skill.to_str().unwrap()).unwrap(),
        serde_json::to_string(data.to_str().unwrap()).unwrap(),
    );
    // Real manifests embed long, non-path command arguments. They must not
    // bind every sibling checkout while the true QA reference stays protected.
    let declaration = declaration.replace(
        "exec /usr/bin/sleep",
        &format!(": {}; exec /usr/bin/sleep", "A".repeat(900)),
    );
    write_owned(world.old.join(".devcoordinator.toml"), &declaration);
    write_owned(world.old.join("version.txt"), "one\n");
    git(&world.old, &["add", ".devcoordinator.toml", "version.txt"]);
    git(
        &world.old,
        &["commit", "-qm", "app one with separate QA input"],
    );
    let id = DeploymentStore::deployment_id(&world.registered.worktree_id, "service", "checkout");
    struct Cleanup {
        deployments: crate::deployments::Deployments,
        id: String,
        caller: Caller,
        slices: Vec<String>,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ =
                self.deployments
                    .control("stop", None, None, Some(&self.id), None, &self.caller);
            let systemd = crate::systemd::SystemdCli::default();
            for slice in &self.slices {
                if let Ok(path) = systemd.control_group_path(slice)
                    && systemd.prove_cgroup_empty(path.as_deref(), std::time::Duration::ZERO)
                {
                    let _ = systemd.stop_unit(slice);
                }
            }
        }
    }
    let _cleanup = Cleanup {
        deployments: deployments.clone(),
        id: id.clone(),
        caller: world.caller.clone(),
        slices: vec![
            format!("{}-{id}.slice", configuration.deploy_unit_prefix()),
            format!("{}.slice", configuration.deploy_unit_prefix()),
            configuration.slice_name.clone(),
        ],
    };
    deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    wait_history(&data.join("history"), "one\n");
    write_owned(world.old.join("version.txt"), "two\n");
    git(&world.old, &["add", "version.txt"]);
    git(&world.old, &["commit", "-qm", "app two keeps frozen QA"]);
    deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    wait_history(&data.join("history"), "one\ntwo\n");
    let store = DeploymentStore::new(world.database.clone());
    if historic {
        let row = store.get(&id).unwrap().unwrap();
        let mut saved: serde_json::Value = serde_json::from_str(&row.spec_json).unwrap();
        for component in saved["components"].as_array_mut().unwrap() {
            super::legacy_process::historic(component);
        }
        world.database.transaction(|connection| {
            connection.execute("UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",(saved.to_string(),&id))?;
            for component in saved["components"].as_array().unwrap() {
                let fp=DeploymentStore::fingerprint(component);
                connection.execute("UPDATE components SET spec_fingerprint=$1 WHERE deployment_id=$2 AND name=$3",(&fp,&id,component["name"].as_str().unwrap()))?;
            }
            Ok(())
        }).unwrap();
    }
    let before = store.get(&id).unwrap().unwrap();
    let current = store
        .generation(&id, before.current_generation.unwrap())
        .unwrap()
        .unwrap();
    let previous = store
        .generation(&id, before.previous_generation.unwrap())
        .unwrap()
        .unwrap();
    let original_current = std::fs::read(current.path.join(".devcoordinator.toml")).unwrap();
    let original_previous = std::fs::read(previous.path.join(".devcoordinator.toml")).unwrap();
    let unit = world.database.read(|connection| connection.query_row("SELECT binding_identity FROM components WHERE deployment_id=$1 AND name='worker'", [&id], |row| row.get::<_,String>(0)).map_err(DatabaseError::from)).unwrap();
    let systemd = crate::systemd::SystemdCli::default();
    let native_before = systemd
        .show_unit(
            &unit,
            &["MainPID", "ActiveState", "ExecMainStartTimestampMonotonic"],
        )
        .unwrap();
    assert!(
        native_before
            .iter()
            .any(|(key, value)| key == "ActiveState" && value == "active")
    );
    let mut request = world.request.clone();
    request.worktree_id = linked.worktree_id.clone();
    request.old_path = idle.to_string_lossy().into_owned();
    request.new_path = destination.to_string_lossy().into_owned();
    request.idempotency_key = "idle-with-frozen-qa-reference".into();
    for root in [&world.old, &current.path, &previous.path] {
        let original = std::fs::read(root.join(".devcoordinator.toml")).unwrap();
        for reference in [
            idle.join("data").to_string_lossy().into_owned(),
            relative_reference(root, &idle.join("data")),
        ] {
            let changed = declaration.replace(
                &serde_json::to_string(data.to_str().unwrap()).unwrap(),
                &serde_json::to_string(&reference).unwrap(),
            );
            write_owned(root.join(".devcoordinator.toml"), changed);
            let refused = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            write_owned(root.join(".devcoordinator.toml"), &original);
            assert!(
                refused.is_err(),
                "actual app references in source/current/rollback must remain protected"
            );
        }
    }
    for root in [&current.path, &previous.path] {
        let path = root.join(".devcoordinator.toml");
        let hidden = root.join("fixture-hidden-config");
        std::fs::rename(&path, &hidden).unwrap();
        let refused = world
            .registry
            .relocate_prepare(request.clone(), &world.caller);
        std::fs::rename(&hidden, &path).unwrap();
        assert!(
            refused.is_err(),
            "the actual current/rollback configuration remains required"
        );
    }
    for root in [&world.old, &current.path, &previous.path] {
        let original = std::fs::read(root.join(".devcoordinator.toml")).unwrap();
        let alias = root.join("qa-relative-alias");
        std::os::unix::fs::symlink(&idle, &alias).unwrap();
        let changed = declaration.replace(
            &serde_json::to_string(data.to_str().unwrap()).unwrap(),
            "\"qa-relative-alias/data\"",
        );
        write_owned(root.join(".devcoordinator.toml"), changed);
        let refused = world
            .registry
            .relocate_prepare(request.clone(), &world.caller);
        write_owned(root.join(".devcoordinator.toml"), &original);
        std::fs::remove_file(alias).unwrap();
        assert!(
            refused.is_err(),
            "a bare relative app reference through a real alias still resolves into this move"
        );
    }
    let ambiguous = declaration.replace("[test.qa]", "[test.qa]\nunknown_input_owner=true");
    write_owned(current.path.join(".devcoordinator.toml"), ambiguous);
    let refused = world
        .registry
        .relocate_prepare(request.clone(), &world.caller);
    write_owned(current.path.join(".devcoordinator.toml"), &original_current);
    let error =
        refused.expect_err("unknown QA fields cannot establish unambiguous input ownership");
    assert!(error.message.contains(&id) && error.message.contains("retained generation"));
    let unschedulable = declaration.replace("name='read'", "name='read'\nrole='preflight'");
    write_owned(current.path.join(".devcoordinator.toml"), &unschedulable);
    let error = crate::repository_config::load_test_spec(&current.path, Some("qa")).unwrap_err();
    assert!(error.to_string().contains("preflight must invalidate"));
    let mut retained_request = request.clone();
    retained_request.idempotency_key.push_str("-retained");
    let retained = world
        .registry
        .relocate_prepare(retained_request, &world.caller)
        .expect("a retired test's scheduling error leaves its input ownership provable");
    assert!(retained.pending_deployments.is_empty());
    assert!(
        world
            .registry
            .ensure_test_input_execution_available(&current.path)
            .is_err()
    );
    let cancelled = world
        .registry
        .relocate_cancel(World::reference(&retained), &world.caller)
        .unwrap();
    request.expected_checkout_revision = cancelled.checkout_revision;
    assert_eq!(
        std::fs::read(current.path.join(".devcoordinator.toml")).unwrap(),
        unschedulable.as_bytes()
    );
    write_owned(current.path.join(".devcoordinator.toml"), &original_current);
    // A surviving generation may carry an older declaration schema. A
    // disjoint missing link there must not stop this live sibling's move.
    let optional = current.path.join("optional-tool");
    std::os::unix::fs::symlink("missing-tool", &optional).unwrap();
    write_owned(
        current.path.join(".devcoordinator.toml"),
        "schema=999\nargument='optional-tool'\n",
    );
    let mut optional_request = request.clone();
    optional_request.idempotency_key = "opaque-generation-disjoint-missing".into();
    let prepared = world
        .registry
        .relocate_prepare(optional_request, &world.caller)
        .unwrap();
    assert!(prepared.pending_deployments.is_empty());
    assert!(
        world
            .registry
            .ensure_test_input_execution_available(&current.path)
            .is_ok()
    );
    let cancelled = world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
    request.expected_checkout_revision = cancelled.checkout_revision;
    std::fs::remove_file(optional).unwrap();
    write_owned(current.path.join(".devcoordinator.toml"), &original_current);
    let historical_qa =
        [current.path.clone(), previous.path.clone()].map(|path| historical_reader(&path));
    let capacity = crate::capacity::CapacityBroker::new(
        world.database.clone(),
        configuration.capacity_socket_path(),
    )
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let capacity_server = capacity.clone();
    let server = runtime.spawn(async move { capacity_server.serve(stop).await });
    let lifecycle = crate::test_lifecycle::TestLifecycle::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
        capacity,
        crate::test_logs::TestLogService::new(world.database.clone(), world.registry.clone()),
        std::sync::Arc::new(crate::platform::HostClock),
    )
    .unwrap();
    struct TestCleanup {
        lifecycle: crate::test_lifecycle::TestLifecycle,
        path: String,
        caller: Caller,
        shutdown: tokio::sync::watch::Sender<bool>,
    }
    impl Drop for TestCleanup {
        fn drop(&mut self) {
            let _ = self.lifecycle.stop(&self.path, None, &self.caller);
            let _ = self.shutdown.send(true);
        }
    }
    let _test_cleanup = TestCleanup {
        lifecycle: lifecycle.clone(),
        path: world.old.to_string_lossy().into_owned(),
        caller: world.caller.clone(),
        shutdown,
    };
    let start = devcoordinator2_api::params::StartTest {
        supervised_check: None,
        path: world.old.to_string_lossy().into_owned(),
        test: Some("qa".into()),
        checks: Vec::new(),
        targets: Vec::new(),
        cases: Default::default(),
        tier: devcoordinator2_api::params::ValidationTier::Development,
        mode: devcoordinator2_api::params::StartMode::Attach,
        replace_run_id: None,
        expected_worktree_id: None,
        wait_for_slot: true,
        deadline_at: None,
    };
    write_owned(data.join("hold-qa"), "hold only this fixture QA reader\n");
    lifecycle.start(start.clone(), &world.caller).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err(),
        "an actual active QA reader keeps its input protected"
    );
    std::fs::remove_file(data.join("hold-qa")).unwrap();
    wait_test_finished(&lifecycle, &world.old, &world.caller);
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    assert!(
        prepared.pending_deployments.is_empty(),
        "the still-running app is unrelated to this source"
    );
    for root in [&world.old, &current.path, &previous.path] {
        assert!(
            world
                .registry
                .ensure_test_input_execution_available(root)
                .is_err(),
            "the exact retained QA roots are fenced"
        );
    }
    let blocked = lifecycle.start(start.clone(), &world.caller).unwrap_err();
    assert!(
        blocked.message.contains("retained test input"),
        "new QA reader is fenced by this exact pending move: {blocked:?}"
    );
    world
        .registry
        .ensure_deployment_execution_available(
            &world.registered.repository_id,
            &world.registered.worktree_id,
            &id,
        )
        .unwrap();
    std::fs::rename(&idle, &destination).unwrap();
    git(
        &world.old,
        &["worktree", "repair", destination.to_str().unwrap()],
    );
    // Keep the installed test argument unchanged. Moving its logical link to a
    // different object within the same checkout must still refuse verification.
    std::fs::remove_file(&installed_skill).unwrap();
    std::os::unix::fs::symlink(destination.join("other-tool"), &installed_skill).unwrap();
    let wrong = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert_eq!(
        wrong.message,
        "deployment input identity changed after relocation preparation"
    );
    std::fs::remove_file(&installed_skill).unwrap();
    std::os::unix::fs::symlink(destination.join("qa-tool"), &installed_skill).unwrap();
    let pinned: String = world
        .database
        .read(|connection| {
            connection
                .query_row(
                    "SELECT native_json FROM repository_relocations WHERE relocation_id=$1",
                    [&prepared.relocation_id],
                    |row| row.get(0),
                )
                .map_err(DatabaseError::from)
        })
        .unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&pinned).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("scoped_configuration_inputs");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("test_input_references");
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE repository_relocations SET native_json=$1 WHERE relocation_id=$2",
                (legacy.to_string(), &prepared.relocation_id),
            )?;
            Ok(())
        })
        .unwrap();
    let refused = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller);
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE repository_relocations SET native_json=$1 WHERE relocation_id=$2",
                (&pinned, &prepared.relocation_id),
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        refused.is_err(),
        "old pending receipts retain the conservative whole-configuration guard"
    );
    for root in [&world.old, &current.path, &previous.path] {
        let file = root.join(".devcoordinator.toml");
        let original = std::fs::read(&file).unwrap();
        let mut changed = original.clone();
        changed.extend_from_slice(b"\n# changed frozen QA input\n");
        write_owned(&file, changed);
        let refused = world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller);
        write_owned(&file, original);
        assert!(
            refused.is_err(),
            "the complete source/current/rollback configuration bytes stay pinned"
        );
    }
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    // The operator keeps the exact historic QA locator compatible after commit.
    // No frozen source, saved spec, or receipt is rewritten.
    std::os::unix::fs::symlink(&destination, &idle).unwrap();
    assert_eq!(
        std::fs::read(idle.join("manifest.json")).unwrap(),
        payload.as_bytes()
    );
    assert_eq!(
        [current.path.clone(), previous.path.clone()].map(|path| historical_reader(&path)),
        historical_qa
    );
    lifecycle.start(start, &world.caller).unwrap();
    wait_test_finished(&lifecycle, &world.old, &world.caller);
    assert_eq!(
        std::fs::read(current.path.join(".devcoordinator.toml")).unwrap(),
        original_current
    );
    assert_eq!(
        std::fs::read(previous.path.join(".devcoordinator.toml")).unwrap(),
        original_previous
    );
    let after = store.get(&id).unwrap().unwrap();
    assert_eq!(after.spec_json, before.spec_json);
    assert_eq!(after.spec_fingerprint, before.spec_fingerprint);
    assert_eq!(after.current_generation, before.current_generation);
    assert_eq!(after.previous_generation, before.previous_generation);
    assert_eq!(after.state, before.state);
    assert_eq!(
        systemd
            .show_unit(
                &unit,
                &["MainPID", "ActiveState", "ExecMainStartTimestampMonotonic"]
            )
            .unwrap(),
        native_before
    );
    assert_eq!(
        std::fs::read_to_string(data.join("history")).unwrap(),
        "one\ntwo\n"
    );
    let _ = _test_cleanup.shutdown.send(true);
    runtime.block_on(server).unwrap().unwrap();
}

fn historical_reader(root: &Path) -> Vec<u8> {
    let spec = crate::repository_config::load_test_spec(root, Some("qa")).unwrap();
    let command = spec.checks[0].command.as_ref().unwrap();
    let owner = caller();
    let output = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", owner.uid),
            format!("--regid={}", owner.gid),
        ])
        .args(["--init-groups", "--reset-env", "--"])
        .args(command)
        .envs(&spec.env)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the exact retained QA reader failed"
    );
    output.stdout
}

fn relative_reference(root: &Path, target: &Path) -> String {
    let shared = root
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative = PathBuf::new();
    for _ in root.components().skip(shared) {
        relative.push("..");
    }
    for part in target.components().skip(shared) {
        relative.push(part.as_os_str());
    }
    relative.to_string_lossy().into_owned()
}

fn wait_test_finished(
    lifecycle: &crate::test_lifecycle::TestLifecycle,
    path: &Path,
    caller: &Caller,
) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(12);
    loop {
        let summary = lifecycle.status(path.to_str().unwrap(), caller).unwrap();
        if summary.status != devcoordinator2_api::results::TestStatus::Running {
            assert_eq!(
                summary.status,
                devcoordinator2_api::results::TestStatus::Passed
            );
            // A terminal summary is published before private log finalization.
            let pending = path
                .join(".devcoordinator/test/logs/runs")
                .join(&summary.run_id)
                .join("finalization.pending");
            if !pending.exists() {
                return;
            }
        }
        assert!(
            std::time::Instant::now() < until,
            "governed QA reader did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn wait_history(path: &Path, expected: &str) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::fs::read_to_string(path).ok().as_deref() != Some(expected) {
        assert!(
            std::time::Instant::now() < until,
            "the real app did not publish its expected version"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
