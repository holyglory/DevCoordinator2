//! Preserve an uninspected historical record that now owns only terminal data.
//! The terminal data is produced by the real governed lifecycle, then retained
//! while its disposable Git checkout is normally retired. No live source is used.
use super::*;
use crate::systemd::SystemdControl;

/// Submit only an isolated test-world declaration and wait for its native run and log finalization.
pub(super) fn run_fixture_test(world: &World, nested: &Path) {
    run_with_clock(
        world,
        nested,
        std::sync::Arc::new(crate::platform::HostClock),
    );
}

fn run_with_clock(world: &World, nested: &Path, clock: std::sync::Arc<dyn crate::platform::Clock>) {
    let configuration = super::deployment_journey::config(world);
    let capacity = crate::capacity::CapacityBroker::new(
        world.database.clone(),
        configuration.capacity_socket_path(),
    )
    .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let server_capacity = capacity.clone();
    let server = runtime.spawn(async move { server_capacity.serve(stop).await });
    let lifecycle = crate::test_lifecycle::TestLifecycle::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
        capacity,
        crate::test_logs::TestLogService::new(world.database.clone(), world.registry.clone()),
        clock,
    )
    .unwrap();
    struct Cleanup {
        lifecycle: crate::test_lifecycle::TestLifecycle,
        path: String,
        caller: Caller,
        shutdown: tokio::sync::watch::Sender<bool>,
        slice: String,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.lifecycle.stop(&self.path, None, &self.caller);
            let _ = self.shutdown.send(true);
            let systemd = crate::systemd::SystemdCli::default();
            if let Ok(group) = systemd.control_group_path(&self.slice)
                && systemd.prove_cgroup_empty(group.as_deref(), std::time::Duration::ZERO)
            {
                let _ = systemd.stop_unit(&self.slice);
            }
        }
    }
    let cleanup = Cleanup {
        lifecycle: lifecycle.clone(),
        path: nested.to_string_lossy().into_owned(),
        caller: world.caller.clone(),
        shutdown,
        slice: configuration.slice_name.clone(),
    };
    lifecycle
        .start(
            devcoordinator2_api::params::StartTest {
                supervised_check: None,
                path: nested.to_string_lossy().into_owned(),
                test: Some("quick".into()),
                checks: vec![],
                targets: vec![],
                cases: Default::default(),
                tier: devcoordinator2_api::params::ValidationTier::Development,
                mode: devcoordinator2_api::params::StartMode::Attach,
                replace_run_id: None,
                expected_worktree_id: None,
                wait_for_slot: true,
                deadline_at: None,
            },
            &world.caller,
        )
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let summary = lifecycle
            .status(nested.to_str().unwrap(), &world.caller)
            .unwrap();
        if summary.status != devcoordinator2_api::results::TestStatus::Running {
            assert_eq!(
                summary.status,
                devcoordinator2_api::results::TestStatus::Passed
            );
            if !nested
                .join(".devcoordinator/test/logs/runs")
                .join(summary.run_id)
                .join("finalization.pending")
                .exists()
            {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < until,
            "the fixture's real governed run did not finalize"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    cleanup.shutdown.send(true).unwrap();
    runtime.block_on(server).unwrap().unwrap();
    drop(cleanup);
    drop(lifecycle);
}

fn retain_terminal_run(world: &World, nested: &Path) -> RegisteredRepository {
    let registered = world.add_linked(nested);
    write_owned(
        nested.join(".devcoordinator.toml"),
        "schema=2\n[[test.quick.check]]\nname='proof'\ntier='development'\ncommand=['/usr/bin/true']\n",
    );
    // Real admission precedes execution and finalization follows it. Force
    // both boundaries across a second without sleeping or editing receipts.
    struct ControllerClock(PathBuf);
    impl crate::platform::Clock for ControllerClock {
        fn now_utc(&self) -> time::OffsetDateTime {
            let offset = if self.0.exists() { 2 } else { -2 };
            time::OffsetDateTime::now_utc() + time::Duration::seconds(offset)
        }
    }
    let report_path = nested.join(".devcoordinator/test/current/check-report.json");
    run_with_clock(
        world,
        nested,
        std::sync::Arc::new(ControllerClock(report_path)),
    );
    let store = crate::test_state::TestRunStore;
    let summary = store.read_current_summary(nested).unwrap().unwrap();
    let current = store.open_current(nested).unwrap().unwrap();
    let report = store.read_report(&current).unwrap().unwrap();
    assert!(summary.started_at < report.started_at);
    assert!(report.finished_at.is_some() && report.finished_at < summary.finished_at);
    drop(current);
    let retained = world._temporary.path().join("saved-terminal-data");
    std::fs::create_dir(&retained).unwrap();
    own(&retained);
    // The real lifecycle owns private log ancestors. Move those fixture-only
    // bytes out intact before normal non-root Git retirement, then retain the
    // same current/history/evidence subset as the observed historical folder.
    std::fs::rename(
        nested.join(".devcoordinator"),
        retained.join(".devcoordinator"),
    )
    .unwrap();
    git(
        &world.old,
        &["worktree", "remove", "--force", nested.to_str().unwrap()],
    );
    for path in [
        nested.to_path_buf(),
        nested.join(".devcoordinator"),
        nested.join(".devcoordinator/test"),
    ] {
        std::fs::create_dir(&path).unwrap();
        own(&path);
    }
    for name in ["current", "history.json", "evidence.json"] {
        std::fs::rename(
            retained.join(".devcoordinator/test").join(name),
            nested.join(".devcoordinator/test").join(name),
        )
        .unwrap();
    }
    std::fs::remove_dir_all(&retained).unwrap();
    // The observed legacy controller retained these explicit empty ownership
    // inventories. This real run declared no database/container fixtures.
    for name in ["containers.json", "container-lifecycle.json"] {
        let path = nested.join(".devcoordinator/test/current").join(name);
        if !path.exists() {
            write_owned(&path, "[]\n");
        }
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap(),
            serde_json::json!([])
        );
    }
    // Import the exact pre-native-inspection row shape, as retained by older
    // registry generations. This is fixture setup, not a production repair.
    world.database.transaction(|connection| {
        connection.execute("DELETE FROM worktree_native_identities WHERE worktree_id=$1",[&registered.worktree_id])?;
        connection.execute("UPDATE project_checkouts SET branch_id=NULL,branch_name=NULL,head=NULL,dirty=NULL,exists_on_disk=NULL,record_json=record_json||'{\"branch_id\":null,\"branch_name\":null,\"head\":null,\"dirty\":null,\"exists\":null,\"protection_reasons\":[\"checkout has not been inspected\",\"checkout is absent from Git inventory\"]}'::jsonb WHERE worktree_id=$1",[&registered.worktree_id])?;
        Ok(())
    }).unwrap();
    registered
}

#[test]
#[ignore = "root native Git/PostgreSQL/systemd; terminal retained history inside a real parent move"]
fn real_parent_move_preserves_uninspected_terminal_history_without_inventing_a_checkout() {
    let world = World::new();
    let nested = world.old.join(".claude/worktrees/geometry-architecture");
    let registered = retain_terminal_run(&world, &nested);
    let summary = std::fs::read(nested.join(".devcoordinator/test/current/summary.json")).unwrap();
    let before: String = world
        .database
        .read(|connection| {
            connection
                .query_row(
                    "SELECT record_json FROM project_checkouts WHERE worktree_id=$1",
                    [&registered.worktree_id],
                    |row| row.get(0),
                )
                .map_err(DatabaseError::from)
        })
        .unwrap();
    assert!(!nested.join(".git").exists());
    assert!(
        !git(&world.old, &["worktree", "list", "--porcelain"])
            .lines()
            .any(|line| line == format!("worktree {}", nested.display()))
    );
    // Genuine data/ownership ambiguities keep the original refusal. Every
    // mutation below belongs to this disposable fixture and is restored.
    let refuse = |label: &str| {
        let error = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .unwrap_err();
        assert_eq!(
            error.code,
            devcoordinator2_api::ErrorCode::ConfigurationConflict,
            "{label}: {error:?}"
        );
        assert!(
            world.old.exists() && !world.new.exists(),
            "{label} must not touch either endpoint"
        );
    };
    let extra = nested.join("valuable-source.txt");
    write_owned(&extra, "valuable work is not terminal metadata\n");
    refuse("remaining ordinary source work");
    std::fs::remove_file(extra).unwrap();
    let marker = nested.join(".git");
    write_owned(&marker, "gitdir: /outside/unknown-admin\n");
    refuse("external Git pointer");
    std::fs::remove_file(marker).unwrap();
    git(&nested, &["init", "-q"]);
    refuse("independent nested Git repository");
    std::fs::remove_dir_all(nested.join(".git")).unwrap();
    let current = nested.join(".devcoordinator/test/current");
    let alias = current.join("scratch/unknown-alias");
    std::os::unix::fs::symlink(world._temporary.path(), &alias).unwrap();
    refuse("retained symlink");
    std::fs::remove_file(alias).unwrap();
    let pipe = current.join("scratch/unknown.pipe");
    let raw = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    own(&pipe);
    refuse("retained FIFO");
    std::fs::remove_file(pipe).unwrap();
    let socket = current.join("scratch/unknown.sock");
    let socket_address = world._temporary.path().join("history-test.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket_address).unwrap();
    std::fs::rename(socket_address, &socket).unwrap();
    own(&socket);
    refuse("retained socket");
    drop(listener);
    std::fs::remove_file(socket).unwrap();
    for file in [
        current.join("summary.json"),
        current.join("check-plan.json"),
        current.join("check-report.json"),
        nested.join(".devcoordinator/test/history.json"),
        nested.join(".devcoordinator/test/evidence.json"),
    ] {
        let saved = world._temporary.path().join("hidden-required-receipt");
        std::fs::rename(&file, &saved).unwrap();
        refuse("missing terminal receipt");
        std::fs::rename(saved, file).unwrap();
    }
    let summary_file = current.join("summary.json");
    let original_summary = std::fs::read(&summary_file).unwrap();
    let mut running: serde_json::Value = serde_json::from_slice(&original_summary).unwrap();
    running["status"] = "running".into();
    running["finished_at"] = serde_json::Value::Null;
    write_owned(&summary_file, serde_json::to_vec(&running).unwrap());
    refuse("active test summary");
    write_owned(&summary_file, &original_summary);
    let report_path = current.join("check-report.json");
    let bytes = std::fs::read(&report_path).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (key, value, reason) in [
        (
            "/started_at",
            "1970-01-01T00:00:00Z",
            "executor before admission",
        ),
        (
            "/finished_at",
            "9999-12-31T23:59:59Z",
            "executor after finalization",
        ),
        ("/started_at", "not a time", "unparseable executor time"),
        (
            "/finished_at",
            "2026-02-29T00:00:00Z",
            "impossible executor date",
        ),
        ("/test", "wrong", "report for another test"),
        ("/checks/0/name", "foreign", "substituted check"),
        (
            "/checks/0/started_at",
            "1970-01-01T00:00:00Z",
            "check before execution",
        ),
        (
            "/checks/0/finished_at",
            "9999-12-31T23:59:59Z",
            "check after execution",
        ),
    ] {
        let mut changed = report.clone();
        *changed.pointer_mut(key).unwrap() = value.into();
        write_owned(&report_path, serde_json::to_vec(&changed).unwrap());
        refuse(reason);
    }
    write_owned(&report_path, bytes);
    for name in ["history.json", "evidence.json"] {
        let path = current.parent().unwrap().join(name);
        let bytes = std::fs::read(&path).unwrap();
        let original: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let mut duplicate = original.clone();
        let rows = duplicate["runs"].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        write_owned(&path, serde_json::to_vec(&duplicate).unwrap());
        refuse("ambiguous receipt");
        let mut inserted = original.clone();
        if name == "history.json" {
            inserted["runs"][0]["supervised_input_id"] = "a".repeat(64).into();
        } else {
            inserted["runs"][0]["supervised_input"] =
                serde_json::json!({"check":"unit", "binding_id":"a".repeat(64)});
        }
        write_owned(&path, serde_json::to_vec(&inserted).unwrap());
        refuse("foreign supervised input");
        let mut changed = original;
        if name == "history.json" {
            changed["runs"][0]["started_at"] = report["started_at"].clone();
        } else {
            let mut mismatched = changed.clone();
            mismatched["runs"][0]["source_changed"] = true.into();
            write_owned(&path, serde_json::to_vec(&mismatched).unwrap());
            refuse("different source change flag");
            changed["runs"][0]["checks"][0]["name"] = "foreign".into();
        }
        write_owned(&path, serde_json::to_vec(&changed).unwrap());
        refuse("receipt does not match the controller and executor");
        write_owned(&path, bytes);
    }
    let plan_file = current.join("check-plan.json");
    let original_plan = std::fs::read(&plan_file).unwrap();
    let mut forged: serde_json::Value = serde_json::from_slice(&original_plan).unwrap();
    let foreign = world._temporary.path().join("different-original-source");
    let old_root = forged["worktree_root"].as_str().unwrap().to_owned();
    for key in ["worktree_root", "current_dir", "log_dir"] {
        let value = forged[key]
            .as_str()
            .unwrap()
            .replace(&old_root, foreign.to_str().unwrap());
        forged[key] = value.into();
    }
    write_owned(&plan_file, serde_json::to_vec(&forged).unwrap());
    refuse("forged original source identity");
    write_owned(&plan_file, &original_plan);
    world.database.transaction(|connection| {connection.execute("INSERT INTO worktree_native_identities(worktree_id,root_identity,git_identity,bound_at) VALUES($1,$2,'retired-native-admin','t')",(&registered.worktree_id,directory_identity(&nested).unwrap()))?;Ok(())}).unwrap();
    refuse("previously pinned native checkout");
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM worktree_native_identities WHERE worktree_id=$1",
                [&registered.worktree_id],
            )?;
            Ok(())
        })
        .unwrap();
    world.database.transaction(|connection| {connection.execute("UPDATE project_checkouts SET owner='active-fixture-worker',record_json=jsonb_set(record_json,'{owner}','\"active-fixture-worker\"'::jsonb) WHERE worktree_id=$1",[&registered.worktree_id])?;Ok(())}).unwrap();
    refuse("active checkout ownership");
    world.database.transaction(|connection| {connection.execute("UPDATE project_checkouts SET owner=NULL,record_json=$2::jsonb WHERE worktree_id=$1",(&registered.worktree_id,&before))?;Ok(())}).unwrap();
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO tasks(task_id,repository_id,seq,position,title,outcome,kind,status,created_at,created_by,updated_at) VALUES('p-history-active-task',$1,1,1,'Retained data interest','Keep exact historical data','outcome','in_progress','t','fixture','t')",[&world.registered.repository_id])?;
        connection.execute("UPDATE project_checkouts SET task_id='p-history-active-task',record_json=jsonb_set(record_json,'{task_id}','\"p-history-active-task\"'::jsonb) WHERE worktree_id=$1",[&registered.worktree_id])?;Ok(())
    }).unwrap();
    refuse("pending task interest");
    world.database.transaction(|connection| {connection.execute("UPDATE project_checkouts SET task_id=NULL,record_json=$2::jsonb WHERE worktree_id=$1",(&registered.worktree_id,&before))?;connection.execute("DELETE FROM tasks WHERE task_id='p-history-active-task'",[])?;Ok(())}).unwrap();
    world.database.transaction(|connection| {connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','protected-history-root','source','Protected',$1)",[nested.to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    refuse("explicit nested project root");
    world.database.transaction(|connection| {connection.execute("DELETE FROM project_roots WHERE project_id='p-relocation' AND root_id='protected-history-root'",[])?;Ok(())}).unwrap();
    let admin_parent = world.old.join(".git/worktrees");
    let had_admin = admin_parent.exists();
    if !had_admin {
        std::fs::create_dir(&admin_parent).unwrap();
        own(&admin_parent);
    }
    for backlink in [false, true] {
        let admin = admin_parent.join("incomplete-history-admin");
        std::fs::create_dir(&admin).unwrap();
        own(&admin);
        if backlink {
            write_owned(admin.join("gitdir"), format!("{}/.git\n", nested.display()));
        }
        refuse("unlisted or incomplete private Git administration");
        std::fs::remove_dir_all(admin).unwrap();
    }
    if !had_admin {
        std::fs::remove_dir(admin_parent).unwrap();
    }
    let too_large = current.join("artifacts/large-retained.bin");
    let file = std::fs::File::create(&too_large).unwrap();
    own(&too_large);
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);
    refuse("bounded history content");
    std::fs::remove_file(too_large).unwrap();
    let mut reader = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args([
            "--init-groups",
            "--reset-env",
            "--",
            "/bin/sh",
            "-c",
            "exec 9<\"$1\"; exec /usr/bin/sleep 60",
            "history-reader",
        ])
        .arg(&summary_file)
        .current_dir(world._temporary.path())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::fs::read_link(format!("/proc/{}/fd/9", reader.id()))
        .ok()
        .as_deref()
        != Some(summary_file.as_path())
    {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let busy = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    reader.kill().unwrap();
    reader.wait().unwrap();
    assert!(
        busy.is_err(),
        "a real outside-cwd reader still owns retained bytes"
    );
    let copy_destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(copy_destination.path());
    world.database.transaction(|connection| {connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','history-copy-destination','source','Copy destination',$1)",[copy_destination.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    let mut copy_request = world.request.clone();
    copy_request.new_path = copy_destination
        .path()
        .join("copied-parent")
        .to_string_lossy()
        .into_owned();
    copy_request.idempotency_key = "history-copy-refused".into();
    assert!(
        world
            .registry
            .relocate_prepare(copy_request, &world.caller)
            .is_err(),
        "this increment never authorizes cross-device retirement of historical data"
    );
    assert!(!copy_destination.path().join("copied-parent").exists());
    let original = super::fingerprint_v3::payload(&nested).unwrap();
    let prepared = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    let moved = world.new.join(".claude/worktrees/geometry-architecture");
    let backup = world._temporary.path().join("original-retained-directory");
    std::fs::rename(&moved, &backup).unwrap();
    assert!(
        Command::new("/usr/bin/cp")
            .arg("-a")
            .arg(&backup)
            .arg(&moved)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "even identical copied bytes cannot replace the retained native directory"
    );
    std::fs::remove_dir_all(&moved).unwrap();
    std::fs::rename(backup, &moved).unwrap();
    let native: String = world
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
    let mut legacy: serde_json::Value = serde_json::from_str(&native).unwrap();
    legacy.as_object_mut().unwrap().remove("retained_history");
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
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "a legacy receipt cannot acquire new historical-data permission"
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE repository_relocations SET native_json=$1 WHERE relocation_id=$2",
                (&native, &prepared.relocation_id),
            )?;
            Ok(())
        })
        .unwrap();
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    std::fs::rename(&world.new, &world.old).unwrap();
    git(&world.old, &["worktree", "repair"]);
    world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        super::fingerprint_v3::payload(&nested).unwrap(),
        original,
        "physical restoration keeps every retained byte and inode"
    );
    let mut retry = world.request.clone();
    retry.idempotency_key = "retained-history-retry".into();
    retry.expected_checkout_revision=world.database.read(|connection|connection.query_row("SELECT revision FROM project_checkouts WHERE project_id='p-relocation' AND worktree_id=$1",[&world.registered.worktree_id],|row|row.get(0)).map_err(DatabaseError::from)).unwrap();
    let prepared = world
        .registry
        .relocate_prepare(retry, &world.caller)
        .unwrap();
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
    let moved = world.new.join(".claude/worktrees/geometry-architecture");
    assert_eq!(super::fingerprint_v3::payload(&moved).unwrap(), original);
    assert_eq!(
        std::fs::read(moved.join(".devcoordinator/test/current/summary.json")).unwrap(),
        summary
    );
    world.database.read(|connection| {
        let (path,pins):(String,u64)=connection.query_row("SELECT w.worktree_path,(SELECT count(*) FROM worktree_native_identities n WHERE n.worktree_id=w.worktree_id) FROM worktrees w WHERE w.worktree_id=$1",[&registered.worktree_id],|row|Ok((row.get(0)?,row.get(1)?)))?;
        assert_eq!(Path::new(&path),moved); assert_eq!(pins,0);
        let alias:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM registry_path_aliases WHERE old_path=$1 AND worktree_id=$2 AND new_path=$3)",(nested.to_string_lossy().into_owned(),&registered.worktree_id,moved.to_string_lossy().into_owned()),|row|row.get(0))?;
        assert!(alias,"the original historical ID and path relationship stay authoritative");
        let after:String=connection.query_row("SELECT record_json FROM project_checkouts WHERE worktree_id=$1",[&registered.worktree_id],|row|row.get(0))?;
        let before:serde_json::Value=serde_json::from_str(&before).unwrap();let after:serde_json::Value=serde_json::from_str(&after).unwrap();
        for key in ["role","protection_reasons","head","dirty","exists","owner","task_id","lifecycle"] {assert_eq!(before.get(key),after.get(key),"preserve historical {key}");}
        Ok(())
    }).unwrap();
}

#[test]
#[ignore = "root native Git/PostgreSQL; unrelated external non-Git historical data remains outside a parent move"]
fn real_parent_move_leaves_external_uninspected_ordinary_data_unclassified_and_unchanged() {
    let world = World::new();
    let external = world
        ._temporary
        .path()
        .join(".codex/worktrees/workspace-documents/fixture");
    std::fs::create_dir_all(&external).unwrap();
    for path in [
        world._temporary.path().join(".codex"),
        world._temporary.path().join(".codex/worktrees"),
        world
            ._temporary
            .path()
            .join(".codex/worktrees/workspace-documents"),
        external.clone(),
    ] {
        own(&path);
    }
    write_owned(
        external.join("valuable-unreviewed.txt"),
        "external dirty work has no Git metadata\n",
    );
    let identity = directory_identity(&external).unwrap();
    let payload = super::fingerprint_v3::payload(&external).unwrap();
    world.database.transaction(|connection| {
        let document:String=connection.query_row("SELECT record_json FROM project_checkouts WHERE worktree_id=$1",[&world.registered.worktree_id],|row|row.get(0))?;
        let mut value:serde_json::Value=serde_json::from_str(&document).unwrap();value["worktree_id"]="w-external-history".into();value["role"]="worktree".into();for key in ["branch_id","branch_name","head","dirty","exists"] {value[key]=serde_json::Value::Null;}value["protection_reasons"]=serde_json::json!(["checkout has not been inspected","checkout is absent from Git inventory"]);
        connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('w-external-history',$1,$2,'t','t')",(&world.registered.repository_id,external.to_string_lossy().into_owned()))?;
        connection.execute("INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,record_json,updated_at,updated_by) VALUES('p-relocation','w-external-history',$1,$1,$2,'worktree',$3,'t','fixture')",(&world.registered.repository_id,external.to_string_lossy().into_owned(),value.to_string()))?;
        Ok(())
    }).unwrap();
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(directory_identity(&external).unwrap(), identity);
    assert_eq!(super::fingerprint_v3::payload(&external).unwrap(), payload);
    world.database.read(|connection| {
        let (path,pins,aliases):(String,u64,u64)=connection.query_row("SELECT worktree_path,(SELECT count(*) FROM worktree_native_identities WHERE worktree_id='w-external-history'),(SELECT count(*) FROM registry_path_aliases WHERE worktree_id='w-external-history') FROM worktrees WHERE worktree_id='w-external-history'",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(Path::new(&path),external);assert_eq!((pins,aliases),(0,0),"an external unknown row is not silently adopted or remapped");Ok(())
    }).unwrap();
    let target = world._temporary.path().join("retained-project-source");
    let mut request = world.request.clone();
    request.worktree_id = "w-external-history".into();
    request.old_path = external.to_string_lossy().into_owned();
    request.new_path = target.to_string_lossy().into_owned();
    request.expected_checkout_revision = 1;
    request.idempotency_key = "preserve-explicit-external-directory".into();
    assert!(
        world
            .registry
            .registered_historical_retention_source(&external)
            .unwrap()
            .is_none()
    );
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err()
    );
    let original = std::fs::metadata(&external).unwrap();
    request.retained_project_directory = Some(api::RetainedProjectDirectory {
        device: original.dev(),
        inode: original.ino() + 1,
    });
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err()
    );
    request.retained_project_directory.as_mut().unwrap().inode = original.ino();
    #[cfg(target_os = "linux")]
    {
        let (_reader, proof) = reader_in(&world, &external, Vec::new());
        request.additional_cwd_readers.push(proof);
        let rejection = world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .unwrap_err();
        assert_eq!(
            rejection.message,
            "project data with missing Git administration requires an independent physical same-volume move"
        );
        request.additional_cwd_readers.clear();
    }

    let escaping = external.join("outside-link");
    std::os::unix::fs::symlink("../another-project", &escaping).unwrap();
    let refusal = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap_err();
    assert!(
        refusal
            .message
            .contains("relative project data link leaves")
    );
    std::fs::remove_file(escaping).unwrap();
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    assert_eq!(prepared.method, "rename");
    assert_eq!(prepared.retained_data_requires_old_path, Some(false));
    std::fs::rename(&external, &target).unwrap();
    let data = target.join("valuable-unreviewed.txt");
    let changed = target.join("new-after-prepare");
    write_owned(&changed, "keep changed material");
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err()
    );
    std::fs::remove_file(changed).unwrap();
    assert_eq!(
        std::fs::read_to_string(data).unwrap(),
        "external dirty work has no Git metadata\n"
    );
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(directory_identity(&target).unwrap(), identity);
    assert!(!target.join(".git").exists());
    world.database.read(|connection| {
        let (path, pins, aliases): (String, u64, u64) = connection.query_row(
            "SELECT worktree_path,(SELECT count(*) FROM worktree_native_identities WHERE worktree_id='w-external-history'),(SELECT count(*) FROM registry_path_aliases WHERE worktree_id='w-external-history') FROM worktrees WHERE worktree_id='w-external-history'",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(Path::new(&path), target);
        assert_eq!((pins, aliases), (0, 1));
        Ok(())
    }).unwrap();
    let (observed, uid) = world
        .registry
        .registered_historical_retention_source(&target)
        .unwrap()
        .unwrap();
    assert_eq!(observed.worktree_id, request.worktree_id);
    assert_eq!(uid, world.caller.uid);
    let saved = target.with_extension("original");
    std::fs::rename(&target, &saved).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::chown(&target, Some(uid), Some(world.caller.gid)).unwrap();
    assert!(
        world
            .registry
            .registered_historical_retention_source(&target)
            .is_err()
    );
    std::fs::remove_dir(&target).unwrap();
    std::fs::rename(saved, &target).unwrap();
    let linked = target.join("archived-input");
    std::os::unix::fs::symlink(target.join("valuable-unreviewed.txt"), &linked).unwrap();
    std::os::unix::fs::lchown(&linked, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    let destination = world
        ._temporary
        .path()
        .join("retained-project-source-again");
    request.old_path = target.to_string_lossy().into_owned();
    request.new_path = destination.to_string_lossy().into_owned();
    request.expected_checkout_revision = world
        .database
        .read(|connection| {
            Ok(connection.query_row(
                "SELECT revision FROM project_checkouts WHERE worktree_id='w-external-history'",
                [],
                |row| row.get::<_, u64>(0),
            )?)
        })
        .unwrap();
    request.idempotency_key = "preserve-original-archived-input".into();
    let next = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    assert_eq!(next.retained_data_requires_old_path, Some(true));
    std::fs::rename(&target, &destination).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&next), &world.caller)
            .is_err()
    );
    std::os::unix::fs::symlink(&destination, &target).unwrap();
    std::os::unix::fs::lchown(&target, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    world
        .registry
        .relocate_verify(World::reference(&next), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&next), &world.caller)
        .unwrap();
    assert_eq!(
        std::fs::read(destination.join("archived-input")).unwrap(),
        b"external dirty work has no Git metadata\n"
    );
    assert_eq!(directory_identity(&destination).unwrap(), identity);
}
