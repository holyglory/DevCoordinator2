use super::*;

pub(super) fn exercise_compose_route_recovery(
    deployments: &Deployments,
    docker: &MutationDocker,
    applied: &DeploymentStatus,
    caller: &Caller,
    worktree: &Path,
    host_tcp_ready: &AtomicBool,
) {
    let stack = &applied.components[0];
    let id = &applied.deployment_id;
    let events = Arc::new(Mutex::new(Vec::new()));
    deployments.set_event_sink(Arc::new({
        let events = events.clone();
        move |event| {
            events
                .lock()
                .unwrap()
                .push(serde_json::to_value(event).unwrap());
            Ok(())
        }
    }));
    let action_count = docker.actions.lock().unwrap().len();
    let status = || deployments.status(None, None, Some(id), caller).unwrap();
    let project = stack.binding.identity.as_deref().unwrap();
    let worker = ExactContainerId::parse("a".repeat(64)).unwrap();
    let owned = serde_json::json!({
        "Id": worker.as_str(),
        "Config": {"Labels": {
            "com.docker.compose.project": project,
            "com.docker.compose.service": "worker",
            "com.docker.compose.project.working_dir": worktree,
            "com.docker.compose.project.config_files": worktree.join("compose.yml"),
            "com.docker.compose.config-hash": "b".repeat(64)
        }}
    });
    let inspect = |info| {
        docker
            .inspections
            .lock()
            .unwrap()
            .insert(worker.to_string(), info);
    };
    docker.set_state(&worker, RuntimeState::Running);
    inspect(owned.clone());
    let no_start = || {
        let readiness = status().readiness.unwrap();
        assert!(!readiness.ready);
        assert!(
            readiness
                .next_actions
                .iter()
                .all(|action| action.operation.as_deref() != Some("deployment.start"))
        );
    };
    docker.compose_missing_port.store(true, Ordering::Release);
    deployments.reconcile_routes().unwrap();
    let withdrawn = status();
    assert_eq!(withdrawn.route_port, None);
    assert_eq!(withdrawn.state, "degraded");
    no_start();
    docker.compose_missing_port.store(false, Ordering::Release);
    deployments.reconcile_routes().unwrap();
    let current = status();
    assert_eq!(current.current_generation, applied.current_generation);
    assert_eq!(current.route_port, None);
    assert_eq!(current.components[0].state, "running");
    assert_eq!(current.components[0].health, "healthy");
    assert_eq!(
        current.components[0].last_error.as_deref(),
        Some("route_lease_conflict")
    );
    assert!(
        deployments.store.components(id).unwrap()[0]
            .last_error
            .is_none()
    );
    let readiness = current.readiness.unwrap();
    assert!(!readiness.ready);
    assert_eq!(readiness.source_state, "current");
    assert_eq!(
        readiness
            .blockers
            .iter()
            .map(|b| b.code)
            .collect::<Vec<_>>(),
        vec![ErrorCode::RouteLeaseConflict]
    );
    let action = &readiness.next_actions[0];
    assert_eq!(action.id, "restore-compose-route");
    assert_eq!(action.operation.as_deref(), Some("deployment.start"));
    assert_eq!(action.target.as_deref(), Some(id.as_str()));
    assert!(action.effect.contains("stack"));
    assert_eq!(docker.actions.lock().unwrap().len(), action_count);
    {
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "deployment.route_changed");
        assert_eq!(events[0]["component"], "stack");
        assert_eq!(
            events[0]["route_withdrawal_reason"],
            "port_ownership_unverified"
        );
        assert_eq!(
            serde_json::to_value(&readiness).unwrap()["route_withdrawal_reason"],
            events[0]["route_withdrawal_reason"]
        );
    }
    // Every failed guard must retain the withdrawn route.
    host_tcp_ready.store(false, Ordering::Release);
    no_start();
    host_tcp_ready.store(true, Ordering::Release);
    let env = worktree.join(".stack.env");
    let offline = worktree.join(".stack.offline");
    std::fs::rename(&env, &offline).unwrap();
    assert!(
        !deployments
            .preflight(None, None, Some(id), None, caller)
            .unwrap()
            .ready
    );
    no_start();
    std::fs::rename(offline, env).unwrap();
    let number = applied.current_generation.unwrap();
    deployments
        .store
        .set_generation_state(id, number, "previous")
        .unwrap();
    no_start();
    deployments
        .store
        .set_generation_state(id, number, "current")
        .unwrap();
    deployments
        .store
        .set_compose_service_desired(id, "stack", "worker", "stopped")
        .unwrap();
    no_start();
    deployments
        .store
        .set_compose_service_desired(id, "stack", "worker", "running")
        .unwrap();
    let change_binding = |identity: &str| {
        deployments
            .store
            .set_component_runtime(
                id,
                "stack",
                ComponentRuntimePatch {
                    binding_identity: Some(Some(identity.into())),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    change_binding("dc2-foreign-stack");
    no_start();
    for selection in ["stack", "stack/worker"] {
        let refusal = deployments
            .control("start", None, None, Some(id), Some(selection), caller)
            .unwrap_err();
        assert_eq!(refusal.code, ErrorCode::ConfigurationConflict);
    }
    change_binding(stack.binding.identity.as_deref().unwrap());
    {
        let _guard = deployments.acquire_busy(id).unwrap();
        no_start();
    }
    let declaration = worktree.join(".devcoordinator.toml");
    let source = std::fs::read_to_string(&declaration).unwrap();
    std::fs::write(&declaration, format!("{source}\ntimeout_seconds=65\n")).unwrap();
    assert_eq!(
        status().readiness.unwrap().source_state,
        "changed_since_apply"
    );
    no_start();
    std::fs::write(&declaration, "schema = [\n").unwrap();
    assert_eq!(status().readiness.unwrap().source_state, "unknown");
    no_start();
    std::fs::write(&declaration, &source).unwrap();
    assert_eq!(
        status().readiness.unwrap().next_actions[0].id,
        "restore-compose-route"
    );
    assert_eq!(docker.actions.lock().unwrap().len(), action_count);
    let repaired = deployments
        .control("start", None, None, Some(id), Some("stack"), caller)
        .unwrap();
    assert_eq!(repaired.current_generation, applied.current_generation);
    assert_eq!(repaired.route_port, applied.route_port);
    assert_eq!(repaired.components[0].lease_id, stack.lease_id);
    assert_eq!(repaired.components[0].restarts, stack.restarts);
    assert!(repaired.components[0].last_error.is_none());
    let ready = status().readiness.unwrap();
    assert!(ready.ready);
    assert!(ready.route_withdrawal_reason.is_none());
    assert_eq!(docker.actions.lock().unwrap().len(), action_count + 1);
    assert!(
        docker
            .actions
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .ends_with(":worker")
    );
    // A project and service name are insufficient proof after a restart.
    // Exercise both a running impostor and a stopped one, then let the
    // original container resume without replaying finite setup.
    let mut reboot = deployments.clone();
    reboot.startup_routes = Arc::new(Mutex::new(site_recovery::StartupRoutes::new(
        &deployments.database,
    )));
    let mut foreign = owned.clone();
    foreign["Config"]["Labels"]["devcoordinator2.deployment"] = serde_json::json!("another-site");
    inspect(foreign);
    reboot.reconcile_routes().unwrap();
    assert_eq!(status().route_port, None);
    no_start();
    docker.set_state(&worker, RuntimeState::Stopped);
    reboot.reconcile_routes().unwrap();
    assert_eq!(status().route_port, None);
    let mut moved = owned.clone();
    moved["Config"]["Labels"]["com.docker.compose.project.working_dir"] =
        serde_json::json!(worktree.join("another-site"));
    inspect(moved);
    docker.set_state(&worker, RuntimeState::Running);
    reboot.reconcile_routes().unwrap();
    assert_eq!(status().route_port, None);
    no_start();
    assert_eq!(docker.actions.lock().unwrap().len(), action_count + 1);
    inspect(owned);
    docker.set_state(&worker, RuntimeState::Stopped);
    reboot.reconcile_routes().unwrap();
    assert_eq!(status().route_port, None);
    reboot.reconcile_routes().unwrap();
    let resumed = status();
    assert_eq!(resumed.route_port, applied.route_port);
    assert_eq!(resumed.current_generation, applied.current_generation);
    assert_eq!(resumed.components[0].lease_id, stack.lease_id);
    assert_eq!(
        resumed.components[0].completed_services,
        stack.completed_services
    );
    assert_eq!(
        &docker.actions.lock().unwrap()[action_count + 1..],
        &[format!("start:{worker}")]
    );
    // Lease IDs are immutable. Releasing one and allocating the same port
    // again must require a full apply even if the serving runtime is healthy.
    host_tcp_ready.store(false, Ordering::Release);
    deployments.reconcile_routes().unwrap();
    host_tcp_ready.store(true, Ordering::Release);
    assert_eq!(
        status().readiness.unwrap().next_actions[0].id,
        "restore-compose-route"
    );
    crate::ports::release(&deployments.database, id, Some(0), Some("stack")).unwrap();
    no_start();
    let port = crate::ports::lease_with_availability(
        &deployments.database,
        deployments.config.port_range,
        id,
        "stack",
        0,
        "replacement",
        &FixturePorts,
    )
    .unwrap();
    assert_eq!(Some(port), stack.port);
    let replaced = status();
    assert_ne!(replaced.components[0].lease_id, stack.lease_id);
    assert_eq!(
        replaced.readiness.unwrap().next_actions[0].id,
        "repair-route"
    );
    let reapplied = deployments.apply(None, None, Some(id), caller).unwrap();
    assert_ne!(reapplied.current_generation, applied.current_generation);
    assert!(reapplied.readiness.unwrap().ready);

    // Even a healthy current generation cannot offer a component operation
    // when the declaration requires control of the entire deployment.
    std::fs::write(
        &declaration,
        format!("{source}\nindependent_control=false\n"),
    )
    .unwrap();
    deployments.apply(None, None, Some(id), caller).unwrap();
    host_tcp_ready.store(false, Ordering::Release);
    deployments.reconcile_routes().unwrap();
    host_tcp_ready.store(true, Ordering::Release);
    assert_eq!(status().readiness.unwrap().source_state, "current");
    no_start();
    let refusal = deployments
        .control("start", None, None, Some(id), Some("stack"), caller)
        .unwrap_err();
    assert_eq!(refusal.code, ErrorCode::DeploymentActionFailed);
    std::fs::write(&declaration, source).unwrap();
    deployments.apply(None, None, Some(id), caller).unwrap();
}

#[test]
fn legacy_explicit_origin_upgrade_preserves_status_rollback_and_native_source_identity() {
    use crate::persistence::{Error as PersistenceError, Persistence, schema::MIGRATIONS};
    use sha2::{Digest, Sha256};

    let uid = rustix::process::getuid().as_raw();
    let gid = rustix::process::getgid().as_raw();
    assert_ne!(uid, 0, "legacy Git fixtures require a non-root caller");
    let world = World::new();
    let git = |path: &Path, args: &[&str]| {
        let output = std::process::Command::new("/usr/bin/git")
            .arg("-C")
            .arg(path)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    std::fs::remove_file(world.worktree.join(".git")).unwrap();
    git(&world.worktree, &["init", "--quiet"]);
    let declaration = "schema=2\n[deployment.web]\nsource='worktree'\ncomponents=['smtp']\n[deployment.web.component.smtp]\ntype='external'\ntcp='127.0.0.1:25'\n";
    std::fs::write(world.worktree.join(".devcoordinator.toml"), declaration).unwrap();
    std::fs::write(world.worktree.join(".gitignore"), ".devcoordinator/\n").unwrap();
    git(
        &world.worktree,
        &["add", ".devcoordinator.toml", ".gitignore"],
    );
    git(
        &world.worktree,
        &["commit", "--quiet", "-m", "Legacy source"],
    );
    let linked = world._temporary.path().join("legacy-candidate");
    git(
        &world.worktree,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    let root = world.worktree.canonicalize().unwrap();
    let linked = linked.canonicalize().unwrap();
    // These are exactly the schema-35 producer's IDs, not a new registration.
    let repository_id = crate::ids::repository_id(&root).unwrap();
    let declared_worktree = crate::ids::worktree_id(&root).unwrap();
    let origin = GenerationSourceOrigin {
        worktree_id: crate::ids::worktree_id(&linked).unwrap(),
        path: linked.clone(),
    };
    let deployment_id = DeploymentStore::deployment_id(&declared_worktree, "web", "worktree");
    let config = (*world.deployments.config).clone();
    let files = DeploymentFiles::new(config.deployments_dir(), config.secrets_dir());
    files.ensure_layout(&deployment_id, uid, gid).unwrap();
    let retained_one = files.generation_path(&deployment_id, 1).unwrap();
    let retained_two = files.generation_path(&deployment_id, 2).unwrap();
    let head = git(&root, &["rev-parse", "HEAD"]);
    for retained in [&retained_one, &retained_two] {
        crate::deployment_git::GitCli
            .add_detached_worktree(&root, retained, &head, uid, gid)
            .unwrap();
    }
    let snapshot = crate::deployment_git::GitCli
        .snapshot(&linked, uid, gid)
        .unwrap();
    let specification = load_deployment_spec(&linked, "web").unwrap();
    let canonical = specification.canonical("worktree");
    let fingerprint = DeploymentStore::fingerprint(&serde_json::json!({
        "spec":canonical,"commit":snapshot.commit,"dirty":snapshot.dirty,"source_digest":snapshot.source_digest
    }));

    let legacy_fixture = crate::persistence::fixture::FixtureDatabase::for_path(
        &world._temporary.path().join("legacy-origin-authority"),
    )
    .unwrap();
    let persistence = Persistence::connect(&legacy_fixture.config).unwrap();
    persistence.maintenance_transaction::<_, PersistenceError, _>(|connection| {
        connection.execute_batch("CREATE TABLE dc2_schema_migrations(version BIGINT PRIMARY KEY,name TEXT NOT NULL,sha256 TEXT NOT NULL,applied_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp())")?;
        for (version, name, sql) in MIGRATIONS.iter().filter(|(version, _, _)| *version <= 16) {
            connection.execute_batch(sql)?;
            let checksum = Sha256::digest(sql.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            connection.execute("INSERT INTO dc2_schema_migrations(version,name,sha256) VALUES($1,$2,$3)", crate::database::params![version, name, checksum])?;
        }
        Ok(())
    }).unwrap();
    let legacy = Database::connect_existing(&legacy_fixture.config).unwrap();
    legacy.transaction(|connection| {
        connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,$2,'Legacy','2026-09-04T00:00:00Z',$3,'2026-09-04T00:00:00Z')", crate::database::params![repository_id, root.to_string_lossy().into_owned(), uid])?;
        connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,$2,$3,'2026-09-04T00:00:00Z','2026-09-04T00:00:00Z')", crate::database::params![declared_worktree, repository_id, root.to_string_lossy().into_owned()])?;
        Ok(())
    }).unwrap();
    let legacy_store = DeploymentStore::new(legacy.clone());
    legacy_store
        .upsert_with_fingerprint(
            &deployment_id,
            &RegisteredDeploymentTarget {
                repository_id: repository_id.clone(),
                worktree_id: declared_worktree.clone(),
            },
            &specification,
            "worktree",
            &fingerprint,
            None,
            "running",
            uid,
            "fixture",
            None,
            None,
        )
        .unwrap();
    legacy_store
        .add_generation(
            &deployment_id,
            1,
            Some(&head),
            false,
            &retained_one,
            &fingerprint,
        )
        .unwrap();
    legacy_store
        .add_generation_with_origin(
            &deployment_id,
            2,
            Some(&head),
            false,
            &retained_two,
            &fingerprint,
            Some(&origin),
        )
        .unwrap();
    legacy_store
        .set_component_runtime(
            &deployment_id,
            "smtp",
            ComponentRuntimePatch {
                state: Some("running".into()),
                health: Some("healthy".into()),
                generation: Some(Some(2)),
                ..Default::default()
            },
        )
        .unwrap();
    legacy.transaction(|connection| {
        connection.execute("UPDATE deployments SET current_generation=2,previous_generation=1 WHERE deployment_id=$1", [&deployment_id])?;
        connection.execute("UPDATE generations SET state=CASE WHEN number=1 THEN 'previous' ELSE 'current' END WHERE deployment_id=$1", [&deployment_id])?;
        assert_eq!(connection.query_row("SELECT count(*) FROM worktrees WHERE worktree_id=$1", [&origin.worktree_id], |row| row.get::<_, i64>(0))?, 0);
        assert_eq!(connection.query_row("SELECT value FROM meta WHERE key='schema_version'", [], |row| row.get::<_, String>(0))?, "35");
        Ok(())
    }).unwrap();
    let before = legacy_store.generation(&deployment_id, 2).unwrap().unwrap();

    let upgraded = Database::connect(&legacy_fixture.config).unwrap();
    let registry = Registry::new(upgraded.clone());
    let pin_counts = || {
        upgraded
            .read(|connection| {
                Ok([
                    connection.query_row(
                        "SELECT count(*) FROM repository_native_identities WHERE repository_id=$1",
                        [&repository_id],
                        |row| row.get::<_, i64>(0),
                    )?,
                    connection.query_row(
                        "SELECT count(*) FROM worktree_native_identities WHERE worktree_id=$1",
                        [&origin.worktree_id],
                        |row| row.get::<_, i64>(0),
                    )?,
                ])
            })
            .unwrap()
    };
    assert_eq!(
        pin_counts(),
        [0, 0],
        "SQL migration never claims a physical source observation"
    );
    upgraded.read(|connection| {
        let restored = connection.query_row("SELECT repository_id,worktree_path,registered_at,last_seen_at FROM worktrees WHERE worktree_id=$1", [&origin.worktree_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?)))?;
        assert_eq!(restored, (repository_id.clone(), linked.to_string_lossy().into_owned(), before.created_at.clone(), before.created_at.clone()));
        Ok(())
    }).unwrap();
    let saved = world._temporary.path().join("saved-legacy-origin");
    std::fs::rename(&linked, &saved).unwrap();
    std::fs::create_dir(&linked).unwrap();
    git(&linked, &["init", "--quiet"]);
    std::fs::write(linked.join(".devcoordinator.toml"), declaration).unwrap();
    git(&linked, &["add", ".devcoordinator.toml"]);
    git(&linked, &["commit", "--quiet", "-m", "Foreign source"]);
    assert!(
        crate::deployment_origin::resolve(&registry, &origin, &repository_id, uid, gid).is_err(),
        "a backfilled locator cannot adopt foreign Git before its first native pin"
    );
    assert_eq!(pin_counts(), [0, 0]);
    let foreign = world._temporary.path().join("foreign-legacy-source");
    std::fs::rename(&linked, &foreign).unwrap();
    std::fs::rename(&saved, &linked).unwrap();
    let foreign_registration = registry.register(&foreign, uid, gid).unwrap();
    let foreign_origin = GenerationSourceOrigin {
        worktree_id: foreign_registration.worktree_id,
        path: foreign,
    };
    assert!(
        crate::deployment_origin::resolve(&registry, &foreign_origin, &repository_id, uid, gid)
            .is_err(),
        "a newly registered foreign source never substitutes for the recorded legacy origin"
    );
    assert_eq!(pin_counts(), [0, 0]);
    assert_eq!(
        crate::deployment_origin::resolve(&registry, &origin, &repository_id, uid, gid).unwrap(),
        linked
    );
    assert_eq!(
        pin_counts(),
        [0, 0],
        "a verified legacy origin remains unpinned during observation"
    );

    let deployments = Deployments::with_runtime_adapters(
        config.clone(),
        upgraded.clone(),
        registry,
        Arc::new(MutationDocker::new()),
        Arc::new(FakeSystemd),
        Arc::new(ReadyNetwork),
        Arc::new(crate::deployment_git::GitCli),
        Arc::new(FixtureHealth),
        files,
        Arc::new(FixturePorts),
        Arc::new(HostClock),
    );
    let caller = Caller {
        uid,
        gid,
        ..World::caller()
    };
    let status = {
        let holds = [
            crate::request_responsiveness_tests::HeldLane::new(
                upgraded.clone(),
                crate::persistence::Lane::Write,
            ),
            crate::request_responsiveness_tests::HeldLane::new(
                upgraded.clone(),
                crate::persistence::Lane::Maintenance,
            ),
        ];
        let began = Instant::now();
        let status = deployments.status(None, None, Some(&deployment_id), &caller);
        let elapsed = began.elapsed();
        drop(holds);
        assert!(
            elapsed < Duration::from_secs(1),
            "legacy deployment status waited for a writer: {elapsed:?}"
        );
        status.unwrap()
    };
    assert_eq!(
        pin_counts(),
        [0, 0],
        "deployment status does not pin a legacy source"
    );
    assert_eq!(status.current_generation, Some(2));
    assert_eq!(status.readiness.unwrap().source_state, "current");
    assert_eq!(
        deployments
            .store
            .generation(&deployment_id, 2)
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(
        deployments
            .store
            .generation_origin(&deployment_id, 2)
            .unwrap(),
        Some(origin.clone())
    );
    let started = deployments
        .control("start", None, None, Some(&deployment_id), None, &caller)
        .unwrap();
    assert_eq!(started.current_generation, Some(2));
    assert_eq!(
        pin_counts(),
        [1, 1],
        "execution admission performs the first native pin"
    );
    let rolled_back = deployments
        .rollback(None, None, Some(&deployment_id), &caller)
        .unwrap();
    assert_eq!(rolled_back.deployment_id, deployment_id);
    assert_eq!(rolled_back.current_generation, Some(3));
    assert_eq!(
        deployments
            .store
            .generation(&deployment_id, 3)
            .unwrap()
            .unwrap()
            .path,
        retained_one
    );
    assert_eq!(
        deployments
            .store
            .generation_origin(&deployment_id, 2)
            .unwrap(),
        Some(origin)
    );
    let retained = deployments
        .store
        .generation(&deployment_id, 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            retained.commit_hash,
            retained.dirty,
            retained.path,
            retained.fingerprint,
            retained.created_at
        ),
        (
            before.commit_hash,
            before.dirty,
            before.path,
            before.fingerprint,
            before.created_at
        )
    );
}

#[path = "wait.rs"]
mod wait;

fn linked_candidate(fixture: &RouteWorld) -> PathBuf {
    for args in [
        vec!["add", ".devcoordinator.toml"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Fixture source",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&fixture.world.worktree)
                .status()
                .unwrap()
                .success()
        );
    }
    let linked = fixture.world._temporary.path().join("linked-candidate");
    assert!(
        std::process::Command::new("git")
            .args(["worktree", "add", "--quiet", "--detach"])
            .arg(&linked)
            .current_dir(&fixture.world.worktree)
            .status()
            .unwrap()
            .success()
    );
    fixture.git.snapshots.lock().unwrap().insert(
        linked.clone(),
        crate::deployment_git::GitSnapshot {
            commit: Some("b".repeat(40)),
            dirty: false,
            source_digest: "b".repeat(64),
        },
    );
    linked
}

#[test]
fn explicit_linked_candidate_cannot_redirect_process_data_to_a_detached_checkout() {
    let fixture = RouteWorld::new("worktree");
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let stateless = std::fs::read_to_string(&declaration).unwrap();
    let stateful = format!("{stateless}persistent_paths=['catalog']\n");
    std::fs::write(&declaration, &stateful).unwrap();
    let linked = linked_candidate(&fixture);
    let catalog = fixture.world.worktree.join("catalog");
    std::fs::create_dir(&catalog).unwrap();
    std::fs::write(catalog.join("releases"), "13").unwrap();
    assert!(!linked.join("catalog").exists());
    fixture.change();
    let first = fixture.apply().unwrap();
    let id = first.deployment_id.as_str();
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: linked.to_string_lossy().into_owned(),
        commit: "b".repeat(40),
    };
    let before = fixture.route();
    let actions = fixture.systemd.actions.lock().unwrap().clone();
    let checkouts = fixture.git.actions.lock().unwrap().clone();
    assert!(
        fixture
            .deployments
            .preflight(None, None, Some(id), None, &fixture.caller)
            .unwrap()
            .ready
    );
    // Neither the candidate nor a subsequent edit of the worktree can erase
    // the persisted declaration of the service that still owns the catalog.
    for candidate_declaration in [&stateful, &stateless] {
        std::fs::write(&declaration, &stateless).unwrap();
        std::fs::write(linked.join(".devcoordinator.toml"), candidate_declaration).unwrap();
        let preflight = fixture
            .deployments
            .preflight(None, None, Some(id), Some(&candidate), &fixture.caller)
            .unwrap();
        let applied = fixture.deployments.apply_with_candidate(
            None,
            None,
            Some(id),
            Some(&candidate),
            &fixture.caller,
        );
        assert!(!preflight.ready, "stateful preflight allowed promotion");
        assert_eq!(preflight.blockers.len(), 1);
        let blocker = &preflight.blockers[0];
        assert_eq!(blocker.component, "api");
        assert_eq!(blocker.code, ErrorCode::ConfigurationConflict);
        assert!(blocker.message.contains("persistent_paths"));
        assert!(blocker.message.contains("detached checkout"));
        assert!(blocker.message.contains("original worktree"));
        assert_eq!(applied.unwrap_err().code, blocker.code);
        assert_eq!(*fixture.systemd.actions.lock().unwrap(), actions);
        assert_eq!(*fixture.git.actions.lock().unwrap(), checkouts);
        assert_eq!(fixture.route(), before);
        assert_eq!(
            fixture.status(id).current_generation,
            first.current_generation
        );
        assert_eq!(
            std::fs::read_to_string(catalog.join("releases")).unwrap(),
            "13"
        );
    }
    std::fs::write(&declaration, stateful).unwrap();
    assert!(fixture.apply().unwrap().readiness.unwrap().ready);
}

#[test]
fn explicit_linked_candidate_status_tracks_its_origin_by_deployment_id() {
    let fixture = RouteWorld::new("checkout");
    let linked = linked_candidate(&fixture);
    let first = fixture.apply().unwrap();
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: linked.to_string_lossy().into_owned(),
        commit: "b".repeat(40),
    };
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read(&declaration).unwrap();
    std::fs::write(&declaration, "schema = [\n").unwrap();
    let preflight = fixture.deployments.preflight(
        None,
        None,
        Some(&first.deployment_id),
        Some(&candidate),
        &fixture.caller,
    );
    let applied = fixture.deployments.apply_with_candidate(
        None,
        None,
        Some(&first.deployment_id),
        Some(&candidate),
        &fixture.caller,
    );
    std::fs::write(&declaration, &original).unwrap();
    eprintln!(
        "malformed original declaration: candidate preflight={:?}, apply={:?}",
        preflight
            .as_ref()
            .map(|result| result.ready)
            .map_err(|error| error.code),
        applied
            .as_ref()
            .map(|result| result.current_generation)
            .map_err(|error| error.code)
    );
    assert!(
        preflight.as_ref().is_ok_and(|result| result.ready),
        "clean candidate preflight must read its own declaration"
    );
    let applied = applied.expect("clean candidate apply must read its own declaration");
    assert!(applied.readiness.unwrap().ready);
    assert!(
        fixture
            .status(&first.deployment_id)
            .readiness
            .unwrap()
            .ready,
        "status by ID must compare the selected candidate origin, not the older declared checkout"
    );
    let id = &first.deployment_id;
    let stored = fixture.deployments.store.get(id).unwrap().unwrap();
    let origin = fixture
        .deployments
        .store
        .generation_origin(id, 2)
        .unwrap()
        .unwrap();
    assert_eq!(origin.path, linked);
    assert_ne!(stored.worktree_id, origin.worktree_id);
    let check_context = |expected: Option<&str>| {
        let current = fixture.reopen();
        let listed = current
            .list(DeploymentListParams { path: None }, &fixture.caller)
            .unwrap();
        let row = listed
            .deployments
            .iter()
            .find(|row| row.deployment_id == *id)
            .unwrap();
        let status = current
            .status(None, None, Some(id), &fixture.caller)
            .unwrap();
        for result in [
            serde_json::to_value(row).unwrap(),
            serde_json::to_value(status).unwrap(),
        ] {
            assert_eq!(result["worktree_id"], stored.worktree_id);
            assert_eq!(result["generation_source_worktree_id"].as_str(), expected);
        }
    };
    check_context(Some(&origin.worktree_id));
    assert!(
        fixture
            .reopen()
            .status(None, None, Some(id), &fixture.caller)
            .unwrap()
            .readiness
            .unwrap()
            .ready
    );
    assert!(
        fixture
            .deployments
            .status(
                Some(fixture.world.worktree.to_str().unwrap()),
                Some("web"),
                None,
                &fixture.caller
            )
            .unwrap()
            .readiness
            .unwrap()
            .ready
    );
    fixture.git.snapshot.lock().unwrap().dirty = true;
    assert!(
        fixture.status(id).readiness.unwrap().ready,
        "edits to the declared checkout must not rebind a candidate"
    );
    fixture
        .git
        .snapshots
        .lock()
        .unwrap()
        .get_mut(&linked)
        .unwrap()
        .dirty = true;
    assert_eq!(
        fixture.status(id).readiness.unwrap().pending_apply,
        Some(true)
    );
    assert!(
        fixture
            .deployments
            .apply_with_candidate(None, None, Some(id), Some(&candidate), &fixture.caller)
            .is_err()
    );
    assert_eq!(fixture.status(id).current_generation, Some(2));
    fixture
        .git
        .snapshots
        .lock()
        .unwrap()
        .get_mut(&linked)
        .unwrap()
        .dirty = false;
    let missing = linked.with_extension("temporarily-moved");
    std::fs::rename(&linked, &missing).unwrap();
    let unavailable = fixture.status(id).readiness.unwrap();
    assert!(!unavailable.ready);
    assert_eq!(unavailable.source_state, "unknown");
    assert!(!unavailable.blockers.is_empty());
    std::fs::rename(&missing, &linked).unwrap();
    fixture.git.snapshot.lock().unwrap().dirty = false;
    let ordinary = fixture
        .deployments
        .apply(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert_eq!(ordinary.current_generation, Some(3));
    check_context(None);
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, 3)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fixture.deployments.store.generation_origin(id, 2).unwrap(),
        Some(origin)
    );
    fixture.git.snapshot.lock().unwrap().dirty = true;
    assert_eq!(
        fixture.status(id).readiness.unwrap().pending_apply,
        Some(true)
    );
}

#[test]
fn explicit_worktree_candidate_keeps_identity_and_tracks_its_origin() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    fixture.change();
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: fixture.world.worktree.to_string_lossy().into_owned(),
        commit: "b".repeat(40),
    };
    let preflight = fixture
        .deployments
        .preflight(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert!(preflight.ready);
    fixture.git.snapshot.lock().unwrap().dirty = true;
    let blocked = fixture
        .deployments
        .preflight(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert!(!blocked.ready);
    assert!(
        blocked
            .blockers
            .iter()
            .any(|blocker| blocker.message.contains("candidate source"))
    );
    fixture.git.snapshot.lock().unwrap().dirty = false;
    let applied = fixture
        .deployments
        .apply_with_candidate(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert_eq!(applied.deployment_id, first.deployment_id);
    assert_eq!(applied.current_generation, Some(2));
    assert!(applied.readiness.unwrap().ready);
    let retained = fixture
        .deployments
        .store
        .generation(&first.deployment_id, 2)
        .unwrap()
        .unwrap();
    assert_eq!(
        retained.path,
        fixture
            .deployments
            .files
            .generation_path(&first.deployment_id, 2)
            .unwrap(),
        "explicit worktree candidate must run from its retained generation"
    );
    let origin = fixture
        .deployments
        .store
        .generation_origin(&first.deployment_id, 2)
        .unwrap()
        .unwrap();
    assert_eq!(origin.path, fixture.world.worktree);
    assert!(
        fixture
            .status(&first.deployment_id)
            .readiness
            .unwrap()
            .ready
    );
    assert_eq!(
        applied.previous_generation, None,
        "mutable original source is not a frozen rollback target"
    );
    let id = first.deployment_id.clone();
    let legacy_path = fixture.world.worktree.to_string_lossy().into_owned();
    fixture
        .world
        .database
        .transaction(move |db| {
            db.execute(
                "UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=2",
                crate::database::params![legacy_path, id],
            )?;
            Ok(())
        })
        .unwrap();
    let upgraded = fixture
        .deployments
        .apply_with_candidate(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert_eq!(
        upgraded.current_generation,
        Some(3),
        "legacy mutable candidate must be frozen even when its source is unchanged"
    );
    assert_ne!(upgraded.unchanged, Some(true));
    let frozen = fixture
        .deployments
        .store
        .generation(&first.deployment_id, 3)
        .unwrap()
        .unwrap()
        .path;
    let mutable = fixture.apply().unwrap();
    assert_eq!(mutable.previous_generation, Some(3));
    assert_eq!(
        fixture
            .deployments
            .store
            .generation(&first.deployment_id, 4)
            .unwrap()
            .unwrap()
            .path,
        fixture.world.worktree,
        "ordinary worktree apply must keep developer editing semantics"
    );
    let restored = fixture
        .deployments
        .rollback(None, None, Some(&first.deployment_id), &fixture.caller)
        .unwrap();
    assert_eq!(restored.rolled_back_to, Some(3));
    assert_eq!(
        fixture
            .deployments
            .store
            .generation(&first.deployment_id, 5)
            .unwrap()
            .unwrap()
            .path,
        frozen,
        "rollback must keep the exact frozen source"
    );
    assert!(fixture.world.worktree.is_dir());

    // The source mode remains "worktree" even for this frozen candidate.
    // Recovery must not execute a mutable origin in place of its saved path.
    let set_path = |path: &Path| {
        fixture
            .world
            .database
            .transaction(|db| {
                db.execute(
                    "UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=5",
                    [path.to_str().unwrap(), &first.deployment_id],
                )?;
                Ok(())
            })
            .unwrap();
    };
    let unit = restored.components[0].binding.identity.as_ref().unwrap();
    fixture.systemd.states.lock().unwrap().remove(unit);
    fixture.systemd.actions.lock().unwrap().clear();
    set_path(&origin.path);
    let reboot = fixture.reopen();
    reboot.reconcile_routes().unwrap();
    assert!(fixture.systemd.actions.lock().unwrap().is_empty());
    assert_eq!(fixture.status(&first.deployment_id).route_port, None);
    set_path(&frozen);
    reboot.reconcile_routes().unwrap();
    let resumed = fixture.status(&first.deployment_id);
    assert_eq!(resumed.current_generation, restored.current_generation);
    assert_eq!(resumed.previous_generation, restored.previous_generation);
    assert_eq!(resumed.route_port, restored.route_port);
    assert_eq!(
        *fixture.systemd.actions.lock().unwrap(),
        [format!("start:{unit}")]
    );

    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read(&declaration).unwrap();
    let mut failures = Vec::new();
    for (state, bytes) in [("malformed", Some("schema = [\n")), ("removed", None)] {
        if let Some(bytes) = bytes {
            std::fs::write(&declaration, bytes).unwrap();
        } else {
            std::fs::remove_file(&declaration).unwrap();
        }
        for action in ["stop", "start", "restart"] {
            match fixture.deployments.control(
                action,
                None,
                None,
                Some(&first.deployment_id),
                None,
                &fixture.caller,
            ) {
                Ok(status) => {
                    assert_eq!(status.current_generation, restored.current_generation);
                    if action != "stop" {
                        assert_eq!(status.route_port, restored.route_port);
                    }
                }
                Err(error) => {
                    failures.push(format!("{action} with {state} declaration: {}", error.code))
                }
            }
        }
        assert_eq!(
            fixture
                .deployments
                .store
                .generation(&first.deployment_id, 5)
                .unwrap()
                .unwrap()
                .path,
            frozen
        );
        std::fs::write(&declaration, &original).unwrap();
    }
    assert!(
        failures.is_empty(),
        "saved runtime controls depend on mutable source: {failures:?}"
    );
}

#[test]
fn historical_process_logs_never_substitute_another_generation() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let legacy = fixture
        .deployments
        .files
        .log_path(&first.deployment_id, "api")
        .unwrap();
    std::fs::write(legacy, "unrelated legacy startup\n").unwrap();
    let logs = fixture
        .deployments
        .logs(
            DeploymentLogsParams {
                attempt: None,
                deployment_id: Some(first.deployment_id.clone()),
                path: None,
                name: None,
                component: "api".into(),
                generation: Some(99),
                tail_lines: 10,
            },
            &fixture.caller,
        )
        .unwrap();
    assert!(
        logs.tail.is_empty(),
        "historical log substituted legacy output"
    );
    let path = fixture
        .deployments
        .files
        .reserve_process_log(
            &first.deployment_id,
            "removed",
            7,
            fixture.caller.uid,
            fixture.caller.gid,
        )
        .unwrap();
    std::fs::write(path, "removed component startup\n").unwrap();
    let retained = fixture
        .deployments
        .logs(
            DeploymentLogsParams {
                deployment_id: Some(first.deployment_id.clone()),
                path: None,
                name: None,
                component: "removed".into(),
                generation: Some(7),
                attempt: None,
                tail_lines: 10,
            },
            &fixture.caller,
        )
        .unwrap();
    assert_eq!(retained.tail, "removed component startup");
    assert_eq!(retained.process_log.unwrap().generation, Some(7));
    let invalid = fixture
        .deployments
        .logs(
            DeploymentLogsParams {
                deployment_id: Some(first.deployment_id.clone()),
                path: None,
                name: None,
                component: "api".into(),
                generation: None,
                attempt: Some(1),
                tail_lines: 10,
            },
            &fixture.caller,
        )
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::ParamsInvalid);

    // The two address forms share a retained log. Only the log read is being
    // tested; repository registration must not wait for a domain writer.
    let held = crate::request_responsiveness_tests::HeldLane::new(
        fixture.world.database.clone(),
        crate::database::Lane::Write,
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut observations = Vec::new();
    std::thread::scope(|scope| {
        for by_id in [true, false] {
            let sender = sender.clone();
            let deployments = fixture.deployments.clone();
            let caller = fixture.caller.clone();
            let params = DeploymentLogsParams {
                deployment_id: by_id.then(|| first.deployment_id.clone()),
                path: (!by_id).then(|| fixture.world.worktree.to_string_lossy().into_owned()),
                name: (!by_id).then(|| "web".into()),
                component: "removed".into(),
                generation: Some(7),
                attempt: None,
                tail_lines: 10,
            };
            scope.spawn(move || {
                let began = Instant::now();
                let result = deployments.logs(params, &caller);
                sender.send((by_id, began.elapsed(), result)).unwrap();
            });
        }
        for _ in 0..2 {
            if let Ok(result) = receiver.recv_timeout(Duration::from_secs(1)) {
                observations.push(result);
            }
        }
        // Always release the fixture's writers and join accepted reads before
        // asserting, including the intentionally failing baseline.
        drop(held);
    });
    observations.extend(receiver.try_iter());
    let mut failures = Vec::new();
    for (by_id, elapsed, result) in observations {
        match result {
            Ok(logs) => {
                assert_eq!(logs.tail, "removed component startup");
                if elapsed >= Duration::from_secs(1) {
                    failures.push(format!(
                        "by_id={by_id} waited {} ms for a writer",
                        elapsed.as_millis()
                    ));
                }
            }
            Err(error) => failures.push(format!("by_id={by_id}: {}", error.code)),
        }
    }
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read(&declaration).unwrap();
    for (state, bytes) in [("malformed", Some("schema = [\n")), ("removed", None)] {
        if let Some(bytes) = bytes {
            std::fs::write(&declaration, bytes).unwrap();
        } else {
            std::fs::remove_file(&declaration).unwrap();
        }
        match fixture.deployments.logs(
            DeploymentLogsParams {
                deployment_id: Some(first.deployment_id.clone()),
                path: None,
                name: None,
                component: "removed".into(),
                generation: Some(7),
                attempt: None,
                tail_lines: 10,
            },
            &fixture.caller,
        ) {
            Ok(logs) => assert_eq!(logs.tail, "removed component startup"),
            Err(error) => failures.push(format!(
                "retained logs with {state} declaration: {}",
                error.code
            )),
        }
        assert!(
            fixture
                .deployments
                .preflight(
                    None,
                    None,
                    Some(&first.deployment_id),
                    None,
                    &fixture.caller
                )
                .is_err(),
            "preflight must still validate desired source"
        );
        assert!(
            fixture
                .deployments
                .apply(None, None, Some(&first.deployment_id), &fixture.caller)
                .is_err(),
            "apply must still validate desired source"
        );
        std::fs::write(&declaration, &original).unwrap();
    }
    assert!(
        failures.is_empty(),
        "retained log reads depend on writes or mutable source: {failures:?}"
    );
}

#[test]
fn process_unit_readiness_waits_through_activation_within_health_budget() {
    let fixture = RouteWorld::new("worktree");
    fixture.systemd.activation_polls.store(12, Ordering::SeqCst);
    let applied = fixture.apply().unwrap();
    assert_eq!(applied.state, "running");
    assert!(applied.readiness.unwrap().ready);
}

#[test]
fn mixed_candidate_rollback_uses_retained_configuration_and_restores_failed_snapshot() {
    let fixture = RouteWorld::new("checkout");
    let config_path = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read_to_string(&config_path).unwrap();
    let first = fixture.apply().unwrap();
    let id = &first.deployment_id;
    let candidate_spec = original.replace("[\"serve\"]", "[\"serve-candidate\"]");
    std::fs::write(&config_path, &candidate_spec).unwrap();
    fixture.change();
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: fixture.world.worktree.to_string_lossy().into_owned(),
        commit: "b".repeat(40),
    };
    fixture
        .deployments
        .apply_with_candidate(None, None, Some(id), Some(&candidate), &fixture.caller)
        .unwrap();
    let before = fixture.deployments.store.get(id).unwrap().unwrap();
    std::fs::write(
        &config_path,
        original.replace("[\"serve\"]", "[\"unapplied-command\"]"),
    )
    .unwrap();
    let route_path = fixture.deployments.config.routes_path();
    let blocked_path = route_path.clone();
    *fixture.systemd.listener_hook.lock().unwrap() = Some(Box::new(move || {
        std::fs::rename(&blocked_path, blocked_path.with_extension("retained")).unwrap();
        std::fs::create_dir(&blocked_path).unwrap();
    }));
    assert!(
        fixture
            .deployments
            .rollback(None, None, Some(id), &fixture.caller)
            .is_err()
    );
    let restored = fixture.deployments.store.get(id).unwrap().unwrap();
    assert_eq!(restored.spec_json, before.spec_json);
    assert_eq!(restored.spec_fingerprint, before.spec_fingerprint);
    assert_eq!(restored.current_generation, before.current_generation);
    assert_eq!(restored.previous_generation, before.previous_generation);
    std::fs::remove_dir(&route_path).unwrap();
    std::fs::rename(route_path.with_extension("retained"), &route_path).unwrap();
    std::fs::write(&config_path, "schema = [\n").unwrap();
    let to_ordinary = fixture
        .deployments
        .rollback(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, to_ordinary.current_generation.unwrap())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        stored_deployment_specification(&fixture.deployments.store.get(id).unwrap().unwrap())
            .unwrap()
            .components[0]
            .command,
        ["serve"]
    );
    let to_candidate = fixture
        .deployments
        .rollback(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, to_candidate.current_generation.unwrap())
            .unwrap()
            .is_some()
    );
    assert_eq!(
        stored_deployment_specification(&fixture.deployments.store.get(id).unwrap().unwrap())
            .unwrap()
            .components[0]
            .command,
        ["serve-candidate"]
    );
    assert_eq!(to_candidate.route_port, first.route_port);
    fixture
        .deployments
        .control("restart", None, None, Some(id), None, &fixture.caller)
        .unwrap();
    assert_eq!(
        stored_deployment_specification(&fixture.deployments.store.get(id).unwrap().unwrap())
            .unwrap()
            .components[0]
            .command,
        ["serve-candidate"]
    );
}

#[test]
fn explicit_candidate_origin_changes_require_a_new_generation_even_for_identical_content() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let id = &first.deployment_id;
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: fixture.world.worktree.to_string_lossy().into_owned(),
        commit: "a".repeat(40),
    };
    let bind = || {
        fixture
            .deployments
            .apply_with_candidate(None, None, Some(id), Some(&candidate), &fixture.caller)
            .unwrap()
    };
    assert_eq!(bind().current_generation, Some(2));
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, 1)
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, 2)
            .unwrap()
            .is_some()
    );
    assert_eq!(bind().current_generation, Some(2));
    let ordinary = fixture
        .deployments
        .apply(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert_eq!(ordinary.current_generation, Some(3));
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, 3)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fixture
            .deployments
            .apply(None, None, Some(id), &fixture.caller)
            .unwrap()
            .current_generation,
        Some(3)
    );
    assert_eq!(bind().current_generation, Some(4));
    let before = fixture.deployments.store.generation_origin(id, 4).unwrap();
    let rolled = fixture
        .deployments
        .rollback(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert_eq!(rolled.current_generation, Some(5));
    assert!(
        fixture
            .deployments
            .store
            .generation_origin(id, 5)
            .unwrap()
            .is_none()
    );
    let rolled = fixture
        .deployments
        .rollback(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert_eq!(rolled.current_generation, Some(6));
    assert_eq!(
        fixture.deployments.store.generation_origin(id, 6).unwrap(),
        before
    );
    assert!(fixture.status(id).readiness.unwrap().ready);
}

#[test]
fn explicit_candidate_keeps_deployment_identity_and_previous_generation() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    fixture.change();
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: fixture.world.worktree.to_string_lossy().into_owned(),
        commit: "b".repeat(40),
    };
    let applied = fixture
        .deployments
        .apply_with_candidate(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert_eq!(applied.deployment_id, first.deployment_id);
    assert_eq!(applied.current_generation, Some(2));
    assert_eq!(applied.previous_generation, Some(1));
    assert_eq!(applied.domain, first.domain);
    let repeated = fixture
        .deployments
        .apply_with_candidate(
            None,
            None,
            Some(&first.deployment_id),
            Some(&candidate),
            &fixture.caller,
        )
        .unwrap();
    assert_eq!(repeated.current_generation, Some(2));
}

#[test]
fn invalid_candidate_source_never_changes_the_running_deployment() {
    for failure in [
        "dirty",
        "commit",
        "repository",
        "missing-target",
        "new-data",
    ] {
        let fixture = RouteWorld::new("checkout");
        let first = fixture.apply().unwrap();
        let foreign = RouteWorld::new("checkout");
        fixture.change();
        if failure == "dirty" {
            fixture.git.snapshot.lock().unwrap().dirty = true;
        } else if failure == "new-data" {
            // A stateless deployment cannot introduce data tied to a single
            // generation's directory in the candidate either.
            let path = fixture.world.worktree.join(".devcoordinator.toml");
            let declaration = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, format!("{declaration}persistent_paths=['catalog']\n")).unwrap();
        }
        let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
            path: (if failure == "repository" {
                &foreign.world.worktree
            } else {
                &fixture.world.worktree
            })
            .to_string_lossy()
            .into_owned(),
            commit: if failure == "commit" {
                "c".repeat(40)
            } else {
                "b".repeat(40)
            },
        };
        let before = fixture.git.actions.lock().unwrap().len();
        let target = if failure == "missing-target" {
            None
        } else {
            Some(first.deployment_id.as_str())
        };
        let error = fixture
            .deployments
            .apply_with_candidate(None, None, target, Some(&candidate), &fixture.caller)
            .expect_err(failure);
        if failure == "new-data" {
            assert_eq!(error.code, ErrorCode::ConfigurationConflict);
            assert!(error.detail.contains("current generation"));
        }
        assert_eq!(
            fixture.git.actions.lock().unwrap().len(),
            before,
            "{failure}"
        );
        let after = fixture.status(&first.deployment_id);
        assert_eq!(
            after.current_generation, first.current_generation,
            "{failure}"
        );
        assert_eq!(after.route_port, first.route_port, "{failure}");
    }
}

struct RouteWorld {
    world: World,
    deployments: Deployments,
    git: Arc<CheckoutGit>,
    systemd: Arc<MutationSystemd>,
    caller: Caller,
}

impl RouteWorld {
    fn reopen(&self) -> Deployments {
        let config = (*self.world.deployments.config).clone();
        Deployments::with_runtime_adapters(
            config.clone(),
            self.world.database.clone(),
            Registry::new(self.world.database.clone()),
            self.deployments.docker.clone(),
            self.systemd.clone(),
            Arc::new(ReadyNetwork),
            self.git.clone(),
            Arc::new(FixtureHealth),
            DeploymentFiles::new(config.deployments_dir(), config.secrets_dir()),
            Arc::new(FixturePorts),
            Arc::new(HostClock),
        )
    }

    fn new(source: &str) -> Self {
        let mut world = World::new();
        // Let the real registry assign identities; World::new seeds synthetic IDs.
        world.database =
            Database::open(world._temporary.path().join("route-authority.sqlite3")).unwrap();
        // Replace only the deliberately invalid Git marker of this disposable fixture.
        std::fs::remove_file(world.worktree.join(".git")).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&world.worktree)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(
            world.worktree.join(".devcoordinator.toml"),
            format!(
                r#"
schema=2
[deployment.web]
source="{source}"
domain="app"
components=["api"]
[deployment.web.component.api]
type="process"
command=["serve"]
port=true
route=true
"#
            ),
        )
        .unwrap();
        let config = (*world.deployments.config).clone();
        let git = Arc::new(CheckoutGit::new());
        let systemd = Arc::new(MutationSystemd::new());
        let deployments = Deployments::with_runtime_adapters(
            config.clone(),
            world.database.clone(),
            Registry::new(world.database.clone()),
            Arc::new(MutationDocker::new()),
            systemd.clone(),
            Arc::new(ReadyNetwork),
            git.clone(),
            Arc::new(FixtureHealth),
            DeploymentFiles::new(config.deployments_dir(), config.secrets_dir()),
            Arc::new(FixturePorts),
            Arc::new(HostClock),
        );
        let mut caller = World::caller();
        caller.uid = rustix::process::getuid().as_raw();
        caller.gid = rustix::process::getgid().as_raw();
        assert_ne!(caller.uid, 0);
        Self {
            world,
            deployments,
            git,
            systemd,
            caller,
        }
    }

    fn apply(&self) -> Result<DeploymentStatus, ProtocolError> {
        self.deployments.apply(
            Some(self.world.worktree.to_str().unwrap()),
            Some("web"),
            None,
            &self.caller,
        )
    }

    fn change(&self) {
        self.git.snapshot.lock().unwrap().commit = Some("b".repeat(40));
    }

    fn route(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.deployments.config.routes_path()).unwrap())
            .unwrap()
    }

    fn status(&self, id: &str) -> DeploymentStatus {
        self.deployments
            .status(None, None, Some(id), &self.caller)
            .unwrap()
    }
}

#[test]
fn failed_worktree_candidate_is_not_reused_when_its_unit_is_still_running() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let initial_route = fixture.route();
    let occupied = first.components[0]
        .binding
        .identity
        .as_ref()
        .unwrap()
        .replace("-g1.service", "-g2.service");
    assert!(occupied.ends_with("-g2.service"));
    fixture
        .systemd
        .states
        .lock()
        .unwrap()
        .insert(occupied.clone(), "running".into());
    fixture
        .systemd
        .reject_running_starts
        .store(true, Ordering::SeqCst);
    fixture.change();
    let failure = fixture.apply().unwrap_err();
    assert!(
        failure
            .message
            .contains("cannot recreate a non-terminal unit")
    );
    let failed = fixture.status(&first.deployment_id);
    assert_eq!(failed.current_generation, Some(1));
    assert_eq!(failed.components[0].state, "running");
    assert!(!failed.readiness.unwrap().ready);
    assert_eq!(fixture.route()["routes"], initial_route["routes"]);
    let retained = fixture
        .deployments
        .store
        .generations(&first.deployment_id)
        .unwrap();
    assert!(
        retained
            .iter()
            .any(|row| row.number == 2 && row.state == "failed")
    );
    let recovered = fixture.apply().unwrap();
    assert_eq!(recovered.current_generation, Some(3));
    assert_eq!(recovered.route_port, first.route_port);
    assert!(recovered.readiness.unwrap().ready);
    assert_eq!(
        fixture.route()["routes"][0]["lease_id"],
        initial_route["routes"][0]["lease_id"]
    );
    assert_eq!(
        fixture
            .systemd
            .states
            .lock()
            .unwrap()
            .get(&occupied)
            .map(String::as_str),
        Some("running")
    );
}

#[test]
fn publication_during_process_transition_does_not_abort_candidate() {
    for source in ["worktree", "checkout"] {
        let fixture = RouteWorld::new(source);
        let first = fixture.apply().unwrap();
        let lease = fixture.route()["routes"][0]["lease_id"].clone();
        fixture.change();
        let publisher = fixture.deployments.routes.clone();
        let database = fixture.world.database.clone();
        let id = first.deployment_id.clone();
        *fixture.systemd.listener_hook.lock().unwrap() = Some(Box::new(move || {
            // A background publisher observes healthy g2 beside the still-selected g1 route.
            let document = publisher.publish_current().unwrap();
            assert!(
                document
                    .routes
                    .iter()
                    .all(|route| route.deployment_id != id)
            );
            let store = DeploymentStore::new(database);
            assert_eq!(store.get(&id).unwrap().unwrap().state, "applying");
        }));
        let second = fixture.apply().unwrap();
        assert_eq!(second.current_generation, Some(2));
        assert_eq!(second.components[0].generation, Some(2));
        assert_eq!(second.route_port, first.route_port);
        assert!(second.readiness.unwrap().ready);
        let route = fixture.route();
        assert_eq!(route["routes"][0]["lease_id"], lease);
        assert_eq!(route["routes"][0]["generation"], 2);
    }
}

#[test]
fn publication_failure_restores_previous_runtime_and_checkout_can_retry() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let original = fixture.route();
    let route_path = fixture.deployments.config.routes_path();
    fixture.change();
    let blocked_path = route_path.clone();
    *fixture.systemd.listener_hook.lock().unwrap() = Some(Box::new(move || {
        std::fs::rename(&blocked_path, blocked_path.with_extension("retained")).unwrap();
        std::fs::create_dir(&blocked_path).unwrap();
    }));
    let error = fixture.apply().unwrap_err();
    assert_eq!(error.code, ErrorCode::DeploymentApplyFailed);
    let failed = fixture.status(&first.deployment_id);
    assert_eq!(failed.current_generation, Some(1));
    assert_eq!(failed.components[0].generation, Some(1));
    assert_eq!(failed.components[0].state, "running");
    assert!(!failed.readiness.unwrap().ready);
    // Recovery of the injected private output fault; no live route file is involved.
    std::fs::remove_dir(&route_path).unwrap();
    std::fs::rename(route_path.with_extension("retained"), &route_path).unwrap();
    fixture.deployments.reconcile_routes().unwrap();
    assert_eq!(fixture.route()["routes"], original["routes"]);
    let recovered = fixture.apply().unwrap();
    assert_eq!(recovered.route_port, first.route_port);
    assert!(recovered.current_generation.unwrap() > 1);
    assert!(recovered.readiness.unwrap().ready);
    assert_eq!(
        fixture.route()["routes"][0]["lease_id"],
        original["routes"][0]["lease_id"]
    );
}

#[test]
fn retained_uncommitted_checkout_generation_is_not_reused() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let row = fixture
        .deployments
        .store
        .get(&first.deployment_id)
        .unwrap()
        .unwrap();
    let orphan = fixture
        .deployments
        .files
        .generation_path(&first.deployment_id, 2)
        .unwrap();
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("retained-evidence"), "failed publication").unwrap();
    fixture
        .deployments
        .store
        .add_generation(
            &first.deployment_id,
            2,
            Some(&"b".repeat(40)),
            false,
            &orphan,
            &row.spec_fingerprint,
        )
        .unwrap();
    fixture.change();
    let recovered = fixture.apply().unwrap();
    assert_eq!(recovered.current_generation, Some(3));
    assert!(recovered.readiness.unwrap().ready);
}

fn withdraw_process_route(
    connection: &crate::database::Connection,
    id: &str,
) -> Result<(), DatabaseError> {
    let route = crate::ports::ManagedRoute::read(connection, id)?.unwrap();
    assert!(crate::ports::withdraw_conflict(
        connection,
        id,
        &route,
        RouteWithdrawalReason::ListenerUnreachable
    )?);
    Ok(())
}

#[test]
fn healthy_process_without_its_route_is_not_ready() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let id = first.deployment_id.clone();
    fixture
        .world
        .database
        .transaction(move |connection| withdraw_process_route(connection, &id))
        .unwrap();
    let status = fixture.status(&first.deployment_id);
    assert_eq!(status.components[0].state, "running");
    assert!(status.route_port.is_none());
    let readiness = status.readiness.unwrap();
    assert!(!readiness.ready);
    let repair = readiness
        .next_actions
        .iter()
        .find(|action| action.id == "repair-route")
        .expect("current-source route withdrawal must be actionable");
    assert_eq!(repair.operation.as_deref(), Some("deployment.apply"));
    assert_eq!(repair.target.as_deref(), Some(first.deployment_id.as_str()));
    let recovered = fixture.apply().unwrap();
    assert!(recovered.readiness.unwrap().ready);
    assert_eq!(recovered.route_port, first.route_port);
    // A stale publication is a route defect, even when the generation and
    // component records still describe a successful apply.
    fixture
        .world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE domain_routes SET generation=generation+1 WHERE deployment_id=$1",
                [&first.deployment_id],
            )?;
            Ok(())
        })
        .unwrap();
    fixture.deployments.reconcile_routes().unwrap();
    let stale = fixture.status(&first.deployment_id);
    assert!(stale.route_port.is_none());
    let readiness = stale.readiness.unwrap();
    assert_eq!(
        readiness.route_withdrawal_reason,
        Some(RouteWithdrawalReason::GenerationMismatch)
    );
    assert!(
        readiness
            .blockers
            .iter()
            .all(|blocker| blocker.code != ErrorCode::DeploymentApplyFailed)
    );
}

#[test]
fn reconcile_recovers_missing_saved_process_on_original_route_lease() {
    struct HttpHealth {
        ready: Arc<AtomicBool>,
    }
    impl DeploymentHealth for HttpHealth {
        fn http_ready(
            &self,
            _port: u16,
            _path: &str,
            timeout: Duration,
            _terminal: &(dyn Fn() -> Option<String> + Sync),
        ) -> Readiness {
            // A valid response can take longer than a short TCP check.
            if self.ready.load(Ordering::SeqCst) && timeout >= Duration::from_secs(2) {
                Readiness::ready("http 204")
            } else {
                Readiness::failed("HTTP listener is not ready")
            }
        }
        fn tcp_ready(
            &self,
            host: &str,
            port: u16,
            timeout: Duration,
            terminal: &(dyn Fn() -> Option<String> + Sync),
        ) -> Readiness {
            FixtureHealth.tcp_ready(host, port, timeout, terminal)
        }
    }
    let mut fixture = RouteWorld::new("checkout");
    let http_ready = Arc::new(AtomicBool::new(true));
    fixture.deployments.health = Arc::new(HttpHealth {
        ready: http_ready.clone(),
    });
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let specification = std::fs::read_to_string(&declaration).unwrap();
    std::fs::write(
        &declaration,
        format!("{specification}\nhealth={{path=\"/healthz\",timeout_seconds=30}}\n"),
    )
    .unwrap();
    let first = fixture.apply().unwrap();
    let starts_before_reconcile = fixture
        .systemd
        .actions
        .lock()
        .unwrap()
        .iter()
        .filter(|action| action.starts_with("start:"))
        .count();
    fixture.deployments.reconcile_routes().unwrap();
    assert_eq!(
        fixture
            .systemd
            .actions
            .lock()
            .unwrap()
            .iter()
            .filter(|action| action.starts_with("start:"))
            .count(),
        starts_before_reconcile,
        "healthy same-generation unit was restarted",
    );
    let initial = fixture.route();
    let unit = first.components[0].binding.identity.clone().unwrap();

    // Preserve the previously published route, just as a daemon restart does.
    // One status captures the old healthy row before recovery; both it and a
    // fresh ready-wait then observe the restarted unit before fresh HTTP proof.
    fixture.systemd.states.lock().unwrap().remove(&unit);
    http_ready.store(false, Ordering::SeqCst);
    let (status_entered, status_reading) = std::sync::mpsc::channel();
    let (release_status, status_released) = std::sync::mpsc::channel();
    *fixture.systemd.state_hook.lock().unwrap() = Some(Box::new(move || {
        status_entered.send(()).unwrap();
        status_released
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
    }));
    let status_service = fixture.deployments.clone();
    let status_caller = fixture.caller.clone();
    let id = first.deployment_id.clone();
    let stale_status =
        std::thread::spawn(move || status_service.status(None, None, Some(&id), &status_caller));
    status_reading.recv_timeout(Duration::from_secs(5)).unwrap();
    let (start_entered, starting) = std::sync::mpsc::channel();
    let (release_start, start_released) = std::sync::mpsc::channel();
    *fixture.systemd.start_hook.lock().unwrap() = Some(Box::new(move || {
        start_entered.send(()).unwrap();
        start_released.recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let service = fixture.deployments.clone();
    let recovery = std::thread::spawn(move || service.reconcile_routes());
    starting.recv_timeout(Duration::from_secs(5)).unwrap();
    release_status.send(()).unwrap();
    let stale_status = stale_status.join().unwrap().unwrap();
    let starting_status = fixture.status(&first.deployment_id);
    let starting_route = fixture.route();
    let events = crate::events::EventService::new(fixture.world.database.clone()).unwrap();
    let mut ready_wait = wait::prepare(
        &fixture,
        &first.deployment_id,
        devcoordinator2_api::params::DeploymentWaitState::Ready,
        &events,
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let first_poll = std::future::poll_fn(|context| {
                std::task::Poll::Ready(ready_wait.as_mut().poll(context))
            })
            .await;
            release_start.send(()).unwrap();
            recovery.join().unwrap().unwrap();
            let failed_proof_status = fixture.status(&first.deployment_id);
            let failed_proof_route = fixture.route();
            http_ready.store(true, Ordering::SeqCst);
            fixture.deployments.reconcile_routes().unwrap();
            let (completed_before_health, recovered) = match first_poll {
                std::task::Poll::Ready(result) => (true, result.unwrap()),
                std::task::Poll::Pending => (false, ready_wait.await.unwrap()),
            };
            assert!(
                !stale_status.readiness.unwrap().ready,
                "an old healthy row cannot make the new process ready before its HTTP proof"
            );
            assert!(
                !starting_status.readiness.unwrap().ready,
                "the saved route must remain unavailable while recovery checks HTTP health"
            );
            assert_eq!(starting_status.route_port, None);
            assert_eq!(
                starting_status.components[0].lease_id, first.components[0].lease_id,
                "pending recovery must keep the original stable port allocation"
            );
            assert_eq!(starting_status.current_generation, first.current_generation);
            assert_eq!(starting_status.components[0].health, "unknown");
            assert_eq!(starting_route["routes"], serde_json::json!([]));
            assert!(
                !completed_before_health,
                "deployment.wait completed before recovery proved HTTP health"
            );
            assert!(
                !failed_proof_status.readiness.unwrap().ready,
                "failed HTTP proof must leave recovery unavailable and retryable"
            );
            assert_eq!(failed_proof_route["routes"], serde_json::json!([]));
            assert_eq!(recovered["status"]["readiness"]["ready"], true);
            assert_eq!(
                recovered["status"]["route_port"],
                serde_json::json!(first.route_port)
            );
        });
    assert_eq!(
        fixture.route()["routes"][0]["lease_id"],
        initial["routes"][0]["lease_id"]
    );

    fixture.systemd.states.lock().unwrap().remove(&unit);
    fixture
        .world
        .database
        .transaction({
            let id = first.deployment_id.clone();
            move |connection| withdraw_process_route(connection, &id)
        })
        .unwrap();
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read(&declaration).unwrap();
    std::fs::write(&declaration, "schema = [\n").unwrap();
    let reconciled = fixture.deployments.reconcile_routes();
    let restarted = fixture
        .systemd
        .states
        .lock()
        .unwrap()
        .get(&unit)
        .is_some_and(|state| state == "running");
    std::fs::write(&declaration, original).unwrap();
    assert!(
        reconciled.is_ok() && restarted,
        "route recovery must use the recorded declaration: {reconciled:?}"
    );
    let recovered = fixture.status(&first.deployment_id);
    assert_eq!(recovered.state, "running");
    assert_eq!(recovered.current_generation, first.current_generation);
    assert_eq!(recovered.route_port, first.route_port);
    assert_eq!(
        recovered.components[0].binding.identity.as_deref(),
        Some(unit.as_str())
    );
    assert_eq!(
        fixture.route()["routes"][0]["lease_id"],
        initial["routes"][0]["lease_id"]
    );
    assert!(
        fixture
            .systemd
            .actions
            .lock()
            .unwrap()
            .iter()
            .any(|action| action == &format!("start:{unit}"))
    );

    // Hold the real reconciliation path inside live listener validation. A
    // healthy status can already be visible here; the next mutation must hand
    // off asynchronously rather than report a foreground conflict.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *fixture.systemd.listener_hook.lock().unwrap() = Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        let service = fixture.deployments.clone();
        let reconciliation = tokio::task::spawn_blocking(move || service.reconcile_routes());
        tokio::time::timeout(Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(
            fixture
                .status(&first.deployment_id)
                .readiness
                .unwrap()
                .ready
        );
        let admission = fixture
            .deployments
            .prepare_mutation_admission(None, None, Some(&first.deployment_id), &fixture.caller)
            .unwrap()
            .unwrap();
        let crate::daemon::PreparedAdmission::Waiting(wait) = admission else {
            panic!("maintenance was not held by the reconciliation hook");
        };
        let admitted = tokio::spawn(wait);
        release_tx.send(()).unwrap();
        reconciliation.await.unwrap().unwrap();
        let hold = admitted.await.unwrap().unwrap();
        assert!(
            fixture
                .deployments
                .acquire_mutation(&first.deployment_id, MutationOwner::Maintenance,)
                .is_err(),
            "maintenance reacquired ahead of the admitted foreground mutation"
        );
        let restarted = fixture
            .deployments
            .control(
                "restart",
                None,
                None,
                Some(&first.deployment_id),
                Some("api"),
                &fixture.caller,
            )
            .unwrap();
        assert_eq!(restarted.current_generation, first.current_generation);
        assert_eq!(restarted.route_port, first.route_port);
        drop(hold);
        assert!(fixture.deployments.busy.entries.lock().unwrap().is_empty());

        // A true foreground overlap remains Busy, and even a rejected execution
        // releases the intent that kept maintenance from barging in.
        let foreground = fixture
            .deployments
            .acquire_busy(&first.deployment_id)
            .unwrap();
        let crate::daemon::PreparedAdmission::Ready(hold) = fixture
            .deployments
            .foreground_admission(&first.deployment_id, Duration::from_secs(15))
        else {
            panic!("foreground conflict was turned into a maintenance wait");
        };
        assert_eq!(
            fixture
                .deployments
                .control(
                    "restart",
                    None,
                    None,
                    Some(&first.deployment_id),
                    Some("api"),
                    &fixture.caller,
                )
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
        drop(hold);
        drop(foreground);
        assert!(fixture.deployments.busy.entries.lock().unwrap().is_empty());

        let maintenance = crate::database::maintenance_context(|| {
            fixture.deployments.acquire_busy(&first.deployment_id)
        })
        .unwrap();
        let crate::daemon::PreparedAdmission::Waiting(wait) = fixture
            .deployments
            .foreground_admission(&first.deployment_id, Duration::ZERO)
        else {
            panic!("missing maintenance wait");
        };
        let error = match wait.await {
            Ok(_) => panic!("held maintenance was admitted"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::Busy);
        assert!(error.message.contains("mutation was not started"));
        let crate::daemon::PreparedAdmission::Waiting(cancelled) = fixture
            .deployments
            .foreground_admission(&first.deployment_id, Duration::from_secs(15))
        else {
            panic!("missing cancellable maintenance wait");
        };
        let cancelled = tokio::spawn(cancelled);
        cancelled.abort();
        let Err(cancelled) = cancelled.await else {
            panic!("cancelled admission completed");
        };
        assert!(cancelled.is_cancelled());
        assert_eq!(
            fixture.deployments.busy.entries.lock().unwrap()[&first.deployment_id].pending,
            0
        );
        drop(maintenance);
        assert!(fixture.deployments.busy.entries.lock().unwrap().is_empty());
    });

    // Historical process records predate the Compose defaults. Their
    // fingerprints cover the exact saved shape, even after decoding.
    let id = first.deployment_id.as_str();
    let row = fixture.deployments.store.get(id).unwrap().unwrap();
    let mut historical: serde_json::Value = serde_json::from_str(&row.spec_json).unwrap();
    let component = historical["components"][0].as_object_mut().unwrap();
    for field in [
        "compose_files",
        "compose_env_file",
        "compose_build",
        "finite_services",
        "independent_services",
        "compose_timeout_seconds",
        "allow_new_privileges",
    ] {
        component.remove(field);
    }
    component.insert("compose_file".into(), serde_json::Value::Null);
    let fingerprint = DeploymentStore::fingerprint(&historical["components"][0]);
    fixture
        .world
        .database
        .transaction(|db| {
            db.execute(
                "UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",
                (historical.to_string(), id),
            )?;
            Ok(())
        })
        .unwrap();
    fixture.systemd.states.lock().unwrap().remove(&unit);
    fixture.systemd.actions.lock().unwrap().clear();
    fixture.reopen().reconcile_routes().unwrap();
    assert!(fixture.systemd.actions.lock().unwrap().is_empty());
    assert!(fixture.status(id).route_port.is_none());
    fixture
        .world
        .database
        .transaction(|db| {
            db.execute(
                "UPDATE components SET spec_fingerprint=$1 WHERE deployment_id=$2 AND name='api'",
                (&fingerprint, id),
            )?;
            Ok(())
        })
        .unwrap();
    fixture.reopen().reconcile_routes().unwrap();
    assert_eq!(fixture.status(id).route_port, first.route_port);
    assert_eq!(
        *fixture.systemd.actions.lock().unwrap(),
        [format!("start:{unit}")]
    );
    let after = fixture.deployments.store.get(id).unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&after.spec_json).unwrap(),
        historical
    );
}

#[test]
fn restoring_only_a_route_keeps_the_original_process_log_identity() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let read = || {
        fixture
            .deployments
            .logs(
                DeploymentLogsParams {
                    deployment_id: Some(first.deployment_id.clone()),
                    path: None,
                    name: None,
                    component: "api".into(),
                    generation: Some(1),
                    attempt: None,
                    tail_lines: 10,
                },
                &fixture.caller,
            )
            .unwrap()
    };
    let before = read();
    fixture
        .world
        .database
        .transaction({
            let id = first.deployment_id.clone();
            move |connection| withdraw_process_route(connection, &id)
        })
        .unwrap();
    fixture.deployments.reconcile_routes().unwrap();
    let after = read();
    assert_eq!(after.tail, before.tail);
    assert_eq!(
        after.process_log.unwrap().attempt,
        before.process_log.unwrap().attempt,
        "restoring a route without starting the active unit created a fictional startup attempt"
    );
    assert!(
        fixture
            .status(&first.deployment_id)
            .readiness
            .unwrap()
            .ready
    );

    // A new lease on the same host port is not the previous process binding.
    let id = first.deployment_id.as_str();
    fixture
        .world
        .database
        .transaction(|connection| withdraw_process_route(connection, id))
        .unwrap();
    let withdrawal = || {
        fixture
            .world
            .database
            .read(|database| {
                ManagedRoute::read(database, id)?
                    .unwrap()
                    .withdrawal(database, id)
            })
            .unwrap()
            .unwrap()
    };
    let original = withdrawal();
    crate::ports::release(&fixture.world.database, id, Some(0), Some("api")).unwrap();
    let port = crate::ports::lease_with_availability(
        &fixture.world.database,
        fixture.deployments.config.port_range,
        id,
        "api",
        0,
        "replacement",
        &FixturePorts,
    )
    .unwrap();
    assert_eq!(Some(port), first.route_port);
    // A changed lease between a successful probe and the final transaction
    // must also leave the original refusal intact.
    let stale = fixture
        .deployments
        .store
        .restore_withdrawn_route(id, &original.route)
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::RouteLeaseConflict);
    assert_eq!(withdrawal(), original);
    fixture.reopen().reconcile_routes().unwrap();
    let replaced = fixture.status(id);
    assert_ne!(
        replaced.components[0].lease_id,
        first.components[0].lease_id
    );
    assert!(replaced.route_port.is_none());
}

#[test]
fn cold_restart_rechecks_docker_after_delayed_network_and_refuses_a_foreign_binding() {
    let mut fixture = RouteWorld::new("worktree");
    let docker = Arc::new(MutationDocker::new());
    fixture.deployments.docker = docker.clone();
    std::fs::write(
        fixture.world.worktree.join(".devcoordinator.toml"),
        r#"schema=2
[deployment.web]
source="worktree"
components=["api"]
[deployment.web.component.api]
type="docker"
image="example/site:1"
port=8080
"#,
    )
    .unwrap();
    let first = fixture.apply().unwrap();
    let id = first.deployment_id.clone();
    fixture
        .deployments
        .set_domain(SetDomain {
            deployment_id: id.clone(),
            domain: Some("review".into()),
            public: None,
            port: None,
            component: None,
        })
        .unwrap();
    let published = fixture.route()["routes"].clone();
    assert_eq!(published[0]["label"], "review");
    let container =
        ExactContainerId::parse(first.components[0].binding.identity.clone().unwrap()).unwrap();
    docker.set_state(&container, RuntimeState::Stopped);
    docker.actions.lock().unwrap().clear();
    docker.bridge_unavailable.store(true, Ordering::SeqCst);
    let reboot = fixture.reopen();
    let period = Duration::from_secs(60);
    for delay in [1, 2, 4, 8, 16, 32, 60, 60] {
        reboot.reconcile_routes().unwrap();
        assert_eq!(
            reboot.next_route_interval(period),
            Duration::from_secs(delay)
        );
        assert!(docker.actions.lock().unwrap().is_empty());
        assert!(fixture.status(&id).route_port.is_none());
    }
    docker.bridge_unavailable.store(false, Ordering::SeqCst);
    reboot.reconcile_routes().unwrap();
    assert_eq!(fixture.route()["routes"], published);
    assert!(fixture.status(&id).readiness.unwrap().ready);
    assert_eq!(
        *docker.actions.lock().unwrap(),
        [format!("start:{container}")]
    );
    // A real outage later in this daemon's lifetime must follow the normal
    // withdrawal path. Another boot cannot restart a foreign container.
    docker.set_state(&container, RuntimeState::Stopped);
    reboot.reconcile_routes().unwrap();
    assert!(fixture.status(&id).route_port.is_none());
    docker
        .inspections
        .lock()
        .unwrap()
        .get_mut(container.as_str())
        .unwrap()["Config"]["Labels"]["devcoordinator2.deployment"] =
        serde_json::json!("another-site");
    fixture.reopen().reconcile_routes().unwrap();
    assert_eq!(
        *docker.actions.lock().unwrap(),
        [format!("start:{container}")]
    );
    assert!(fixture.status(&id).route_port.is_none());
}

#[test]
fn restart_preserves_a_stopped_component_an_expired_preview_and_a_failed_update() {
    let fixture = RouteWorld::new("worktree");
    let declaration = fixture.world.worktree.join(".devcoordinator.toml");
    let original = std::fs::read_to_string(&declaration).unwrap();
    let site = original.replace(
        "components=[\"api\"]",
        "components=[\"worker\",\"api\"]\n[deployment.web.component.worker]\ntype='process'\ncommand=['work']\n",
    );
    std::fs::write(&declaration, site).unwrap();
    let first = fixture.apply().unwrap();
    let id = first.deployment_id.as_str();
    let api = first
        .components
        .iter()
        .find(|c| c.name == "api")
        .unwrap()
        .binding
        .identity
        .clone()
        .unwrap();
    let worker = first
        .components
        .iter()
        .find(|c| c.name == "worker")
        .unwrap()
        .binding
        .identity
        .clone()
        .unwrap();
    let input = fixture
        .deployments
        .files
        .environment_path(id, "worker", first.current_generation.unwrap())
        .unwrap();
    let offline = input.with_extension("offline");
    std::fs::rename(&input, &offline).unwrap();
    fixture.systemd.states.lock().unwrap().remove(&worker);
    fixture.systemd.states.lock().unwrap().remove(&api);
    fixture.systemd.actions.lock().unwrap().clear();
    let reboot = fixture.reopen();
    reboot.reconcile_routes().unwrap();
    assert!(!input.exists());
    assert_eq!(fixture.status(id).route_port, first.route_port);
    assert_eq!(
        *fixture.systemd.actions.lock().unwrap(),
        [format!("start:{api}")]
    );
    std::fs::rename(offline, input).unwrap();
    reboot.reconcile_routes().unwrap();
    assert_eq!(
        *fixture.systemd.actions.lock().unwrap(),
        [format!("start:{api}"), format!("start:{worker}")]
    );
    fixture
        .deployments
        .control(
            "stop",
            None,
            None,
            Some(id),
            Some("worker"),
            &fixture.caller,
        )
        .unwrap();
    fixture.systemd.states.lock().unwrap().remove(&api);
    fixture.systemd.actions.lock().unwrap().clear();
    fixture.reopen().reconcile_routes().unwrap();
    let status = fixture.status(id);
    assert_eq!(status.route_port, first.route_port);
    assert_eq!(status.state, "degraded");
    assert_eq!(
        status
            .components
            .iter()
            .find(|c| c.name == "worker")
            .unwrap()
            .state,
        "stopped"
    );
    assert_eq!(
        *fixture.systemd.actions.lock().unwrap(),
        [format!("start:{api}")]
    );

    fixture.systemd.states.lock().unwrap().remove(&api);
    fixture.systemd.actions.lock().unwrap().clear();
    fixture.world.database.transaction(|db| {
        db.execute("UPDATE deployments SET ttl_expires_at='2000-01-01T00:00:00Z' WHERE deployment_id=$1", [id])?;
        Ok(())
    }).unwrap();
    fixture.reopen().reconcile_routes().unwrap();
    assert!(fixture.systemd.actions.lock().unwrap().is_empty());
    assert!(fixture.status(id).route_port.is_none());
    fixture
        .world
        .database
        .transaction(|db| {
            db.execute(
                "UPDATE deployments SET ttl_expires_at=NULL WHERE deployment_id=$1",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
    fixture
        .deployments
        .store
        .add_generation(id, 2, None, false, &fixture.world.worktree, "new-candidate")
        .unwrap();
    fixture
        .deployments
        .store
        .set_generation_state(id, 2, "failed")
        .unwrap();
    fixture.reopen().reconcile_routes().unwrap();
    assert!(fixture.systemd.actions.lock().unwrap().is_empty());
    assert!(
        fixture
            .status(id)
            .readiness
            .unwrap()
            .blockers
            .iter()
            .any(|blocker| blocker.code == ErrorCode::DeploymentApplyFailed)
    );
}

#[test]
fn reconcile_does_not_restart_stopped_or_repair_a_mismatched_route_lease() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    fixture
        .deployments
        .control(
            "stop",
            None,
            None,
            Some(&first.deployment_id),
            None,
            &fixture.caller,
        )
        .unwrap();
    let starts = fixture
        .systemd
        .actions
        .lock()
        .unwrap()
        .iter()
        .filter(|action| action.starts_with("start:"))
        .count();
    fixture.deployments.reconcile_routes().unwrap();
    assert_eq!(
        fixture
            .systemd
            .actions
            .lock()
            .unwrap()
            .iter()
            .filter(|action| action.starts_with("start:"))
            .count(),
        starts
    );

    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let mismatch_starts = fixture
        .systemd
        .actions
        .lock()
        .unwrap()
        .iter()
        .filter(|action| action.starts_with("start:"))
        .count();
    fixture
        .world
        .database
        .transaction({
            let id = first.deployment_id.clone();
            move |connection| {
                connection.execute(
                    "UPDATE domain_routes SET lease_id='foreign-lease' WHERE deployment_id=$1",
                    [&id],
                )?;
                Ok(())
            }
        })
        .unwrap();
    fixture
        .systemd
        .states
        .lock()
        .unwrap()
        .remove(&first.components[0].binding.identity.clone().unwrap());
    fixture.deployments.reconcile_routes().unwrap();
    let mismatched = fixture.status(&first.deployment_id);
    assert_eq!(mismatched.route_port, None);
    assert_eq!(
        mismatched.readiness.unwrap().route_withdrawal_reason,
        Some(RouteWithdrawalReason::LeaseMismatch)
    );
    // The second pass sees NULL route fields. Clearing the rejected lease
    // must not turn a mismatch into permission to restart the process.
    fixture.reopen().reconcile_routes().unwrap();
    assert_eq!(fixture.status(&first.deployment_id).route_port, None);
    assert_eq!(
        fixture
            .systemd
            .actions
            .lock()
            .unwrap()
            .iter()
            .filter(|action| action.starts_with("start:"))
            .count(),
        mismatch_starts
    );
}

#[test]
fn first_publication_failure_can_retry_without_a_previous_generation() {
    let fixture = RouteWorld::new("checkout");
    let route_path = fixture.deployments.config.routes_path();
    std::fs::create_dir_all(&route_path).unwrap();
    let error = fixture.apply().unwrap_err();
    assert_eq!(error.code, ErrorCode::DeploymentApplyFailed);
    let rows = fixture.deployments.store.list(None).unwrap();
    let row = rows.first().unwrap();
    let failed = fixture.status(&row.deployment_id);
    assert!(failed.current_generation.is_none());
    assert!(failed.route_port.is_none());
    assert!(!failed.readiness.unwrap().ready);
    std::fs::remove_dir(&route_path).unwrap();
    assert!(fixture.apply().unwrap().readiness.unwrap().ready);
}

#[test]
fn incomplete_git_inventory_preserves_the_route_until_the_checkout_can_be_verified() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = RouteWorld::new("checkout");
    let linked = linked_candidate(&fixture);
    fixture.deployments.git = Arc::new(GitCli);
    let first = fixture.apply().unwrap();
    let id = &first.deployment_id;
    let uid = fixture.caller.uid;
    let gid = fixture.caller.gid;
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: linked.to_str().unwrap().to_owned(),
        commit: GitCli.snapshot(&linked, uid, gid).unwrap().commit.unwrap(),
    };
    let apply = || {
        fixture.deployments.apply_with_candidate(
            None,
            None,
            Some(id),
            Some(&candidate),
            &fixture.caller,
        )
    };
    let missing = fixture.deployments.files.generation_path(id, 2).unwrap();
    let other = fixture
        .world
        ._temporary
        .path()
        .join(std::ffi::OsStr::from_bytes(b"other\n\xff"));
    std::fs::create_dir(&other).unwrap();
    let unrelated = other.join("gen-3");
    for path in [&missing, &unrelated] {
        GitCli
            .add_detached_worktree(&linked, path, &candidate.commit, uid, gid)
            .unwrap();
    }
    let saved = fixture.world._temporary.path().join("saved");
    std::fs::rename(&missing, &saved).unwrap();
    let registration = fixture.world.worktree.join(".git/worktrees/gen-2/gitdir");
    let permissions = registration.metadata().unwrap().permissions();
    let original_route = fixture.route();
    std::fs::set_permissions(&registration, std::fs::Permissions::from_mode(0o000)).unwrap();
    let refusal = apply();
    std::fs::set_permissions(&registration, permissions).unwrap();
    assert_eq!(refusal.unwrap_err().code, ErrorCode::DeploymentApplyFailed);
    assert_eq!(fixture.route(), original_route);
    assert_eq!(fixture.status(id).current_generation, Some(1));
    assert!(!missing.try_exists().unwrap());

    let current = apply().unwrap();
    assert_eq!(current.current_generation, Some(3));
    assert_eq!(current.previous_generation, Some(1));
    assert_eq!(current.route_port, first.route_port);
    let paths = GitCli.registered_worktrees(&linked, uid, gid).unwrap();
    assert!(paths.contains(&missing) && paths.contains(&unrelated));
    assert!(unrelated.join(".git").is_file() && saved.join(".git").is_file());
}

#[test]
fn unrecorded_checkout_path_is_preserved_and_generation_mismatch_is_not_ready() {
    let fixture = RouteWorld::new("checkout");
    let first = fixture.apply().unwrap();
    let orphan = fixture
        .deployments
        .files
        .generation_path(&first.deployment_id, 2)
        .unwrap();
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("retained-evidence"), "interrupted preparation").unwrap();
    fixture.change();
    let recovered = fixture.apply().unwrap();
    assert_eq!(recovered.current_generation, Some(3));
    assert!(orphan.join("retained-evidence").is_file());
    // A checkout assignment cannot fall back to the mutable worktree after
    // losing its unit. Only the retained, owned generation may run.
    let id = first.deployment_id.as_str();
    let saved = fixture
        .deployments
        .store
        .generation(id, 3)
        .unwrap()
        .unwrap();
    let set_path = |path: &Path| {
        fixture
            .world
            .database
            .transaction(|db| {
                db.execute(
                    "UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=3",
                    [path.to_str().unwrap(), id],
                )?;
                Ok(())
            })
            .unwrap()
    };
    set_path(&fixture.world.worktree);
    fixture
        .systemd
        .states
        .lock()
        .unwrap()
        .remove(recovered.components[0].binding.identity.as_ref().unwrap());
    fixture.systemd.actions.lock().unwrap().clear();
    let reboot = fixture.reopen();
    reboot.reconcile_routes().unwrap();
    assert!(fixture.systemd.actions.lock().unwrap().is_empty());
    assert!(fixture.status(id).route_port.is_none());
    set_path(&saved.path);
    reboot.reconcile_routes().unwrap();
    assert_eq!(fixture.status(id).route_port, first.route_port);
    fixture
        .deployments
        .store
        .set_component_runtime(
            &first.deployment_id,
            "api",
            ComponentRuntimePatch {
                generation: Some(Some(4)),
                ..Default::default()
            },
        )
        .unwrap();
    let status = fixture.status(&first.deployment_id);
    assert!(!status.readiness.unwrap().ready);
    let published = fixture.deployments.routes.publish_current().unwrap();
    assert!(published.routes.is_empty());
}
