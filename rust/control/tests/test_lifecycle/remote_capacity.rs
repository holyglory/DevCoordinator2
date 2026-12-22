//! A governed command uses the actual executor, report file, Unix capacity
//! transport and service projection. Only the system manager is simulated.

use super::*;
use devcoordinator2_executor_core::{
    Cancellation, Executor, PermitProvider, PermitRequest, UnixPermitProvider,
};
use tokio::time::timeout;

#[test]
fn transport_preview_pins_program_inputs_and_destination_without_authorizing_the_checkout() {
    use std::os::unix::fs::PermissionsExt;
    let world = LifecycleWorld::new();
    let tools = tempfile::tempdir().unwrap();
    let binary = tools.path().join("sealed-transfer");
    let dependency = tools.path().join("helper");
    for path in [&binary, &dependency] {
        std::fs::copy("/usr/bin/true", path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let name = "desktop-chain-product-readback-740";
    let declaration = world.worktree.join(".devcoordinator.toml");
    let declaration_json = serde_json::json!({
        "destination":"runner","role":"execute","dependencies":[dependency],
        "local_millicores":100,"local_memory_mb":64,
        "demand":{"cores":2,"memory_mb":128,"exclusive":["gpu"],"quiet":true}
    });
    let config = format!(
        r#"
schema=2
[test.{name}]
[[test.{name}.check]]
name="packet"
tier="development"
phase="build"
command=["true"]
produces=["target/output.bin"]
[[test.{name}.check]]
name="transfer"
tier="development"
command=["{}"]
consumes=[{{check="packet",path="target/output.bin"}}]
env={{DC2_TRANSPORT='{declaration_json}'}}
[[test.{name}.check]]
name="unrelated"
tier="development"
command=["true"]
"#,
        binary.display()
    );
    std::fs::write(&declaration, &config).unwrap();
    Registry::new(world.database.clone())
        .register(&world.worktree, world.caller.uid, world.caller.gid)
        .unwrap();
    let request = serde_json::json!({"path":world.worktree,"test":name,"check":"transfer"});
    let preview = || {
        world.lifecycle.preview_capacity(
            serde_json::from_value(request.clone()).unwrap(),
            &world.caller,
        )
    };
    let uid = world.caller.uid;
    assert!(preview().is_err());
    world.database.call(|c| {
        c.execute("INSERT INTO execution_hosts(name, target, owner_uid, worker_id) VALUES('local','fixture/unavailable',$1,'origin'),('runner','fixture/destination',$1,'worker')", [uid])?;
        Ok(())
    }).unwrap();
    assert!(preview().is_err(), "v1 worker cannot own claims");
    world.database.call(|c| {
        c.execute("UPDATE execution_hosts SET health=jsonb_build_object('transport_claims',true) WHERE name='runner'", [])?;
        Ok(())
    }).unwrap();
    let binding = preview().unwrap();
    let info = binding.transport.as_ref().unwrap();
    assert!(!info.verified_return);
    let protected = config.replace("\"role\":", "\"verified_return\":true,\"role\":");
    std::fs::write(&declaration, &protected).unwrap();
    assert!(
        preview().is_err(),
        "transport claims alone cannot prove verified return"
    );
    world.database.call(|c| {
        c.execute("UPDATE execution_hosts SET health=jsonb_build_object('transport_claims',true,'verified_transport_return',true) WHERE name='runner'", [])?;
        Ok(())
    }).unwrap();
    let protected_binding = preview().unwrap();
    assert!(protected_binding.transport.unwrap().verified_return);
    assert_ne!(protected_binding.binding_digest, binding.binding_digest);
    std::fs::write(&declaration, &config).unwrap();
    assert_eq!(preview().unwrap(), binding);
    assert_eq!(binding.test, name);
    assert_eq!(
        (
            info.inputs,
            info.dependencies,
            info.exclusive_resources,
            info.quiet
        ),
        (1, 1, 1, true)
    );
    let safe = serde_json::to_string(&binding).unwrap();
    assert!(
        !safe.contains("sealed-transfer")
            && !safe.contains("output.bin")
            && !safe.contains("runner")
    );
    std::fs::write(world.worktree.join("unrelated"), "new").unwrap();
    std::fs::write(&declaration, config.replace("unrelated", "other")).unwrap();
    assert_eq!(preview().unwrap(), binding);
    for changed in [
        config.replace("output.bin", "changed.bin"),
        config.replace("gpu", "camera"),
        config.replace("100", "120"),
    ] {
        std::fs::write(&declaration, changed).unwrap();
        assert_ne!(preview().unwrap().binding_digest, binding.binding_digest);
    }
    std::fs::write(
        &declaration,
        config.replace("DC2_TRANSPORT=", "LD_PRELOAD='bad',DC2_TRANSPORT="),
    )
    .unwrap();
    assert!(preview().is_err());
    std::fs::write(&declaration, &config).unwrap();
    for path in [&binary, &dependency] {
        std::fs::copy("/usr/bin/false", path).unwrap();
        assert_ne!(preview().unwrap().binding_digest, binding.binding_digest);
        std::fs::copy("/usr/bin/true", path).unwrap();
        assert_eq!(preview().unwrap(), binding);
    }
    world
        .database
        .call(|c| {
            c.execute(
                "UPDATE execution_hosts SET target='fixture/changed' WHERE name='runner'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_ne!(preview().unwrap().binding_digest, binding.binding_digest);
    let start: StartTest =
        serde_json::from_value(serde_json::json!({"path":world.worktree,"test":name})).unwrap();
    assert_eq!(
        world
            .lifecycle
            .start(start, &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 0);
    assert!(!world.worktree.join(".devcoordinator/test/current").exists());
}

#[test]
fn preview_binds_the_exact_registered_selection_without_starting_or_replacing_it() {
    use devcoordinator2_api::params::PreviewTestCapacity;
    let world = LifecycleWorld::new();
    let config = r#"
schema=2
[test.all]
env={MODE="frozen"}
[[test.all.check]]
name="compile"
tier="development"
phase="build"
command=["true"]
produces=["build/result"]
[[test.all.check]]
name="collect"
tier="development"
env={ROLE="read-only"}
command=["/bin/sh","entry.sh"]
retained_artifacts=[{name="images",max_bytes=1024}]
[[test.all.check]]
name="other"
tier="development"
command=["/bin/sh","entry.sh"]
retained_artifacts=[{name="screens",max_bytes=1024},{name="fixed",path="results",max_bytes=1024}]
[[test.all.check]]
name="subset"
tier="development"
case_command=["true"]
cases=[{id="first",args=[]}]
"#;
    let entry = world.worktree.join("entry.sh");
    std::fs::write(&entry, "echo reviewed > should-not-exist\n").unwrap();
    let declaration = world.worktree.join(".devcoordinator.toml");
    std::fs::write(&declaration, config).unwrap();
    let request = serde_json::json!({"path":world.worktree,"test":"all","check":"collect"});
    let preview = |request: serde_json::Value, caller: &Caller| {
        world
            .lifecycle
            .preview_capacity(serde_json::from_value(request).unwrap(), caller)
    };
    assert!(preview(request.clone(), &world.caller).is_err());
    assert_eq!(world.registration_counts(), [0; 4]);
    Registry::new(world.database.clone())
        .register(&world.worktree, world.caller.uid, world.caller.gid)
        .unwrap();
    let binding = preview(request.clone(), &world.caller).unwrap();
    let again = preview(request.clone(), &world.caller).unwrap();
    assert_eq!(again, binding);
    // Managed outputs do not hide an actual collision between fixed paths.
    std::fs::write(
        &declaration,
        config.replace("path=\"results\"", "path=\"build\""),
    )
    .unwrap();
    assert!(preview(request.clone(), &world.caller).is_err());
    std::fs::write(&declaration, config).unwrap();
    assert!(!world.worktree.join(".devcoordinator/test/current").exists());
    assert!(!world.worktree.join("should-not-exist").exists());
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 0);
    let serialized = serde_json::to_string(&binding).unwrap();
    for private in [
        "entry.sh",
        "/bin/sh",
        "MODE",
        "frozen",
        "ROLE",
        "read-only",
        world.worktree.to_str().unwrap(),
    ] {
        assert!(!serialized.contains(private));
    }
    let mut wrong = world.caller.clone();
    wrong.uid += 1;
    assert_eq!(
        preview(request.clone(), &wrong).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    wrong = world.caller.clone();
    wrong.via_edge = true;
    assert_eq!(
        preview(request.clone(), &wrong).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    for name in ["compile", "subset", "unknown"] {
        let mut invalid = request.clone();
        invalid["check"] = name.into();
        assert!(preview(invalid, &world.caller).is_err());
    }
    for (field, claim) in [
        ("role", serde_json::json!("collect")),
        ("host", serde_json::json!(1)),
    ] {
        let mut invalid = request.clone();
        invalid[field] = claim;
        assert!(serde_json::from_value::<PreviewTestCapacity>(invalid).is_err());
    }
    for (field, value) in [
        ("tier", serde_json::json!("development")),
        ("check", serde_json::json!("other")),
        ("checks", serde_json::json!(["collect"])),
        ("checks", serde_json::json!(["collect", "other"])),
    ] {
        let mut changed = request.clone();
        changed[field] = value;
        assert_ne!(
            preview(changed, &world.caller).unwrap().binding_digest,
            binding.binding_digest
        );
    }
    for change in [
        config.replace("frozen", "changed"),
        config.replace("read-only", "write"),
        config.replace("entry.sh", "new-entry.sh"),
    ] {
        std::fs::write(&declaration, change).unwrap();
        assert_ne!(
            preview(request.clone(), &world.caller)
                .unwrap()
                .binding_digest,
            binding.binding_digest
        );
    }
    // The resolved executable can change without altering a single byte
    // of the command, PATH, config or source checkout.
    let tools = tempfile::tempdir().unwrap();
    let binary = tools.path().join("reviewed-tool");
    let command = config
        .replace(
            r#"env={ROLE="read-only"}"#,
            &format!(
                r#"env={{ROLE="read-only",PATH="{}:/usr/bin:/bin"}}"#,
                tools.path().display()
            ),
        )
        .replacen(
            r#"command=["/bin/sh","entry.sh"]"#,
            r#"command=["reviewed-tool"]"#,
            1,
        );
    std::fs::write(&declaration, command).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", &binary).unwrap();
    let initial = preview(request.clone(), &world.caller).unwrap();
    std::fs::remove_file(&binary).unwrap();
    std::os::unix::fs::symlink("/usr/bin/false", &binary).unwrap();
    let replaced = preview(request.clone(), &world.caller).unwrap();
    assert_eq!(initial.source_digest, replaced.source_digest);
    assert_eq!(initial.config_digest, replaced.config_digest);
    assert!(
        initial.binding_digest != replaced.binding_digest,
        "a different executable was approved"
    );
    std::fs::write(&declaration, config).unwrap();
    std::fs::write(&entry, "echo changed\n").unwrap();
    assert_ne!(
        preview(request.clone(), &world.caller)
            .unwrap()
            .binding_digest,
        binding.binding_digest
    );
    std::fs::write(&entry, "echo reviewed > should-not-exist\n").unwrap();
    let started = world.start();
    assert_eq!(preview(request, &world.caller).unwrap(), binding);
    assert_eq!(status(&world)["run_id"], started.run_id);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
}

fn plan(world: &LifecycleWorld) -> ExecutionPlan {
    let path = world
        .worktree
        .join(".devcoordinator/test/current/check-plan.json");
    ExecutionPlan::from_json(&std::fs::read(path).unwrap()).unwrap()
}

fn status(world: &LifecycleWorld) -> serde_json::Value {
    serde_json::to_value(
        world
            .lifecycle
            .status(world.worktree.to_str().unwrap(), &world.caller)
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn live_status_accounts_for_time_spent_waiting_at_the_broker() {
    let world = LifecycleWorld::new();
    let path = world.worktree.join(".devcoordinator.toml");
    let mut definition = std::fs::read_to_string(&path).unwrap();
    definition.push_str(
        r#"
[[test.all.check]]
name="suite"
tier="release"
case_command=["true"]
cases=[{id="first",args=[]},{id="second",args=[]}]
"#,
    );
    std::fs::write(path, definition).unwrap();
    let started = world.start();
    let broker = &world.capacity;
    broker.set_cap(Some(1), "fixture").unwrap();
    broker.register_run("building", world.caller.uid).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (shutdown, receive) = tokio::sync::watch::channel(false);
        let (ready, ready_wait) = tokio::sync::oneshot::channel();
        let serving = broker.clone();
        let server =
            tokio::spawn(async move { serving.serve_with_readiness(receive, Some(ready)).await });
        timeout(Duration::from_secs(5), ready_wait)
            .await
            .unwrap()
            .unwrap();
        let provider = Arc::new(UnixPermitProvider::new(broker.socket_path()).unwrap());
        let held = provider
            .acquire(PermitRequest {
                run_id: "building".into(),
                leaf_id: "compile".into(),
            })
            .await
            .unwrap();
        let executor = Executor::new(plan(&world), provider, Cancellation::default()).unwrap();
        let mut observations = executor.subscribe_progress();
        let running = tokio::spawn(executor.run());
        timeout(Duration::from_secs(5), async {
            observations
                .wait_for(|report| {
                    report.as_ref().is_some_and(|report| {
                        report.checks[0]
                            .execution
                            .as_ref()
                            .is_some_and(|row| row.waiting == 1)
                            && report.checks[1]
                                .execution
                                .as_ref()
                                .is_some_and(|row| row.waiting == 2)
                    })
                })
                .await
                .unwrap();
            while broker.snapshot().unwrap().waiting != 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let first = status(&world);
        tokio::time::sleep(Duration::from_millis(55)).await;
        let second = status(&world);
        drop(held);
        let result = timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result.status, RunStatus::Passed);
        broker.unregister_run("building").unwrap();
        shutdown.send(true).unwrap();
        server.await.unwrap().unwrap();
        let check = &second["checks"][0];
        let execution = &check["execution"];
        assert_eq!(execution["waiting"], 1);
        assert_eq!(execution["executing"], 0);
        assert!(execution["started_at_epoch_ms"].is_null());
        let age = execution["capacity_wait_ms"].as_u64().unwrap();
        let initial_age = first["checks"][0]["execution"]["capacity_wait_ms"]
            .as_u64()
            .unwrap();
        assert!(
            age >= initial_age + 50,
            "queue age did not advance: {initial_age} → {age}"
        );
        assert_eq!(check["admission"]["location"], "local");
        assert_eq!(check["admission"]["reason"], "administrator_cap");
        let suite = &second["checks"][1];
        let mut positions = vec![check["admission"]["queue_position"].as_u64().unwrap()];
        let mut ages = Vec::new();
        for case in suite["cases"].as_array().unwrap() {
            let admission = &case["admission"];
            let age = admission["wait_ms"].as_u64().unwrap();
            assert!(age >= 50);
            assert_eq!(case["execution"]["capacity_wait_ms"], age);
            assert!(case["execution"]["started_at_epoch_ms"].is_null());
            positions.push(admission["queue_position"].as_u64().unwrap());
            ages.push(age);
        }
        positions.sort_unstable();
        assert_eq!(positions, [1, 2, 3]);
        assert_eq!(
            suite["execution"]["capacity_wait_ms"],
            ages.iter().sum::<u64>()
        );
        assert_eq!(suite["admission"]["wait_ms"], *ages.iter().max().unwrap());
    });
    world.systemd.finish(&started.unit);
    let terminal = world.wait_status(TestStatus::Passed);
    let check = &terminal.checks.unwrap()[0];
    assert!(check.execution.as_ref().unwrap().capacity_wait_ms >= 50);
}
