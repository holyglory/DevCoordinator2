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
        native: false,
        demand: Default::default(),
        reservation_seconds: 60,
        idempotency_key: "one".into(),
    };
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
                    ..request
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
