//! A governed command uses the actual executor, report file, Unix capacity
//! transport and service projection. Only the system manager is simulated.

use super::*;
use devcoordinator2_executor_core::{
    Cancellation, Executor, PermitProvider, PermitRequest, UnixPermitProvider,
};
use tokio::time::timeout;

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
[[test.all.check]]
name="collect"
tier="development"
env={ROLE="read-only"}
command=["/bin/sh","entry.sh"]
[[test.all.check]]
name="other"
tier="development"
command=["/bin/sh","entry.sh"]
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
