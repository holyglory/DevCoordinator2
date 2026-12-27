//! Exercise the real CLI and passive wait implementation against the same
//! isolated lifecycle as the launch tests. Only the test process and container
//! adapters are simulated. No live daemon socket is read or written.
use super::*;
use devcoordinator2_api::ProtocolError;
use devcoordinator2_control::control_plane::ControlPlane;
use devcoordinator2_control::daemon::{
    App, DaemonEndpoint, DeferredOperation, OperationExecutor, WaitContext,
};
use serde_json::{Value, json};
use std::sync::mpsc;

#[cfg(target_os = "linux")]
#[path = "supervised.rs"]
mod supervised;

struct ObservedPlane {
    tests: TestLifecycle,
    plane: ControlPlane,
    observed: mpsc::Sender<(String, Value)>,
}

impl OperationExecutor for ObservedPlane {
    fn with_supervised_input(
        &self,
        input: devcoordinator2_executor_core::supervised::Handoff,
    ) -> Option<Arc<dyn OperationExecutor>> {
        Some(Arc::new(Self {
            tests: self.tests.with_supervised_input(input),
            plane: self.plane.clone(),
            observed: self.observed.clone(),
        }))
    }
    fn execute(
        &self,
        operation: &str,
        params: Value,
        caller: &Caller,
    ) -> Result<Value, ProtocolError> {
        self.observed
            .send((operation.into(), params.clone()))
            .unwrap();
        let reply = match operation {
            "test.start" => self
                .tests
                .start(serde_json::from_value(params).unwrap(), caller)?,
            "test.retry" => self
                .tests
                .retry(serde_json::from_value(params).unwrap(), caller)?,
            _ => return self.plane.execute(operation, params, caller),
        };
        Ok(serde_json::to_value(reply).unwrap())
    }

    fn defer(
        &self,
        operation: &str,
        params: Value,
        caller: &Caller,
        wait: WaitContext,
    ) -> Option<Result<DeferredOperation, ProtocolError>> {
        let result = self.plane.defer(operation, params.clone(), caller, wait);
        self.observed.send((operation.into(), params)).unwrap();
        result
    }
}

fn command(world: &LifecycleWorld) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_devcoordinator2"));
    command
        .current_dir(&world.worktree)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "DEVCOORDINATOR2_INSTANCE_ENV",
            world._temporary.path().join("absent.env"),
        )
        .env("DEVCOORDINATOR2_SOCKET", &world.config.socket_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

fn cli(world: &LifecycleWorld, operation: &str, mut params: Value) -> std::process::Child {
    if params["path"].is_null() {
        params["path"] = json!(world.worktree);
    }
    command(world)
        .args([
            "call",
            operation,
            "--client",
            "human",
            "--format",
            "json",
            "--params",
            &params.to_string(),
        ])
        .spawn()
        .unwrap()
}

fn deadline_after(delta: time::Duration) -> String {
    (OffsetDateTime::now_utc() + delta)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

struct Probe {
    runtime: tokio::runtime::Runtime,
    app: Arc<App>,
    calls: mpsc::Receiver<(String, Value)>,
}

impl Probe {
    fn new(world: &LifecycleWorld) -> Self {
        Self::with_database(world, world.database.clone())
    }

    fn with_database(world: &LifecycleWorld, database: Database) -> Self {
        let (observed, calls) = mpsc::channel();
        let observer = ControlPlane::with_adapters(
            world.config.clone(),
            database,
            Arc::new(|_: &devcoordinator2_control::access::RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap();
        let app = Arc::new(
            App::with_executor(
                None,
                Arc::new(ObservedPlane {
                    tests: world.lifecycle.clone(),
                    plane: observer,
                    observed,
                }),
            )
            .with_fixture_verifier(Path::new(env!("CARGO_BIN_EXE_devcoordinator2"))),
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        Self {
            runtime,
            app,
            calls,
        }
    }

    fn serve(
        &self,
        world: &LifecycleWorld,
    ) -> (
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let endpoint = self
            .runtime
            .block_on(DaemonEndpoint::bind(&world.config.socket_path))
            .unwrap();
        let (stop, mut shutdown) = tokio::sync::watch::channel(false);
        let app = self.app.clone();
        let server = self
            .runtime
            .spawn(async move { endpoint.serve(&mut shutdown, app).await });
        (stop, server)
    }

    fn next(&self, operation: &str) -> Value {
        let (name, args) = self
            .calls
            .recv_timeout(Duration::from_secs(15))
            .expect("the client must continue the original request");
        assert_eq!(name, operation);
        args
    }
}

#[test]
fn storage_history_cli_returns_retained_receipts_or_a_timely_read_diagnostic() {
    use devcoordinator2_control::database::Lane;
    let world = LifecycleWorld::new();
    // Retired artifacts need no current catalogue row. Several steps can
    // reference one permanent job without creating more history entries.
    world
        .database
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,
                    caller_uid,job_json,request_json,created_at_ms)
             SELECT id,'cleanup','completed',id,'digest','fixture',1,
                 jsonb_build_object('job_id',id,'kind','cleanup','state','completed',
                    'created_at_ms',at_ms,'started_at_ms',at_ms,'completed_at_ms',at_ms+1,
                    'actor','fixture','plan_id','plan-'||id,'reclaimed_bytes',64,
                    'receipts',jsonb_build_array(jsonb_build_object(
                        'artifact_id',artifact,'status','removed','measured_bytes_before',64,
                        'removed_at_ms',at_ms+1))),
                 '{}'::jsonb,at_ms
             FROM (VALUES ('ha',100,'retired'),('hb',200,'retired'),('hc',300,'other'),
                          ('hc2',400,'other'),('hd',400,'retired'),('he',400,'retired'),
                          ('hf',500,'other'))
                  AS jobs(id,at_ms,artifact);
             INSERT INTO storage_item_receipts(job_id,artifact_id,step,receipt_json)
             SELECT job_id,job_json#>>'{receipts,0,artifact_id}',step,job_json#>'{receipts,0}'
             FROM storage_jobs CROSS JOIN generate_series(1,2) AS steps(step)
             WHERE actor='fixture' AND kind='cleanup';",
            )?;
            Ok(())
        })
        .unwrap();
    let mut config = world.database.persistence().config().clone();
    config.pool_sizes.reads = 1;
    config.connection_timeout = Duration::from_secs(12);
    config.lock_timeout = Duration::from_secs(12);
    config.statement_timeout = Duration::from_secs(10);
    let database = Database::connect_existing(&config).unwrap();
    let probe = Probe::with_database(&world, database.clone());
    let (stop, server) = probe.serve(&world);
    let call = |params: Value| {
        let started = Instant::now();
        let output = command(&world)
            .args([
                "call",
                "storage.history",
                "--client",
                "human",
                "--format",
                "json",
                "--params",
                &params.to_string(),
            ])
            .output()
            .unwrap();
        let elapsed = started.elapsed();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(probe.next("storage.history"), params);
        assert_eq!(reply["protocol"], 3);
        assert_eq!(reply["ok"], output.status.success());
        (reply, elapsed)
    };
    let read = |params: Value, ids: &[&str], next: Value| {
        let (reply, _) = call(params);
        assert_eq!(reply["ok"], true, "{reply}");
        let data = &reply["data"];
        assert_eq!(data["next_before_ms"], next);
        let jobs = data["jobs"].as_array().unwrap();
        assert_eq!(
            jobs.iter()
                .map(|j| j["job_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ids
        );
        for job in jobs {
            assert_eq!(job["receipts"][0]["status"], "removed");
            assert_eq!(job["receipts"][0]["measured_bytes_before"], 64);
            assert!(job.get("recovery").is_none());
        }
        data.clone()
    };
    let filtered = json!({"artifact_id":"retired","limit":2});
    let original = read(filtered.clone(), &["he", "hd"], json!(400));
    assert!(original.get("next_before_job_id").is_none());
    // Use only the cursor the real CLI returns. Multiple steps in one job
    // must not duplicate it, even when three jobs share a millisecond.
    for (mut params, expected) in [
        (
            json!({"artifact_id":"retired","limit":1}),
            vec!["he", "hd", "hb", "ha"],
        ),
        (
            json!({"limit":1}),
            vec!["hf", "he", "hd", "hc2", "hc", "hb", "ha"],
        ),
        (
            json!({"limit":3}),
            vec!["hf", "he", "hd", "hc2", "hc", "hb", "ha"],
        ),
    ] {
        let mut seen = Vec::new();
        loop {
            let (reply, _) = call(params.clone());
            assert_eq!(reply["ok"], true, "{reply}");
            let data = &reply["data"];
            let jobs = data["jobs"].as_array().unwrap();
            assert!(!jobs.is_empty());
            seen.extend(
                jobs.iter()
                    .map(|job| job["job_id"].as_str().unwrap().to_owned()),
            );
            assert!(seen.len() <= expected.len());
            let Some(ms) = data["next_before_ms"].as_u64() else {
                assert!(data.get("next_before_job_id").is_none());
                break;
            };
            params["before_ms"] = json!(ms);
            if let Some(id) = data.get("next_before_job_id") {
                assert_eq!(ms, 400);
                assert_eq!(id, &jobs.last().unwrap()["job_id"]);
                params["before_job_id"] = id.clone();
            } else {
                params.as_object_mut().unwrap().remove("before_job_id");
            }
        }
        assert_eq!(
            seen, expected,
            "history must retain every job across a split tie"
        );
    }
    read(
        json!({"artifact_id":"retired","before_ms":400,"limit":2}),
        &["hb", "ha"],
        Value::Null,
    );
    read(json!({"artifact_id":"missing","limit":2}), &[], Value::Null);
    read(
        json!({"limit":3,"before_ms":400}),
        &["hc", "hb", "ha"],
        Value::Null,
    );
    read(
        json!({"before_ms":u64::MAX,"limit":2}),
        &["hf", "he"],
        json!(400),
    );
    read(json!({"before_ms":0,"limit":1}), &[], Value::Null);
    for params in [
        json!({"before_job_id":"he"}),
        json!({"before_ms":u64::MAX,"before_job_id":"he"}),
        json!({"before_ms":400,"before_job_id":""}),
        json!({"before_ms":400,"before_job_id":"bad\nvalue"}),
        json!({"before_ms":400,"before_job_id":"invalid/identifier"}),
        json!({"before_ms":400,"before_job_id":"x".repeat(129)}),
    ] {
        let (reply, _) = call(params);
        assert_eq!(reply["error"]["code"], "params_invalid");
        assert_eq!(reply["error"]["message"], "invalid_storage_history_cursor");
    }
    let diagnostic = |(reply, elapsed): (Value, Duration), reason: &str| {
        eprintln!(
            "retained history diagnostic {reason} in {} ms",
            elapsed.as_millis()
        );
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"]["code"], "storage_unavailable");
        assert_eq!(reply["error"]["message"], reason);
        assert!(elapsed < Duration::from_secs(10));
        let advice = &reply["error"]["recovery"];
        assert_eq!(advice["retryable"], true);
        assert_eq!(advice["waitable"], false);
        assert_eq!(advice["options"].as_array().unwrap().len(), 1);
        assert_eq!(advice["options"][0]["operation"], "storage.history");
        assert!(advice["options"][0]["target"].is_null());
        assert!(!reply.to_string().contains("retired"));
    };
    let writer = world.database.persistence().acquire(Lane::Write).unwrap();
    let lock = writer.unchecked_transaction().unwrap();
    lock.execute_batch("LOCK TABLE storage_item_receipts IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    diagnostic(call(filtered.clone()), "storage_history_timeout");
    // The sole reader waits for the same table. Its lock timeout releases
    // the pool slot. Starting a new six-second budget at that point would
    // miss the client's ten-second window.
    let held = database.persistence().acquire(Lane::Read).unwrap();
    let release = std::thread::spawn(move || {
        let reader = held.unchecked_transaction().unwrap();
        reader.execute_batch("SET LOCAL lock_timeout=4500").unwrap();
        let failure = reader
            .execute_batch("SELECT 1 FROM storage_item_receipts LIMIT 1")
            .expect_err("the other reader must wait for the receipt table");
        assert!(failure.is_timeout());
        reader.rollback().unwrap();
    });
    let delayed = call(filtered.clone());
    release.join().unwrap();
    diagnostic(delayed, "storage_history_timeout");
    // A global page never needs the artifact receipt table.
    read(json!({"limit":3}), &["hf", "he", "hd"], json!(400));
    lock.rollback().unwrap();
    let held = database.persistence().acquire(Lane::Read).unwrap();
    let delayed = call(filtered.clone());
    drop(held);
    diagnostic(delayed, "storage_database_unavailable");
    assert_eq!(read(filtered, &["he", "hd"], json!(400)), original);
    stop.send(true).unwrap();
    probe.runtime.block_on(server).unwrap().unwrap();
}

#[test]
fn cli_preserves_retry_through_a_restarted_wait_and_a_changed_slot_owner() {
    let world = LifecycleWorld::new();
    let probe = Probe::new(&world);
    let runtime = &probe.runtime;
    let next = |operation| probe.next(operation);
    let serve = || probe.serve(&world);
    let (stop, server) = serve();

    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let origin = world.start();
    world.systemd.finish(&origin.unit);
    world.wait_status(TestStatus::Failed);
    let owner = world.start_selection(json!({"checks":["unit"]})).unwrap();
    let deadline = deadline_after(time::Duration::seconds(60));
    let params =
        json!({"run_id":origin.run_id, "check":"unit", "test":"all", "deadline_at":deadline});
    let child = cli(&world, "test.retry", params);
    let mut first = next("test.retry");
    first["expected_worktree_id"] = json!(owner.worktree_id);
    let wait = next("test.wait");
    assert_eq!(wait["run_id"], owner.run_id);
    assert_eq!(wait["deadline_at"], deadline);
    // A disconnected observer reconnects to the same run. It cannot
    // resubmit the mutation until the wait observes a terminal or changed ID.
    stop.send(true).unwrap();
    runtime.block_on(server).unwrap().unwrap();
    let (stop, server) = serve();
    assert_eq!(next("test.wait"), wait);
    let successor = world.replace(&owner);
    assert_eq!(next("test.retry"), first);
    let wait = next("test.wait");
    assert_eq!(wait["run_id"], successor.run_id);
    assert_eq!(wait["deadline_at"], deadline);
    std::fs::write(world.worktree.join("NOTES.md"), "edit while waiting").unwrap();
    world.systemd.finish(&successor.unit);
    assert_eq!(next("test.retry"), first);
    let output = child.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{answer}");
    let launched = &answer["data"];
    assert_eq!(launched["proof"], "selected");
    assert_eq!(launched["selection"], json!(["unit"]));
    assert_eq!(launched["fresh_from_run_id"], origin.run_id);
    assert_eq!(launched["readiness_eligible"], false);
    assert!(launched["superseded_run_id"].is_null());
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 4);
    world.systemd.finish(launched["unit"].as_str().unwrap());
    world.wait_status(TestStatus::Passed);
    stop.send(true).unwrap();
    runtime.block_on(server).unwrap().unwrap();
}

#[test]
fn cli_cancels_or_preserves_the_original_test_through_contention_and_drain() {
    use super::run_selection::TWO_CHECKS;
    use devcoordinator2_control::test_admission::{begin_drain, end_drain};
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    std::fs::write(&config, TWO_CHECKS).unwrap();
    let owner = world.start();
    let probe = Probe::new(&world);
    let (stop, server) = probe.serve(&world);
    let start = |mut args: Value| {
        args["checks"] = json!(["other"]);
        cli(&world, "test.start", args)
    };
    let failure = |child: std::process::Child| {
        let output = child.wait_with_output().unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(!output.status.success(), "{reply}");
        reply["error"].clone()
    };
    let immediate = start(json!({"wait_for_slot":false}));
    assert_eq!(probe.next("test.start")["wait_for_slot"], false);
    let refused = failure(immediate);
    assert_eq!(refused["code"], "worktree_busy");
    assert_eq!(refused["recovery"]["run_id"], owner.run_id);

    let deadline = deadline_after(time::Duration::seconds(3));
    let expired = start(json!({"deadline_at":deadline}));
    assert_eq!(probe.next("test.start")["deadline_at"], deadline);
    assert_eq!(probe.next("test.wait")["deadline_at"], deadline);
    assert_eq!(failure(expired)["code"], "wait_deadline_reached");

    let mut cancelled = start(json!({}));
    let deadline = probe.next("test.start")["deadline_at"].clone();
    assert!(deadline.is_string());
    assert_eq!(probe.next("test.wait")["deadline_at"], deadline);
    cancelled.kill().unwrap();
    cancelled.wait().unwrap();
    assert_eq!(world.wait_status(TestStatus::Running).run_id, owner.run_id);

    let deadline = deadline_after(time::Duration::seconds(60));
    let child = start(json!({"deadline_at":deadline,"timed_checks":["other"]}));
    let mut original = probe.next("test.start");
    assert_eq!(original["timed_checks"], json!(["other"]));
    assert_eq!(probe.next("test.wait")["run_id"], owner.run_id);
    let lease = begin_drain(
        world.config.socket_path.parent().unwrap(),
        "fixture upgrade",
    )
    .unwrap();
    // Both names offer "other" after this edit. Following the new default
    // would silently change which command was requested.
    let mut updated = TWO_CHECKS.replace("schema = 2", "schema = 2\n[test]\ndefault=\"new\"");
    updated.push_str("[[test.new.check]]\nname=\"other\"\ntier=\"release\"\ncommand=[\"false\"]\n");
    std::fs::write(config, updated).unwrap();
    world.systemd.finish(&owner.unit);
    original["test"] = json!("all");
    original["expected_worktree_id"] = json!(owner.worktree_id);
    assert_eq!(probe.next("test.start"), original);
    assert_eq!(probe.next("test.admission.wait")["deadline_at"], deadline);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
    end_drain(&lease).unwrap();
    assert_eq!(probe.next("test.start"), original);
    let output = child.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{answer}");
    let launched = &answer["data"];
    assert_eq!(launched["test"], "all");
    assert_eq!(launched["selection"], json!(["other"]));
    assert_eq!(launched["timed_checks"], json!(["other"]));
    assert_eq!(launched["proof"], "selected");
    assert_eq!(launched["readiness_eligible"], false);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
    world.systemd.finish(launched["unit"].as_str().unwrap());
    world.wait_status(TestStatus::Passed);
    stop.send(true).unwrap();
    probe.runtime.block_on(server).unwrap().unwrap();
    assert!(probe.calls.try_recv().is_err());
}

#[test]
fn cli_refuses_a_rebound_path_after_a_run_wait_or_an_early_recovery_drain() {
    use devcoordinator2_control::test_admission::{begin_drain, end_drain};
    use std::os::unix::fs::symlink;
    let world = LifecycleWorld::new();
    let owner = world.start();
    let (other_path, other) = world.start_other();
    assert_ne!(other.worktree_id, owner.worktree_id);
    world.systemd.finish(&other.unit);
    world.wait_status_at(&other_path, TestStatus::Passed);
    let alias = world._temporary.path().join("current-checkout");
    let retarget = |path: &std::path::Path| {
        let pending = alias.with_extension("next");
        symlink(path, &pending).unwrap();
        std::fs::rename(pending, &alias).unwrap();
    };
    let probe = Probe::new(&world);
    let (stop, server) = probe.serve(&world);
    let request = || {
        cli(
            &world,
            "test.start",
            json!({
                "path":alias,"checks":["unit"],"deadline_at":deadline_after(time::Duration::seconds(60))
            }),
        )
    };
    let answer = |child: std::process::Child| {
        let output = child.wait_with_output().unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        if let Some(unit) = reply["data"]["unit"].as_str() {
            world.systemd.finish(unit);
            world.wait_status_at(&other_path, TestStatus::Passed);
        }
        reply
    };

    retarget(&world.worktree);
    let waiting = request();
    assert_eq!(probe.next("test.start")["path"], json!(alias));
    assert_eq!(probe.next("test.wait")["run_id"], owner.run_id);
    retarget(&other_path);
    world.systemd.finish(&owner.unit);
    world.wait_status(TestStatus::Passed);
    let resumed = probe.next("test.start");
    assert_eq!(resumed["expected_worktree_id"], owner.worktree_id);
    let conflict = answer(waiting);
    assert_eq!(conflict["error"]["code"], "configuration_conflict");
    assert_eq!(conflict["error"]["recovery"]["state"], "worktree_changed");
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);

    // Startup recovery refuses before the daemon can resolve a registered
    // identity. The passive observer sees the same runtime's drain lease.
    retarget(&world.worktree);
    world.lifecycle.defer_recovery();
    let lease = begin_drain(
        world.config.socket_path.parent().unwrap(),
        "fixture recovery",
    )
    .unwrap();
    let pending = request();
    assert!(probe.next("test.start")["expected_worktree_id"].is_null());
    probe.next("test.admission.wait");
    retarget(&other_path);
    world.lifecycle.recover().unwrap();
    end_drain(&lease).unwrap();
    let early = answer(pending);
    stop.send(true).unwrap();
    probe.runtime.block_on(server).unwrap().unwrap();
    assert_eq!(early["error"]["code"], "configuration_conflict");
    assert_eq!(early["error"]["recovery"]["state"], "worktree_changed");
    assert!(probe.calls.try_recv().is_err());
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
}

#[test]
fn mcp_retains_the_original_failed_check_and_known_tree_through_a_registration_lock() {
    use devcoordinator2_control::persistence::Lane;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let world = LifecycleWorld::new();
    let failed = world.failed_origin();
    let probe = Probe::new(&world);
    let (stop, server) = probe.serve(&world);
    let owner = world.database.persistence().acquire(Lane::Write).unwrap();
    let held = owner.unchecked_transaction().unwrap();
    held.query_row(
        "SELECT pg_advisory_xact_lock(29162844963183719)",
        [],
        |_| Ok(()),
    )
    .unwrap();
    let deadline = deadline_after(time::Duration::seconds(60));
    let args =
        json!({"path":world.worktree,"run_id":failed.run_id,"check":"unit","deadline_at":deadline});
    let mut candidate = tokio::process::Command::from(command(&world));
    let request_args = args.clone();
    let call = probe.runtime.spawn(async move {
        tokio::time::timeout(Duration::from_secs(60), async {
            let mut child = candidate
                .arg("mcp")
                .stdin(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
            let initialize = json!({
                "jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2024-11-05","capabilities":{},
                    "clientInfo":{"name":"lifecycle-fixture","version":"1"}
                }
            });
            input
                .write_all(format!("{initialize}\n").as_bytes())
                .await
                .unwrap();
            let initialized: Value =
                serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(initialized["id"], 1);
            assert!(initialized.get("error").is_none());
            let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
            let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                "name":"call_operation","arguments":{"operation":"test.retry","params":request_args}
            }});
            input
                .write_all(format!("{ready}\n{request}\n").as_bytes())
                .await
                .unwrap();
            loop {
                let line = output.next_line().await.unwrap().unwrap();
                let result: Value = serde_json::from_str(&line).unwrap();
                if result["id"] == 2 {
                    child.kill().await.unwrap();
                    break result;
                }
            }
        })
        .await
        .unwrap()
    });
    assert_eq!(probe.next("test.retry"), args);
    let mut pinned = args;
    pinned["expected_worktree_id"] = json!(failed.worktree_id);
    let attempted = probe.next("test.retry");
    held.rollback().unwrap();
    let response = probe.runtime.block_on(call).unwrap();
    assert!(response.get("error").is_none(), "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    let retry = &response["result"]["structuredContent"];
    assert_eq!(retry["origin_run_id"], failed.run_id);
    assert_eq!(retry["proof"], "retry");
    assert_eq!(retry["readiness_eligible"], false);
    assert_eq!(retry["selection"], json!(["unit"]));
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
    world.systemd.finish(retry["unit"].as_str().unwrap());
    world.wait_status(TestStatus::Passed);
    stop.send(true).unwrap();
    probe.runtime.block_on(server).unwrap().unwrap();
    assert_eq!(attempted, pinned);
}
