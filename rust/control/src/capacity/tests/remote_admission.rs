//! The native systemd scenario proves a real approval. Exercise transitions
//! that require deterministic pressure samples, a frozen verifier, forged
//! Unix clients and exact disconnect timing here.

use super::*;
use crate::capacity::remote::RemoteRun;
use devcoordinator2_api::results::RemoteRole::{Collect, Execute};
use std::os::unix::fs::MetadataExt;

struct Client {
    socket: UnixStream,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Client {
    async fn submit(broker: &CapacityBroker, check: &str, digest: Option<&str>) -> Self {
        let (mut socket, peer) = UnixStream::pair().unwrap();
        let server = broker.clone();
        let server = tokio::spawn(async move { server.serve_connection(peer).await });
        let mut json = serde_json::json!({
            "schema":1,"action":"acquire","run_id":"verified","leaf_id":check,
        });
        if let Some(value) = digest {
            json["plan_digest"] = value.into();
        }
        let mut bytes = serde_json::to_vec(&json).unwrap();
        bytes.push(b'\n');
        socket.write_all(&bytes).await.unwrap();
        Self { socket, server }
    }

    async fn accepted(broker: &CapacityBroker, check: &str) -> Self {
        Self::submit(broker, check, Some(&"a".repeat(64))).await
    }

    async fn status(&mut self, expected: &str) {
        let response = timeout(Duration::from_secs(3), read_line(&mut self.socket))
            .await
            .unwrap()
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(result["status"], expected);
        assert!(result.get("role").is_none() && result.get("host").is_none());
    }

    async fn disconnect(self) {
        drop(self.socket);
        timeout(Duration::from_secs(3), self.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn wait_for(broker: &CapacityBroker, predicate: impl Fn(&State) -> bool) {
    timeout(Duration::from_secs(3), async {
        loop {
            let notified = broker.inner.notify.notified();
            if predicate(&broker.state().unwrap()) {
                return;
            }
            notified.await;
        }
    })
    .await
    .expect("expected broker transition");
}

async fn verification_started(
    reads: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    check: &str,
) {
    let observed = timeout(Duration::from_secs(3), reads.recv()).await.unwrap();
    assert_eq!(observed.as_deref(), Some(check));
}

fn register(
    broker: &CapacityBroker,
    verify: impl Fn(&str, u32, &AtomicBool) -> Decision + Send + Sync + 'static,
) {
    let exe = std::fs::metadata("/proc/self/exe").unwrap();
    let uid = rustix::process::getuid().as_raw();
    broker.register_run("verified", uid).unwrap();
    broker
        .register_remote_run(
            "verified",
            RemoteRun::new(
                [
                    ("one", 1, Execute),
                    ("two", 2, Execute),
                    ("three", 3, Execute),
                    ("same-host", 1, Collect),
                    ("other", 4, Collect),
                    ("next", 5, Collect),
                    ("invalid", 6, Collect),
                    ("withdrawn", 7, Collect),
                ]
                .into_iter()
                .map(|(check, host, role)| {
                    (
                        check.to_owned(),
                        Route {
                            host,
                            role,
                            cost: None,
                        },
                    )
                })
                .collect(),
                rustix::process::getgid().as_raw(),
                (exe.dev(), exe.ino()),
                "a".repeat(64),
                Arc::new(verify),
            ),
        )
        .unwrap();
}

#[tokio::test]
async fn local_socket_backlog_uses_idle_cores_without_losing_grants_to_a_cpu_spike() {
    let root = tempdir().unwrap();
    let clock = Arc::new(ManualMonotonic::new());
    let db = Database::open(root.path().join("db")).unwrap();
    let broker = make_broker(db.clone(), root.path().join("capacity.sock"), clock.clone());
    broker.state().unwrap().learned = 2;
    broker
        .register_run("verified", rustix::process::getuid().as_raw())
        .unwrap();
    let mut clients = Vec::new();
    for leaf in ["one", "two", "three", "four", "five"] {
        clients.push(Client::submit(&broker, leaf, None).await);
    }
    wait_for(&broker, |state| state.local_waiting() == 3).await;
    for _ in 0..2 {
        clock.advance(15);
        broker.record_sample(Some(40.), Some(30.));
    }
    let snapshot = broker.snapshot().unwrap();
    assert_eq!((snapshot.active, snapshot.waiting), (4, 1));
    for _ in 0..12 {
        clock.advance(15);
        broker.record_sample(Some(100.), Some(30.));
        assert!(!broker.snapshot().unwrap().paused);
    }
    clock.advance(14);
    broker.record_sample(Some(100.), Some(30.));
    assert!(!broker.snapshot().unwrap().paused);
    for _ in 0..2 {
        clock.advance(15);
        broker.record_sample(Some(96.), Some(30.));
    }
    let snapshot = broker.snapshot().unwrap();
    assert_eq!((snapshot.active, snapshot.waiting), (5, 0));
    for mut client in clients {
        client.status("granted").await;
        client.disconnect().await;
    }
    broker.unregister_run("verified").unwrap();
    let restarted = make_broker(db, root.path().join("restart.sock"), clock);
    assert_eq!(restarted.snapshot().unwrap().learned_capacity, 5);
}

#[tokio::test]
async fn separate_coordination_limits_share_the_cap_pressure_ownership_and_fair_turns() {
    let root = tempdir().unwrap();
    let clock = Arc::new(ManualMonotonic::new());
    let broker = make_broker(
        Database::open(root.path().join("db")).unwrap(),
        root.path().join("capacity.sock"),
        clock.clone(),
    );
    register(&broker, |check, pid, _| {
        assert_eq!(pid, std::process::id());
        match check {
            "invalid" => Decision::Deny,
            "withdrawn" => Decision::Ordinary,
            _ => Decision::Approved,
        }
    });
    let uid = rustix::process::getuid().as_raw();
    broker.register_run("build", uid).unwrap();
    let mut builds = (0..8)
        .map(|_| claim_native(&broker, broker.enqueue("build", "compile", uid).unwrap()))
        .collect::<Vec<_>>();
    let local = broker.enqueue("build", "local", uid).unwrap();
    for digest in [None, Some("b".repeat(64))] {
        let mut forged = Client::submit(&broker, "one", digest.as_deref()).await;
        forged.status("denied").await;
        forged.disconnect().await;
    }
    let mut invalid = Client::accepted(&broker, "invalid").await;
    invalid.status("denied").await;
    invalid.disconnect().await;
    broker.set_cap(Some(10), "fixture").unwrap();
    let mut first = Client::accepted(&broker, "one").await;
    first.status("granted").await;
    let mut same = Client::accepted(&broker, "same-host").await;
    wait_for(&broker, |state| state.waiting() == 2).await;
    let mut second = Client::accepted(&broker, "two").await;
    second.status("granted").await;
    let mut third = Client::accepted(&broker, "three").await;
    let mut other = Client::accepted(&broker, "other").await;
    wait_for(&broker, |state| state.waiting() == 4).await;
    let cap = broker.snapshot().unwrap();
    assert_eq!(
        (cap.active, cap.waiting, cap.effective_capacity),
        (10, 4, 8)
    );
    let remote = cap.remote.unwrap();
    assert_eq!(
        (
            remote.executing,
            remote.waiting_for_execution,
            remote.waiting_for_collection
        ),
        (2, 1, 2)
    );
    broker.set_cap(None, "fixture").unwrap();
    other.status("granted").await;
    let closed = Client::accepted(&broker, "next").await;
    wait_for(&broker, |state| state.waiting() == 4).await;
    closed.disconnect().await;
    let snapshot = broker.snapshot().unwrap();
    assert_eq!((snapshot.active, snapshot.waiting), (11, 3));
    assert_eq!(snapshot.remote.unwrap().collecting, 1);
    // Saturation on a remote host cannot block a different host's
    // collection, and accepting it must not admit another local build.
    assert!(matches!(
        broker.take_outcome(local).unwrap(),
        Some(PendingOutcome::Waiting)
    ));
    broker.record_sample(Some(99.), Some(40.));
    for _ in 0..12 {
        clock.advance(15);
        broker.record_sample(Some(99.), Some(40.));
    }
    assert!(broker.snapshot().unwrap().paused);
    first.disconnect().await;
    other.disconnect().await;
    assert_eq!(broker.snapshot().unwrap().active, 9);
    broker.record_sample(Some(30.), Some(40.));
    assert!(broker.snapshot().unwrap().paused);
    broker.record_sample(Some(30.), Some(40.));
    third.status("granted").await;
    same.status("granted").await;
    let mut replay = Client::accepted(&broker, "one").await;
    replay.status("denied").await;
    replay.disconnect().await;
    broker.set_cap(Some(1), "fixture").unwrap();
    assert_eq!(
        broker.snapshot().unwrap().active,
        11,
        "lowering a cap cannot kill owners"
    );
    third.disconnect().await;
    second.disconnect().await;
    same.disconnect().await;
    let mut withdrawn = Client::accepted(&broker, "withdrawn").await;
    wait_for(&broker, |state| state.waiting() == 2).await;
    broker.record_sample(Some(25.), Some(91.));
    broker.set_cap(None, "fixture").unwrap();
    builds.pop();
    assert_eq!(broker.snapshot().unwrap().active, 7);
    broker.record_sample(Some(30.), Some(83.));
    broker.record_sample(None, Some(83.));
    broker.record_sample(Some(30.), Some(83.));
    assert!(broker.snapshot().unwrap().paused);
    broker.record_sample(Some(30.), Some(83.));
    // A withdrawn authorization rejoins ordinary work. It cannot consume
    // the local slot already due to an older contender.
    wait_for(&broker, |state| {
        state.local_waiting() == 1 && state.local_active() == 8
    })
    .await;
    let local = claim_native(&broker, local);
    drop(local);
    withdrawn.status("granted").await;
    assert_eq!(broker.snapshot().unwrap().remote.unwrap().collecting, 0);
    broker.unregister_run("verified").unwrap();
    withdrawn.disconnect().await;
    drop(builds);
    broker.unregister_run("build").unwrap();
    let status = broker.snapshot().unwrap();
    assert_eq!((status.active, status.waiting), (0, 0));
    assert!(status.remote.is_none());
}

#[tokio::test]
async fn remote_backlog_does_not_raise_auto_and_all_three_roles_rotate_under_a_cap() {
    let root = tempdir().unwrap();
    let clock = Arc::new(ManualMonotonic::new());
    let broker = make_broker(
        Database::open(root.path().join("db")).unwrap(),
        root.path().join("capacity.sock"),
        clock.clone(),
    );
    register(&broker, |_, _, _| Decision::Approved);
    let mut first = Client::accepted(&broker, "one").await;
    first.status("granted").await;
    let mut second = Client::accepted(&broker, "two").await;
    second.status("granted").await;
    let mut collection = Client::accepted(&broker, "same-host").await;
    let mut execution = Client::accepted(&broker, "three").await;
    wait_for(&broker, |state| state.waiting() == 2).await;
    for _ in 0..40 {
        clock.advance(15);
        broker.record_sample(Some(20.), Some(30.));
    }
    assert_eq!(broker.snapshot().unwrap().learned_capacity, 8);
    let uid = rustix::process::getuid().as_raw();
    broker.set_cap(Some(1), "fixture").unwrap();
    broker.register_run("build", uid).unwrap();
    let a = broker.enqueue("build", "first", uid).unwrap();
    let b = broker.enqueue("build", "second", uid).unwrap();
    first.disconnect().await;
    second.disconnect().await;
    let turn = claim_native(&broker, a);
    drop(turn);
    collection.status("granted").await;
    assert!(matches!(
        broker.take_outcome(b).unwrap(),
        Some(PendingOutcome::Waiting)
    ));
    collection.disconnect().await;
    execution.status("granted").await;
    assert!(matches!(
        broker.take_outcome(b).unwrap(),
        Some(PendingOutcome::Waiting)
    ));
    execution.disconnect().await;
    drop(claim_native(&broker, b));
    broker.unregister_run("verified").unwrap();
    broker.unregister_run("build").unwrap();
    let status = broker.snapshot().unwrap();
    assert_eq!((status.active, status.waiting), (0, 0));
}

#[tokio::test]
async fn cancellation_or_a_new_cap_while_checking_cannot_commit_a_stale_grant() {
    let root = tempdir().unwrap();
    let broker = make_broker(
        Database::open(root.path().join("db")).unwrap(),
        root.path().join("capacity.sock"),
        Arc::new(ManualMonotonic::new()),
    );
    let (observed, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let (release, latch) = std::sync::mpsc::channel();
    let latch = Mutex::new(latch);
    register(&broker, move |check, _, _| {
        observed.send(check.to_owned()).unwrap();
        latch
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Decision::Approved
    });
    let uid = rustix::process::getuid().as_raw();
    broker.register_run("build", uid).unwrap();
    let held = claim_native(&broker, broker.enqueue("build", "compile", uid).unwrap());
    let mut client = Client::accepted(&broker, "other").await;
    verification_started(&mut reads, "other").await;
    // The blocking verifier never holds the state lock.
    let cap = broker.set_cap(Some(1), "fixture").unwrap();
    assert_eq!((cap.active, cap.waiting), (1, 1));
    release.send(()).unwrap();
    wait_for(&broker, |state| state.remote.queued.len() == 1).await;
    drop(held);
    verification_started(&mut reads, "other").await;
    release.send(()).unwrap();
    client.status("granted").await;
    client.disconnect().await;

    let closed = Client::accepted(&broker, "one").await;
    verification_started(&mut reads, "one").await;
    closed.disconnect().await;
    assert_eq!(broker.snapshot().unwrap().waiting, 0);
    release.send(()).unwrap();
    let mut cancelled = Client::accepted(&broker, "two").await;
    verification_started(&mut reads, "two").await;
    broker.unregister_run("verified").unwrap();
    cancelled.status("denied").await;
    cancelled.disconnect().await;
    release.send(()).unwrap();
    let snapshot = broker.snapshot().unwrap();
    assert_eq!((snapshot.waiting, snapshot.active), (0, 0));
    broker.unregister_run("build").unwrap();

    // An outstanding source check cannot hold an executor open while
    // shutdown is draining the broker.
    let (observed, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let (release, latch) = std::sync::mpsc::channel();
    let latch = Mutex::new(latch);
    let (observed_cancel, cancellation) = tokio::sync::oneshot::channel();
    let observed_cancel = Mutex::new(Some(observed_cancel));
    register(&broker, move |check, _, cancelled| {
        observed.send(check.to_owned()).unwrap();
        latch
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        observed_cancel
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(cancelled.load(Ordering::Acquire))
            .unwrap();
        Decision::Approved
    });
    let mut during_stop = Client::accepted(&broker, "one").await;
    verification_started(&mut reads, "one").await;
    broker.stop();
    during_stop.status("denied").await;
    during_stop.disconnect().await;
    release.send(()).unwrap();
    assert!(
        timeout(Duration::from_secs(3), cancellation)
            .await
            .unwrap()
            .unwrap()
    );
    let state = broker.state().unwrap();
    assert_eq!((state.waiting(), state.active.len()), (0, 0));
    assert!(state.remote.runs.is_empty());
}

#[test]
fn destination_holds_survive_restart_and_respect_ready_local_requests() {
    use devcoordinator2_worker::{Demand, QueueItem};
    let root = tempdir().unwrap();
    let database = Database::open(root.path().join("db")).unwrap();
    let clock = Arc::new(ManualMonotonic::new());
    let make = || {
        make_broker(
            database.clone(),
            root.path().join("capacity.sock"),
            clock.clone(),
        )
    };
    let broker = make();
    let incoming = QueueItem {
        id: "external".into(),
        title: "test".into(),
        project: "shared".into(),
        origin: "sender".into(),
        local: false,
        phase: "waiting".into(),
        reason: String::new(),
        since: 0,
        demand: Demand {
            cores: 2,
            ..Default::default()
        },
    };
    broker.set_cap(Some(1), "fixture").unwrap();
    broker.register_run("local", 1000).unwrap();
    let active = claim_native(&broker, broker.enqueue("local", "build", 1000).unwrap());
    assert!(!broker.admit_incoming(incoming.clone()).unwrap());
    let waiting = broker.enqueue("local", "verify", 1000).unwrap();
    drop(active);
    assert!(!broker.admit_incoming(incoming.clone()).unwrap());
    drop(claim_native(&broker, waiting));
    assert!(broker.admit_incoming(incoming.clone()).unwrap());
    drop(broker);
    let broker = make();
    assert_eq!(broker.snapshot().unwrap().active, 1);
    broker.register_run("local", 1000).unwrap();
    let queued = broker.enqueue("local", "next", 1000).unwrap();
    assert_eq!(broker.execution_queue().unwrap()[0].phase, "waiting");
    assert_eq!(broker.snapshot().unwrap().waiting, 1);
    broker.sync_incoming(vec![]).unwrap();
    drop(claim_native(&broker, queued));
    broker.set_cap(Some(8), "fixture").unwrap();
    let mut quiet = incoming;
    quiet.demand.quiet = true;
    assert!(broker.admit_incoming(quiet).unwrap());
    let queued = broker.enqueue("local", "quiet", 1000).unwrap();
    assert_eq!(broker.snapshot().unwrap().waiting, 1);
    broker.sync_incoming(vec![]).unwrap();
    drop(claim_native(&broker, queued));
}

// Drive a real executor through a real broker and resident worker. Only the
// approval callback and the already reviewed transport executable are fixtures.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "supply candidate DEVCOORDINATOR2_TEST_WORKER"]
async fn transport_uses_the_worker_queue_without_occupying_a_local_slot_and_holds_on_failure() {
    use crate::{capacity::remote::Cost, execution::transport::Target};
    use devcoordinator2_executor_core::{
        Cancellation, Executor, UnixPermitProvider, source_digest,
    };
    use devcoordinator2_executor_protocol::{ExecutionPlan, RunStatus};
    use devcoordinator2_worker::Demand;
    let uid = rustix::process::getuid().as_raw();
    assert_ne!(uid, 0);
    let temp = tempdir().unwrap();
    let destination = temp.path().join("worker");
    let mut worker =
        tokio::process::Command::new(std::env::var_os("DEVCOORDINATOR2_TEST_WORKER").unwrap())
            .arg("serve")
            .arg("--root")
            .arg(&destination)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
    let worker_id = timeout(Duration::from_secs(8), async {
        loop {
            assert!(worker.try_wait().unwrap().is_none(), "test worker exited");
            if let Ok(bytes) = std::fs::read(destination.join("worker-data/config.json")) {
                let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                break config["id"].as_str().unwrap().to_string();
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .unwrap();
    let database = Database::open(temp.path().join("db")).unwrap();
    database.call(|c| {
        c.execute("INSERT INTO execution_hosts(name, target, owner_uid, worker_id) VALUES('local','fixture/unavailable',$1,'origin')", [uid])?;
        c.execute("INSERT INTO execution_hosts(name,target,owner_uid,worker_id,health) VALUES('runner',$1,$2,$3,jsonb_build_object('transport_claims',true))", crate::database::params![format!("fixture/{}", destination.display()),uid,worker_id])?;
        Ok(())
    }).unwrap();
    assert!(Target::resolve(&database, "runner", uid, true).is_none());
    database.call(|c| {
        c.execute("UPDATE execution_hosts SET health=jsonb_build_object('transport_claims',true,'verified_transport_return',true) WHERE name='runner'", [])?;
        Ok(())
    }).unwrap();
    let protected = Target::resolve(&database, "runner", uid, true).unwrap();
    let target = Target::resolve(&database, "runner", uid, false).unwrap();
    let ticket = || {
        target
            .clone()
            .ticket(
                "project",
                "transfer",
                Demand {
                    cores: 1,
                    memory_mb: 32,
                    exclusive: vec!["gpu".into()],
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let external = ticket();
    assert!(external.ready().await.unwrap());
    external.activate().await.unwrap();
    let broker = make_broker(
        database,
        temp.path().join("broker.sock"),
        Arc::new(ManualMonotonic::new()),
    );
    broker.set_cap(Some(1), "fixture").unwrap();
    let (shutdown, receive) = tokio::sync::watch::channel(false);
    let (ready, ready_wait) = tokio::sync::oneshot::channel();
    let serving = broker.clone();
    let server =
        tokio::spawn(async move { serving.serve_with_readiness(receive, Some(ready)).await });
    ready_wait.await.unwrap();
    for (run_id, program, expected) in [
        ("passed", "/usr/bin/true", RunStatus::Passed),
        ("failed", "/usr/bin/false", RunStatus::Failed),
        ("premature", "/usr/bin/true", RunStatus::Failed),
        (
            "verified",
            "verified_return_controller_fixture",
            RunStatus::Passed,
        ),
    ] {
        let root = temp.path().join(run_id);
        let current = root.join(".devcoordinator/test/current");
        let logs = root.join(".devcoordinator/test/logs/runs").join(run_id);
        std::fs::create_dir_all(&current).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let verified = matches!(run_id, "verified" | "premature");
        let declaration = if verified {
            r#"{"verified_return":true}"#
        } else {
            "{}"
        };
        let command = if run_id == "verified" {
            std::fs::write(
                root.join("controller-fixture.json"),
                serde_json::to_vec(&(
                    std::env::var("DEVCOORDINATOR2_TEST_WORKER").unwrap(),
                    &destination,
                ))
                .unwrap(),
            )
            .unwrap();
            vec![
                std::env::current_exe()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string(),
                "--ignored".into(),
                program.into(),
            ]
        } else {
            vec![program.to_string()]
        };
        let plan: ExecutionPlan = serde_json::from_value(serde_json::json!({
            "schema":2, "run_id":run_id, "test":"desktop-chain-product-readback-740",
            "worktree_root":root,"current_dir":current,"log_dir":logs,
            "requested_tier":"development","readiness_eligible":false,"proof":"complete","selection":[],
            "source_digest":source_digest(&root).unwrap(),"config_digest":"c".repeat(64),"reused":{},
            "checks":[{
                "name":"transfer","tier":"development","role":"work","after":[],"requires":[],"invalidates":[],
                "cwd":".","env":{"DC2_TRANSPORT":declaration},"completion":"process","on_failure":"continue",
                "produces":[],"command":command
            }]
        })).unwrap();
        let permit = UnixPermitProvider::new(broker.socket_path())
            .unwrap()
            .with_plan(&plan, &BTreeMap::new());
        let exe = std::fs::metadata("/proc/self/exe").unwrap();
        let mut run = RemoteRun::new(
            BTreeMap::from([(
                "transfer".to_string(),
                Route {
                    host: 1,
                    role: Execute,
                    cost: Some(Cost {
                        millicores: 100,
                        memory_mb: 64,
                    }),
                },
            )]),
            rustix::process::getgid().as_raw(),
            (exe.dev(), exe.ino()),
            UnixPermitProvider::digest(&plan, &BTreeMap::new()),
            Arc::new(|_, _, _| Decision::Approved),
        );
        let claim = if verified {
            protected
                .clone()
                .ticket(
                    "project",
                    "transfer",
                    Demand {
                        cores: 1,
                        memory_mb: 32,
                        exclusive: vec!["gpu".into()],
                        ..Default::default()
                    },
                )
                .unwrap()
        } else {
            ticket()
        };
        run.tickets.insert("transfer".into(), claim.clone());
        broker.register_run(run_id, uid).unwrap();
        broker.register_remote_run(run_id, run).unwrap();
        let executor = Executor::new(plan, Arc::new(permit), Cancellation::default()).unwrap();
        let operation = tokio::spawn(executor.run());
        if run_id == "passed" {
            wait_for(&broker, |s| s.remote.destination.len() == 1).await;
            let snapshot = broker.snapshot().unwrap();
            assert_eq!(snapshot.active, 0);
            assert_eq!(snapshot.remote.unwrap().transports.unwrap().waiting, 1);
            broker.register_run("compile", uid).unwrap();
            let slot = claim_native(&broker, broker.enqueue("compile", "build", uid).unwrap());
            external.release().await.unwrap();
            drop(slot);
            broker.unregister_run("compile").unwrap();
        }
        let result = timeout(Duration::from_secs(18), operation)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result.status, expected, "{result:?}");
        if let Some(grant) = claim.grant() {
            let report = serde_json::to_string(&result).unwrap();
            assert!(
                !report.contains(&grant.controller_key.0) && !report.contains(&grant.wrapper_key.0)
            );
            if run_id == "verified" {
                assert_eq!(
                    std::fs::read(temp.path().join("local-result")).unwrap(),
                    b"private synthetic result"
                );
                claim.release().await.unwrap();
            }
        }
        broker.unregister_run(run_id).unwrap();
        let other = ticket();
        assert_eq!(other.ready().await.unwrap(), expected == RunStatus::Passed);
        if expected == RunStatus::Failed {
            // A real failed child closes the Unix permit. Capacity on the far
            // end belongs to that original ticket until explicit recovery.
            if verified {
                assert!(claim.release().await.is_err());
                claim.cancel_unstarted().await.unwrap();
            } else {
                claim.release().await.unwrap();
            }
            assert!(other.ready().await.unwrap());
        }
        other.release().await.unwrap();
    }
    shutdown.send(true).unwrap();
    server.await.unwrap().unwrap();
    worker.kill().await.unwrap();
}

/// A child of the real executor. All files and worker processes belong to
/// the disposable broker fixture. No program argument contains a grant.
#[test]
#[ignore = "launched only by the authenticated broker fixture"]
fn verified_return_controller_fixture() {
    use devcoordinator2_worker::{
        Reply, Request, TicketGrant, TicketKey, TicketStep as Step, digest_file,
    };
    use std::{
        fs,
        io::Write,
        process::{Command, Stdio},
    };
    let Ok(value) = std::env::var("DEVCOORDINATOR_TRANSPORT_GRANT") else {
        return;
    };
    let grant: TicketGrant = serde_json::from_str(&value).unwrap();
    assert_eq!(
        grant.id,
        std::env::var("DEVCOORDINATOR_TRANSPORT_ID").unwrap()
    );
    let (binary, root): (String, std::path::PathBuf) =
        serde_json::from_slice(&fs::read("controller-fixture.json").unwrap()).unwrap();
    let rpc = |key: &TicketKey, step: Step| {
        let mut peer = Command::new(&binary)
            .env_clear()
            .args(["rpc", "--root"])
            .arg(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = peer.stdin.take().unwrap();
        serde_json::to_writer(
            &mut input,
            &Request::Ticket {
                id: grant.id.clone(),
                origin: grant.origin.clone(),
                worker_id: grant.worker_id.clone(),
                key: key.clone(),
                step,
            },
        )
        .unwrap();
        input.write_all(b"\n").unwrap();
        drop(input);
        let output = peer.wait_with_output().unwrap();
        let reply: Reply = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply.error, None);
        reply
    };
    let wrapper = &grant.wrapper_key;
    let preflight = rpc(wrapper, Step::Preflight);
    let claim = preflight.ticket.unwrap();
    assert_eq!(claim.id, grant.id);
    assert_eq!(claim.demand.exclusive, ["gpu"]);
    assert!(
        rpc(
            wrapper,
            Step::Take {
                demand: claim.demand
            }
        )
        .launch
    );
    let workspace = root.join("worker-data").join(&grant.id);
    fs::create_dir(&workspace).unwrap();
    let result = workspace.join("result");
    fs::write(&result, b"private synthetic result").unwrap();
    let proof = rpc(
        wrapper,
        Step::Result {
            sha256: digest_file(&result).unwrap(),
            bytes: result.metadata().unwrap().len(),
            exit_code: 0,
        },
    );
    // Keep the durable local copy outside the checkout being verified.
    let local = root.parent().unwrap().join("local-result");
    fs::copy(&result, &local).unwrap();
    fs::File::open(&local).unwrap().sync_all().unwrap();
    fs::File::open(local.parent().unwrap())
        .unwrap()
        .sync_all()
        .unwrap();
    let sha256 = digest_file(&local).unwrap();
    assert_eq!(proof.result_sha256, sha256);
    assert_eq!(
        rpc(
            &grant.controller_key,
            Step::Received {
                sha256: sha256.clone()
            }
        )
        .phase,
        "received"
    );
    fs::remove_file(result).unwrap();
    fs::remove_dir(&workspace).unwrap();
    assert_eq!(rpc(wrapper, Step::Cleaned { sha256 }).phase, "cleaned");
    // The broker must confirm the independent check before recording success.
}
