//! Exercise the real persistent origin, repo snapshot, worker and ack path.
//! Only private PostgreSQL and a child worker under a temporary directory.
use super::*;
use tokio::time::{sleep, timeout};

async fn until(test: impl Fn() -> bool) {
    timeout(Duration::from_secs(30), async {
        while !test() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("execution state did not converge");
}

#[tokio::test]
#[ignore = "supply candidate DEVCOORDINATOR2_TEST_WORKER and DEVCOORDINATOR2_TEST_CLI binaries"]
async fn durable_submission_pause_reconnect_collect_and_remove() {
    let uid = rustix::process::geteuid().as_raw();
    assert_ne!(uid, 0);
    let caller = Caller::from_client(
        std::process::id(),
        uid,
        user_record(uid).unwrap().gid,
        Default::default(),
        None,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let checkout = path.join("repo");
    fs::create_dir(&checkout).unwrap();
    fs::write(checkout.join("source"), b"snapshot").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "source"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&checkout)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let database = Database::open(path.join("db")).unwrap();
    let registry = Registry::new(database.clone());
    let repository_id = registry
        .register(&checkout, uid, caller.gid)
        .unwrap()
        .repository_id;
    let broker = CapacityBroker::new(database.clone(), path.join("cap.sock")).unwrap();
    let create = || Execution::new(database.clone(), registry.clone(), broker.clone(), path);
    let service = create();
    let serving = path.join("destination");
    let mut worker = Command::new(std::env::var_os("DEVCOORDINATOR2_TEST_WORKER").unwrap())
        .arg("serve")
        .arg("--root")
        .arg(&serving)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let name = "destination".to_string();
    service
        .configure(
            api::Configure::Add {
                name: name.clone(),
                target: "fixture.invalid".into(),
            },
            &caller,
        )
        .unwrap();
    database.call(|c|{
        c.execute("INSERT INTO execution_hosts(name,target,owner_uid,worker_id) VALUES('local','fixture/unavailable',$1,'origin')",[uid])?;
        c.execute("UPDATE execution_hosts SET target=$1 WHERE name='destination'",[format!("fixture/{}",serving.display())])?;
        Ok(())
    }).unwrap();
    let start = |s: Execution| {
        let (stop, shutdown) = watch::channel(false);
        (stop, tokio::spawn(s.run(shutdown)))
    };
    let (stop, running) = start(service.clone());
    let host = || service.list().unwrap().hosts.remove(1);
    until(|| host().online).await;
    let inventory = serde_json::to_value(service.list().unwrap()).unwrap();
    let contract = &inventory["contract"];
    assert_eq!(contract["version"], 1);
    let demand = &contract["demand"];
    assert_eq!(demand["exclusive_semantics"], "exact_named_worker_lock");
    assert_eq!(demand["device_prefix"], "device:");
    assert_eq!(demand["quiet_cpu_percent_max"], 5);
    assert_eq!(demand["quiet_seconds"], 30);
    assert_eq!(demand["sustained_cpu_seconds"], 180);
    assert_eq!(demand["legacy_wrappers_coordinate"], false);
    assert_eq!(demand["automatic_physical_device_detection"], false);
    assert_eq!(demand["external_conditions_guaranteed"], false);
    assert!(inventory["hosts"][1]["health"]["queue"].is_array());
    assert!(inventory["hosts"][1]["health"]["devices"].is_array());
    assert_eq!(inventory["hosts"][1]["health"]["exact_output_files"], true);
    for (field, term) in [
        ("output_files", "health.exact_output_files"),
        ("hold_for_review", "review_pending"),
    ] {
        assert!(contract["outputs"][field].as_str().unwrap().contains(term));
    }
    let runtime = &contract["runtime"];
    assert_eq!(runtime["stdin"], "null");
    assert_eq!(runtime["stdout"], "stdout.log");
    assert_eq!(runtime["stderr"], "stderr.log");
    assert_eq!(runtime["live_duplex_pipe"], false);
    assert_eq!(runtime["reverse_forwarding"], false);
    assert_eq!(contract["outputs"]["per_job_record_zero_guarantee"], false);
    let recovery = contract["outputs"]["incomplete_outputs"].as_str().unwrap();
    assert!(recovery.contains("launch_failed"));
    assert!(recovery.contains("execution.release"));
    service
        .configure(
            api::Configure::Pause {
                name: name.clone(),
                paused: true,
            },
            &caller,
        )
        .unwrap();
    until(|| host().health.is_some_and(|h| !h.accepting)).await;
    let request = api::Submit {
        host: name.clone(),
        path: checkout.display().to_string(),
        repository_id,
        title: "Verify source".into(),
        command: vec![
            "/bin/sh".into(),
            "-c".into(),
            "test \"$(cat source)\" = snapshot && cp source output".into(),
        ],
        inputs: vec![],
        outputs: vec!["output".into()],
        output_files: vec![],
        hold_for_review: false,
        native: false,
        demand: Default::default(),
        reservation_seconds: 60,
        idempotency_key: "one".into(),
    };
    // Older callers must retain the same idempotency fingerprint.
    let legacy = serde_json::to_value(&request).unwrap();
    assert!(legacy.get("output_files").is_none());
    assert!(legacy.get("hold_for_review").is_none());
    assert_eq!(
        serde_json::from_value::<api::Submit>(legacy.clone()).unwrap(),
        request
    );
    let first = service.submit(request.clone(), &caller).unwrap();
    fs::write(checkout.join("source"), b"later").unwrap();
    assert_eq!(
        service.submit(request.clone(), &caller).unwrap().id,
        first.id
    );
    assert!(
        service
            .submit(
                api::Submit {
                    title: "Different".into(),
                    ..request.clone()
                },
                &caller
            )
            .is_err()
    );
    let id = first.id;
    let phase = || service.status(&id, &caller).unwrap().phase;
    until(|| phase() == "waiting").await;
    assert!(
        service
            .configure(api::Configure::Remove { name: name.clone() }, &caller)
            .is_err()
    );
    stop.send(true).unwrap();
    running.await.unwrap();
    let recovered = create();
    let (stop, running) = start(recovered.clone());
    recovered
        .configure(
            api::Configure::Pause {
                name: name.clone(),
                paused: false,
            },
            &caller,
        )
        .unwrap();
    until(|| phase() == "reserved").await;
    recovered.commit(&id, &caller).unwrap();
    until(|| phase() == "released").await;
    let status = recovered.status(&id, &caller).unwrap();
    assert_eq!(status.exit_code, Some(0));
    let chunk = recovered
        .result(
            api::Read {
                id: id.clone(),
                offset: 0,
            },
            &caller,
        )
        .unwrap();
    let archive = STANDARD.decode(&chunk.data).unwrap();
    assert_eq!(hash(&archive), chunk.sha256);
    let dest = path.join("evidence.tar.gz");
    let rpc = ResultReader(&recovered, &caller);
    download(&rpc, &id, &dest).await.unwrap();
    assert!(download(&rpc, &id, &dest).await.is_err());
    assert_eq!(fs::read(dest).unwrap(), archive);
    assert!(!recovered.root.join(&id).join("source.tar.gz").exists());
    assert_eq!(
        fs::read_dir(serving.join("worker-data/jobs"))
            .unwrap()
            .count(),
        0
    );
    // A verified archive by itself must never authorize the loss of a
    // requested output. Keep the remote workspace across reconnects.
    let incomplete = recovered
        .submit(
            api::Submit {
                command: vec!["/bin/cp".into(), "source".into(), "valid".into()],
                outputs: vec!["valid".into(), "missing".into()],
                idempotency_key: "two".into(),
                reservation_seconds: 0,
                ..request.clone()
            },
            &caller,
        )
        .unwrap();
    let partial = || recovered.status(&incomplete.id, &caller).unwrap();
    until(|| partial().phase == "outputs_incomplete").await;
    let state = partial();
    assert_eq!(state.problem.as_deref(), Some("output_collection_failed"));
    let advice = state.refusal.as_ref().unwrap();
    assert_eq!(advice.code, "outputs_incomplete");
    assert!(!advice.retryable);
    assert!(advice.action.contains("execution.result"));
    assert!(advice.action.contains("before retrying"));
    assert!(advice.action.contains("release"));
    let file = path.join("partial.tar.gz");
    download(&rpc, &incomplete.id, &file).await.unwrap();
    let outputs = path.join("recovered");
    devcoordinator2_worker::archive::unpack(&file, &outputs).unwrap();
    assert_eq!(fs::read(outputs.join("outputs/valid")).unwrap(), b"later");
    assert!(
        fs::read_dir(serving.join("worker-data/jobs"))
            .unwrap()
            .any(|e| e.unwrap().path().join("work/valid").exists())
    );
    let release = |digest: String| {
        recovered.release(
            api::Release {
                id: incomplete.id.clone(),
                result_sha256: digest,
            },
            &caller,
        )
    };
    assert!(release("0".repeat(64)).is_err());
    assert_eq!(partial().phase, "outputs_incomplete");
    release(state.result_sha256.unwrap()).unwrap();
    until(|| partial().phase == "released").await;
    assert_eq!(
        fs::read_dir(serving.join("worker-data/jobs"))
            .unwrap()
            .count(),
        0
    );
    // A folder named like a picture does not supply the required file.
    // Use the ordinary serialized request so the test exercises the API.
    let mut definition = legacy;
    definition["reservation_seconds"] = 0.into();
    definition["outputs"] = serde_json::json!(["evidence"]);
    definition["output_files"] = serde_json::json!(["evidence/picture.png", "summary"]);
    definition["idempotency_key"] = "strict".into();
    definition["command"] = serde_json::json!([
        "/bin/sh",
        "-c",
        "mkdir -p evidence/picture.png && cp source evidence/picture.png/child && cp source summary"
    ]);
    let submit = |v: &serde_json::Value| serde_json::from_value::<api::Submit>(v.clone()).unwrap();
    let exact = submit(&definition);
    for paths in [
        vec!["/absolute"],
        vec!["../unsafe"],
        vec!["evidence"],
        vec!["one", "one"],
        vec!["one", "one/two"],
    ] {
        let invalid = api::Submit {
            output_files: paths.into_iter().map(String::from).collect(),
            ..exact.clone()
        };
        assert!(recovered.submit(invalid, &caller).is_err());
    }
    let held = recovered.submit(exact.clone(), &caller).unwrap();
    let current = || recovered.status(&held.id, &caller).unwrap();
    until(|| matches!(current().phase.as_str(), "released" | "outputs_incomplete")).await;
    assert_eq!(current().phase, "outputs_incomplete");
    let proof = path.join("strict.tar.gz");
    download(&rpc, &held.id, &proof).await.unwrap();
    let strict = path.join("strict");
    devcoordinator2_worker::archive::unpack(&proof, &strict).unwrap();
    assert_eq!(fs::read(strict.join("outputs/summary")).unwrap(), b"later");
    assert_eq!(
        fs::read(strict.join("outputs/evidence/picture.png/child")).unwrap(),
        b"later"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(strict.join("result.json")).unwrap()).unwrap();
    assert_eq!(
        report["incomplete_outputs"],
        serde_json::json!(["evidence/picture.png"])
    );
    assert_eq!(
        recovered.submit(exact.clone(), &caller).unwrap().id,
        held.id
    );
    let mut changed = definition.clone();
    changed["output_files"] = serde_json::json!(["summary"]);
    assert!(recovered.submit(submit(&changed), &caller).is_err());
    let digest = current().result_sha256.unwrap();
    assert_eq!(digest, digest_file(&proof).unwrap());
    recovered
        .release(
            api::Release {
                id: held.id.clone(),
                result_sha256: digest,
            },
            &caller,
        )
        .unwrap();
    until(|| current().phase == "released").await;

    // A complete result normally releases automatically. A review request
    // must survive controller restart, a lost local file and a bad digest.
    definition["command"] = serde_json::json!([
        "/bin/sh",
        "-c",
        "mkdir -p evidence && cp source evidence/picture.png && cp source summary"
    ]);
    definition["idempotency_key"] = "strict-ok".into();
    let automatic = recovered.submit(submit(&definition), &caller).unwrap();
    until(|| recovered.status(&automatic.id, &caller).unwrap().phase == "released").await;
    let saved = path.join("strict-ok.tar.gz");
    download(&rpc, &automatic.id, &saved).await.unwrap();
    let complete = path.join("strict-ok");
    devcoordinator2_worker::archive::unpack(&saved, &complete).unwrap();
    assert_eq!(
        fs::read(complete.join("outputs/evidence/picture.png")).unwrap(),
        b"later"
    );
    definition["hold_for_review"] = true.into();
    assert!(recovered.submit(submit(&definition), &caller).is_err());
    definition["idempotency_key"] = "review".into();
    let review = recovered.submit(submit(&definition), &caller).unwrap();
    let pending = || recovered.status(&review.id, &caller).unwrap();
    until(|| matches!(pending().phase.as_str(), "review_pending" | "released")).await;
    assert_eq!(pending().phase, "review_pending");
    assert!(pending().problem.is_none());
    let verified = pending().result_sha256.unwrap();
    stop.send(true).unwrap();
    running.await.unwrap();
    // Older inventories carry no capability. Retrieving an existing request
    // still works, but no new strict job can be sent against that observation.
    database
        .transaction(|tx| {
            assert_eq!(
                tx.execute(
                    "UPDATE execution_hosts SET health=health-'exact_output_files' WHERE name=$1",
                    [&name],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let recovered = create();
    assert!(!host().health.unwrap().exact_output_files);
    let unsupported = api::Submit {
        idempotency_key: "unsupported".into(),
        ..submit(&definition)
    };
    assert!(recovered.submit(unsupported, &caller).is_err());
    assert_eq!(
        recovered
            .submit(submit(&definition), &caller)
            .unwrap()
            .phase,
        "review_pending"
    );
    let pending = || recovered.status(&review.id, &caller).unwrap();
    let (stop, running) = start(recovered.clone());
    until(|| host().health.is_some_and(|h| h.exact_output_files)).await;
    assert_eq!(pending().phase, "review_pending");
    let release = |digest| {
        recovered.release(
            api::Release {
                id: review.id.clone(),
                result_sha256: digest,
            },
            &caller,
        )
    };
    assert!(release("0".repeat(64)).is_err());
    assert!(
        fs::read_dir(serving.join("worker-data/jobs"))
            .unwrap()
            .any(|e| e
                .unwrap()
                .path()
                .join("work/evidence/picture.png")
                .is_file())
    );
    let copy = recovered.root.join(&review.id).join("result.tar.gz");
    assert_eq!(digest_file(&copy).unwrap(), verified);
    fs::remove_file(&copy).unwrap();
    release(verified.clone()).unwrap();
    until(|| pending().phase == "released").await;
    assert_eq!(digest_file(&copy).unwrap(), verified);
    assert_eq!(
        fs::read_dir(serving.join("worker-data/jobs"))
            .unwrap()
            .count(),
        0
    );
    recovered
        .configure(api::Configure::Remove { name }, &caller)
        .unwrap();
    assert_eq!(recovered.list().unwrap().hosts.len(), 1);
    stop.send(true).unwrap();
    running.await.unwrap();
    worker.kill().await.unwrap();
}

struct ResultReader<'a>(&'a Execution, &'a Caller);
impl crate::artifact_materialize::V2Call for ResultReader<'_> {
    fn call<'a>(
        &'a self,
        operation: &'static str,
        params: serde_json::Value,
    ) -> crate::artifact_materialize::V2CallFuture<'a> {
        Box::pin(async move {
            assert_eq!(operation, "execution.result");
            devcoordinator2_api::ResponseEnvelope::success(
                "result",
                self.0
                    .result(serde_json::from_value(params).unwrap(), self.1)?,
            )
        })
    }
}
