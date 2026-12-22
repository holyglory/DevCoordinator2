//! Real deployment/relocation journey over private Git, systemd and PostgreSQL.
//! Runtime paths, units, logs and persistent data belong only to this fixture.
use super::*;
use crate::deployment_state::DeploymentStore;
use std::os::unix::fs::PermissionsExt;

pub(super) fn config(world: &World) -> crate::config::Config {
    let base = world._temporary.path();
    let state_dir = base.join("runtime");
    // Match root acceptance. Git runs as the fixture user and must traverse
    // both root-owned parents even when the driver inherits umask 0027.
    // A second configuration read must leave the running fixture untouched.
    if !state_dir.try_exists().unwrap() {
        for (directory, mode) in [(&state_dir, 0o751), (&state_dir.join("deployments"), 0o755)] {
            std::fs::create_dir(directory).unwrap();
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }
    crate::config::Config {
        socket_path: base.join("unused.sock"),
        sandbox_bridge_dir: base.join("unused-bridge"),
        state_dir,
        unit_prefix: format!("devcoordinator2-rustint-relocation-{}", std::process::id()),
        slice_name: format!(
            "devcoordinator2-rustint-relocation-{}.slice",
            std::process::id()
        ),
        client_group: "fixture".into(),
        port_range: (46000, 46100),
        base_domain: "fixture.invalid".into(),
        edge_uid: None,
        admin_emails: vec![],
        telegram_token_file: None,
        telegram_api: "https://fixture.invalid".into(),
        bugs_dir: base.join("bugs"),
        compose_env_allowlist_file: None,
        compose_env_authorizations: Default::default(),
        codex_usage_sources_file: None,
        codex_usage_sources: vec![],
    }
}

fn wait_history(path: &Path, expected: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::fs::read_to_string(path).ok().as_deref() != Some(expected) {
        assert!(
            std::time::Instant::now() < deadline,
            "the real deployed process did not publish its expected version"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_stopped_deployment_moves_restarts_and_rolls_back_through_public_operations() {
    stopped_deployment_journey(Journey::Rename);
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_stopped_deployment_copies_across_devices_restarts_and_rolls_back() {
    stopped_deployment_journey(Journey::Copy);
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_stopped_deployment_keeps_a_failed_update_visible_after_move_and_restart() {
    stopped_deployment_journey(Journey::FailedUpdate);
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_stopped_deployment_keeps_a_failed_update_visible_after_copy_and_restart() {
    stopped_deployment_journey(Journey::FailedCopy);
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_stopped_checkout_keeps_current_rollback_and_unapplied_draft_separate() {
    stopped_deployment_journey(Journey::Draft);
}

#[test]
#[ignore = "root Git/PostgreSQL/systemd; preserve pending receipts from before unbound-process support"]
fn real_pre_unbound_pending_draft_receipt_preserves_configured_input_roots() {
    stopped_deployment_journey(Journey::LegacyDraft);
}

enum Journey {
    Rename,
    Copy,
    FailedUpdate,
    FailedCopy,
    Draft,
    LegacyDraft,
}

fn stopped_deployment_journey(journey: Journey) {
    let copied = matches!(journey, Journey::Copy | Journey::FailedCopy);
    let unapplied_draft = matches!(journey, Journey::Draft | Journey::LegacyDraft);
    let last_apply_failed =
        unapplied_draft || matches!(journey, Journey::FailedUpdate | Journey::FailedCopy);
    let legacy_context = matches!(journey, Journey::LegacyDraft);
    let mut world = World::new();
    let _destination = if copied {
        let destination = tempfile::tempdir_in("/dev/shm").unwrap();
        own(destination.path());
        assert_ne!(
            std::fs::metadata(&world.old).unwrap().dev(),
            std::fs::metadata(destination.path()).unwrap().dev()
        );
        world.new = destination.path().join("copied-deployment");
        world.request.new_path = world.new.to_string_lossy().into_owned();
        world.database.transaction(|connection| {connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','copy-destination','source','Destination',$1)",[destination.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
        Some(destination)
    } else {
        None
    };
    let data = world._temporary.path().join("persistent-data");
    std::fs::create_dir(&data).unwrap();
    own(&data);
    let configuration = config(&world);
    if unapplied_draft {
        world.registry = world.registry.with_deployment_inputs(&configuration);
    }
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let command = serde_json::to_string(&vec![
        "/bin/sh",
        "-c",
        "cat version.txt >> \"$DATA_ROOT/history\"; exec /usr/bin/sleep 300",
    ])
    .unwrap();
    let declaration = format!(
        "schema=2\n[deployment.service]\nsource='checkout'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='process'\ncommand={command}\nenv={{DATA_ROOT={}}}\n",
        serde_json::to_string(data.to_str().unwrap()).unwrap()
    );
    write_owned(world.old.join(".devcoordinator.toml"), &declaration);
    write_owned(world.old.join("version.txt"), "one\n");
    git(&world.old, &["add", ".devcoordinator.toml", "version.txt"]);
    git(&world.old, &["commit", "-qm", "version one"]);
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
            use crate::systemd::SystemdControl;
            let systemd = crate::systemd::SystemdCli::default();
            for slice in &self.slices {
                if let Ok(cgroup) = systemd.control_group_path(slice)
                    && systemd.prove_cgroup_empty(cgroup.as_deref(), std::time::Duration::ZERO)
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
    let first = deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    assert_eq!(first.deployment_id, id);
    wait_history(&data.join("history"), "one\n");
    let store = DeploymentStore::new(world.database.clone());
    let fail_apply = || {
        let failing = declaration.replace(
            "components=['worker']",
            "build=['/bin/false']\ncomponents=['worker']",
        );
        write_owned(world.old.join(".devcoordinator.toml"), failing);
        assert!(
            deployments
                .apply(world.old.to_str(), Some("service"), None, &world.caller)
                .is_err()
        );
        write_owned(world.old.join(".devcoordinator.toml"), &declaration);
        let failed = store
            .generations(&id)
            .unwrap()
            .into_iter()
            .find(|generation| generation.state == "failed")
            .expect("failed apply retains its diagnostic receipt");
        assert!(
            !failed.path.exists(),
            "the normal failed-apply path retires its checkout"
        );
        failed
    };
    // A successful apply prunes the failed generation. A restart alone must
    // leave the last failed update visible, including after relocation.
    let superseded = (!last_apply_failed).then(fail_apply);
    write_owned(world.old.join("version.txt"), "two\n");
    git(&world.old, &["add", "version.txt"]);
    git(&world.old, &["commit", "-qm", "version two"]);
    let second = deployments
        .apply(world.old.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    assert_eq!(second.deployment_id, id);
    wait_history(&data.join("history"), "one\ntwo\n");
    if let Some(superseded) = superseded {
        assert!(store.generation(&id, superseded.number).unwrap().is_none());
    }
    let failed = last_apply_failed.then(fail_apply);
    let stopped = deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    assert_eq!(stopped.state, "stopped");
    let before = store.get(&id).unwrap().unwrap();
    let current = before.current_generation.unwrap();
    let previous = before.previous_generation.unwrap();
    let current_before = store.generation(&id, current).unwrap().unwrap();
    let previous_before = store.generation(&id, previous).unwrap().unwrap();
    for retained in [&current_before, &previous_before] {
        let hidden = retained.path.with_extension("fixture-hidden");
        std::fs::rename(&retained.path, &hidden).unwrap();
        let missing = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        std::fs::rename(&hidden, &retained.path).unwrap();
        assert!(
            missing.is_err(),
            "missing current or rollback data must remain protected"
        );
    }
    if let Some(failed) = &failed {
        world
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE components SET generation=$1 WHERE deployment_id=$2 AND name='worker'",
                    (failed.number, &id),
                )?;
                Ok(())
            })
            .unwrap();
        let referenced = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        world
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE components SET generation=$1 WHERE deployment_id=$2 AND name='worker'",
                    (current, &id),
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            referenced.is_err(),
            "a component reference keeps even a failed generation required"
        );
        std::fs::create_dir(&failed.path).unwrap();
        own(&failed.path);
        write_owned(failed.path.join("valuable"), "unreviewed retained data\n");
        let existing = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        std::fs::remove_file(failed.path.join("valuable")).unwrap();
        std::fs::remove_dir(&failed.path).unwrap();
        assert!(
            existing.is_err(),
            "an extant failed-generation directory cannot be ignored"
        );
    }
    world.database.transaction(|connection| {connection.execute("INSERT INTO users(user_id,email,created_at,created_by) VALUES('fixture-viewer','fixture@example.invalid','t','fixture')",[])?;connection.execute("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('fixture-viewer', $1,'viewer','t','fixture')",[&id])?;Ok(())}).unwrap();
    let draft = declaration.replace(
        "cat version.txt",
        "printf draft > $DATA_ROOT/never-applied; cat version.txt",
    );
    if unapplied_draft {
        write_owned(world.old.join(".devcoordinator.toml"), &draft);
    }
    let prepared = world.prepare();
    if legacy_context {
        // Simulate the pending receipt before unit inventories were recorded.
        world
            .database
            .transaction(|connection| {
                let updated = connection.execute(
                    "UPDATE repository_relocations
                        SET native_json=(native_json - 'allow_unbound_failed_process')
                            #- '{deployment_inputs,unit_prefix}'
                      WHERE relocation_id=$1 AND state='prepared'
                        AND native_json->'deployment_inputs'->>'unit_prefix' IS NOT NULL",
                    [&prepared.relocation_id],
                )?;
                assert_eq!(updated, 1);
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(prepared.pending_deployments, vec![id.clone()]);
    assert_eq!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .unwrap()
            .pending_deployments,
        vec![id.clone()]
    );
    if copied {
        assert!(
            Command::new("/usr/bin/cp")
                .args(["-a", "--"])
                .arg(&world.old)
                .arg(&world.new)
                .status()
                .unwrap()
                .success()
        );
    } else {
        std::fs::rename(&world.old, &world.new).unwrap();
    }
    git(&world.new, &["worktree", "repair"]);
    if legacy_context {
        let mut changed = world.registry.clone();
        changed.deployment_inputs.as_mut().unwrap().secrets = world.new.join("other-secrets");
        let error = changed
            .relocate_verify(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(
            error
                .message
                .contains("saved deployment input context changed")
        );
    }
    let verified = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(verified.state, "verified");
    assert_eq!(verified.pending_deployments, vec![id.clone()]);
    assert_eq!(
        world.old.exists(),
        copied,
        "copy verification retains the complete original"
    );
    let committed = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert!(committed.pending_deployments.is_empty());
    if let Some(failed) = failed {
        assert_eq!(
            store.generation(&id, failed.number).unwrap().unwrap(),
            failed,
            "relocation preserves the failed diagnostic receipt"
        );
    }
    let after = store.get(&id).unwrap().unwrap();
    assert_eq!(
        (
            after.current_generation,
            after.previous_generation,
            after.spec_fingerprint.clone()
        ),
        (
            before.current_generation,
            before.previous_generation,
            before.spec_fingerprint
        )
    );
    assert_eq!(
        store.generation(&id, current).unwrap().unwrap(),
        current_before
    );
    assert_eq!(
        store.generation(&id, previous).unwrap().unwrap(),
        previous_before
    );
    assert_eq!(
        world.preview(&world.new).unwrap(),
        (
            world.registered.repository_id.clone(),
            world.registered.worktree_id.clone()
        )
    );
    assert!(!world.old.exists());
    assert_eq!(
        std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
    assert_eq!(world.database.read(|connection|connection.query_row("SELECT count(*) FROM grants WHERE deployment_id=$1 AND user_id='fixture-viewer'",[&id],|row|row.get::<_,u32>(0)).map_err(DatabaseError::from)).unwrap(),1);
    let restarted = deployments
        .control("start", None, None, Some(&id), None, &world.caller)
        .unwrap();
    assert_eq!(restarted.state, "running");
    wait_history(&data.join("history"), "one\ntwo\ntwo\n");
    let status = deployments
        .status(None, None, Some(&id), &world.caller)
        .unwrap();
    let readiness = status.readiness.as_ref().unwrap();
    assert_eq!(readiness.pending_apply, Some(unapplied_draft));
    assert_eq!(
        readiness
            .blockers
            .iter()
            .any(|b| b.code == ErrorCode::DeploymentApplyFailed),
        last_apply_failed
    );
    assert_eq!(readiness.ready, !last_apply_failed);
    if unapplied_draft {
        assert!(
            !data.join("never-applied").exists(),
            "normal restart must still use the saved applied recipe"
        );
    } else {
        assert_eq!(readiness.source_state, "current");
    }
    let rollback = deployments
        .rollback(None, None, Some(&id), &world.caller)
        .unwrap();
    assert_eq!(rollback.state, "running");
    wait_history(&data.join("history"), "one\ntwo\ntwo\none\n");
    assert_eq!(
        std::fs::read_to_string(previous_before.path.join("version.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(store.get(&id).unwrap().unwrap().deployment_id, id);
    assert_eq!(
        std::fs::read_to_string(world.new.join(".devcoordinator.toml")).unwrap(),
        if unapplied_draft { draft } else { declaration }
    );
}
