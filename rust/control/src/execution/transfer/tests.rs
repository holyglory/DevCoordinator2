//! Exercise the real worker, stdio RPC, and private origin storage together.
//! Supply the candidate binary explicitly. Never discover an installed worker.
use super::*;
use devcoordinator2_worker::{Demand, archive, digest_file};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tempfile::{TempDir, tempdir};
use tokio::process::Child;
use tokio::time::{sleep, timeout};

struct Worker {
    binary: PathBuf,
    root: TempDir,
}

impl Worker {
    fn new() -> Self {
        let binary = PathBuf::from(
            std::env::var_os("DEVCOORDINATOR2_TEST_WORKER").expect("candidate worker binary"),
        );
        assert!(binary.is_absolute());
        assert_ne!(rustix::process::geteuid().as_raw(), 0);
        Self {
            binary,
            root: tempdir().unwrap(),
        }
    }

    fn command(&self, action: &str) -> Command {
        let home = self.root.path();
        let mut command = Command::new(&self.binary);
        command
            .arg(action)
            .arg("--root")
            .arg(home)
            .current_dir(home)
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn start(&self) -> (Child, String) {
        let mut service = self.command("serve").spawn().unwrap();
        let worker_id = timeout(Duration::from_secs(15), async {
            loop {
                assert!(service.try_wait().unwrap().is_none(), "worker exited");
                if let Ok((session, health)) = Session::open(self.command("rpc"), None).await {
                    session.close().await.unwrap();
                    break health.worker_id;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("worker health");
        (service, worker_id)
    }

    fn jobs(&self) -> usize {
        fs::read_dir(self.root.path().join("worker-data/jobs"))
            .unwrap()
            .count()
    }

    // Reserve without committing so a fault can be set up before the supervisor runs.
    async fn reserve(&self, identity: &str, job: &Job, dir: &Path) -> PathBuf {
        timeout(Duration::from_secs(30), async {
            loop {
                let reply = step(
                    self.command("rpc"),
                    identity,
                    job,
                    dir,
                    false,
                    None,
                    STEP_CHUNKS,
                )
                .await
                .unwrap();
                if reply.phase == "reserved" {
                    break;
                }
                assert_eq!(reply.phase, "waiting");
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("worker reservation");
        assert_eq!(self.jobs(), 1);
        fs::read_dir(self.root.path().join("worker-data/jobs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }

    async fn collect_reserved(&self, identity: &str, job: &Job, dir: &Path) -> Reply {
        timeout(Duration::from_secs(30), async {
            loop {
                let reply = step(
                    self.command("rpc"),
                    identity,
                    job,
                    dir,
                    true,
                    None,
                    STEP_CHUNKS,
                )
                .await
                .unwrap();
                if reply.phase == "collected" {
                    break reply;
                }
                assert_eq!(reply.phase, "running");
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("post-spawn result")
    }
}

fn snapshot(dir: &Path) -> Job {
    let source = dir.join("source.tar.gz");
    let mut input = vec![0; CHUNK + 4096];
    getrandom::fill(&mut input).unwrap();
    fs::write(dir.join("input"), input).unwrap();
    archive::pack(dir, &["input".into()], &source).unwrap();
    Job {
        id: "origin-test".into(),
        origin: "requesting-coordinator".into(),
        project: "fixture".into(),
        title: "Copy the exact input".into(),
        command: vec!["/bin/cp".into(), "input".into(), "output".into()],
        demand: Demand::default(),
        native: false,
        outputs: vec!["output".into()],
        output_files: vec![],
        hold_for_review: false,
        source_sha256: digest_file(&source).unwrap(),
        source_bytes: source.metadata().unwrap().len(),
        reservation_seconds: 120,
    }
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn exact_files_and_review_preserve_evidence_across_worker_versions() {
    let worker = Worker::new();
    let (mut service, identity) = worker.start().await;
    let (session, health) = Session::open(worker.command("rpc"), None).await.unwrap();
    session.close().await.unwrap();
    let origin = tempdir().unwrap();
    let dir = origin.path();
    let mut job = snapshot(dir);
    job.command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "mkdir picture.png && cp input picture.png/child && cp input output".into(),
    ];
    job.output_files.push("picture.png".into());
    job.hold_for_review = true;
    if !health.exact_output_files {
        let error = step(
            worker.command("rpc"),
            &identity,
            &job,
            dir,
            false,
            None,
            STEP_CHUNKS,
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(worker.jobs(), 0);
        // This is a new, deliberately recursive submission with a manual
        // review requirement. The coordinator never rewrites the first one.
        job.id = "origin-recursive".into();
        job.output_files.clear();
        job.outputs.push("picture.png".into());
    }

    let remote = worker.reserve(&identity, &job, dir).await;
    let collected = worker.collect_reserved(&identity, &job, dir).await;
    let archive_path = dir.join("result.tar.gz");
    let digest = &collected.result_sha256;
    assert_eq!(&digest_file(&archive_path).unwrap(), digest);
    let bundle = dir.join("download");
    archive::unpack(&archive_path, &bundle).unwrap();
    assert!(bundle.join("outputs/output").is_file());
    assert_eq!(
        bundle.join("outputs/picture.png/child").is_file(),
        !health.exact_output_files
    );
    let check = async |spec: &Job, release_requested| {
        step(
            worker.command("rpc"),
            &identity,
            spec,
            dir,
            true,
            Some(Collected {
                digest,
                release_requested,
            }),
            STEP_CHUNKS,
        )
        .await
        .unwrap()
    };
    let expected = if health.exact_output_files {
        "outputs_incomplete"
    } else {
        "review_pending"
    };
    assert_eq!(check(&job, false).await.phase, expected);
    assert!(remote.join("work/picture.png/child").is_file());
    // The origin must catch a substituted directory even when the producer
    // truthfully reported that all of its recursive declarations were met.
    let mut strict = job.clone();
    strict.outputs = vec!["output".into()];
    strict.output_files = vec!["picture.png".into()];
    strict.hold_for_review = false;
    assert_eq!(check(&strict, false).await.phase, "outputs_incomplete");
    assert_eq!(worker.jobs(), 1);
    assert_eq!(check(&job, true).await.phase, "released");
    assert_eq!(worker.jobs(), 0);
    service.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn restart_resumes_both_directions_and_only_verified_results_are_released() {
    let worker = Worker::new();
    let (mut service, identity) = worker.start().await;
    let origin = tempdir().unwrap();
    let dir = origin.path();
    let job = snapshot(dir);
    let partial = dir.join("result.partial");
    let result = dir.join("result.tar.gz");
    // A one-chunk turn forces real transport disconnects in both directions.
    let advance = async |commit, verified: Option<&str>| {
        step(
            worker.command("rpc"),
            &identity,
            &job,
            dir,
            commit,
            verified.map(|digest| Collected {
                digest,
                release_requested: false,
            }),
            1,
        )
        .await
    };
    let attempt = step(
        worker.command("rpc"),
        "wrong-worker",
        &job,
        dir,
        false,
        None,
        1,
    )
    .await;
    assert_eq!(attempt.unwrap_err().kind(), ErrorKind::PermissionDenied);
    let mut invalid_job = job.clone();
    invalid_job.command.clear();
    let attempt = step(
        worker.command("rpc"),
        &identity,
        &invalid_job,
        dir,
        false,
        None,
        1,
    )
    .await;
    assert_eq!(attempt.unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(worker.jobs(), 0);

    let (mut session, _) = Session::open(worker.command("rpc"), Some(&identity))
        .await
        .unwrap();
    assert!(!session.pause(true, &identity).await.unwrap().accepting);
    let first = advance(false, None).await.unwrap();
    assert_eq!(first.phase, "uploading");
    assert_eq!(first.offset, CHUNK as u64);
    service.kill().await.unwrap();
    let (mut service, restarted) = worker.start().await;
    assert_eq!(restarted, identity);
    assert!(
        session
            .call(Request::Status { id: job.id.clone() })
            .await
            .is_err()
    );
    session.close().await.unwrap();

    assert_eq!(advance(false, None).await.unwrap().phase, "waiting");
    assert_eq!(advance(false, None).await.unwrap().phase, "waiting");
    let (mut session, _) = Session::open(worker.command("rpc"), Some(&identity))
        .await
        .unwrap();
    assert!(session.pause(false, &identity).await.unwrap().accepting);
    session.close().await.unwrap();
    assert_eq!(advance(false, None).await.unwrap().phase, "reserved");
    assert_eq!(advance(true, None).await.unwrap().phase, "running");
    let first = timeout(Duration::from_secs(30), async {
        loop {
            let progress = advance(true, None).await.unwrap();
            if progress.phase == "receiving" {
                break progress;
            }
            assert_eq!(progress.phase, "running");
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("job did not produce its result");
    assert_eq!(first.offset, CHUNK as u64);
    assert!(first.result_sha256.is_empty());
    assert_eq!(partial.metadata().unwrap().len(), first.offset);
    assert!(!result.exists());
    service.kill().await.unwrap();
    let (mut service, restarted) = worker.start().await;
    assert_eq!(restarted, identity);
    let collected = advance(true, None).await.unwrap();
    assert_eq!(collected.phase, "collected");
    assert_eq!(collected.exit_code, Some(0));
    assert_eq!(collected.result_bytes, result.metadata().unwrap().len());
    assert_eq!(collected.result_sha256, digest_file(&result).unwrap());
    assert!(!partial.exists());
    assert_eq!(worker.jobs(), 1);
    let unpacked = dir.join("unpacked");
    archive::unpack(&result, &unpacked).unwrap();
    assert!(
        fs::read(unpacked.join("outputs/output")).unwrap() == fs::read(dir.join("input")).unwrap()
    );
    // Simulate interruption between the durable rename and origin DB commit.
    assert_eq!(advance(false, None).await.unwrap(), collected);
    assert_eq!(worker.jobs(), 1);
    // A persisted digest alone cannot authorize release after local damage.
    let verified = Some(collected.result_sha256.as_str());
    fs::write(&result, b"damaged").unwrap();
    assert_eq!(advance(false, verified).await.unwrap().phase, "receiving");
    assert_eq!(worker.jobs(), 1);
    fs::write(&partial, vec![0; CHUNK]).unwrap();
    assert_eq!(
        advance(false, verified).await.unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(partial.metadata().unwrap().len(), 0);
    assert_eq!(worker.jobs(), 1);
    assert_eq!(advance(false, verified).await.unwrap().phase, "receiving");
    assert_eq!(advance(false, verified).await.unwrap(), collected);
    assert_eq!(worker.jobs(), 1);
    let receipt = advance(false, verified).await.unwrap();
    assert_eq!(receipt.phase, "released");
    assert_eq!(worker.jobs(), 0);
    // A lost Ack reply remains recoverable from a compact release receipt.
    assert_eq!(advance(false, verified).await.unwrap(), receipt);
    assert_eq!(digest_file(&result).unwrap(), collected.result_sha256);
    service.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn failed_launch_also_retains_a_collectible_archive() {
    let worker = Worker::new();
    let (mut service, identity) = worker.start().await;
    let origin = tempdir().unwrap();
    let dir = origin.path();
    let mut job = snapshot(dir);
    job.command = vec!["./missing-command".into()];
    job.reservation_seconds = 0;
    let collected = timeout(Duration::from_secs(30), async {
        loop {
            let progress = step(
                worker.command("rpc"),
                &identity,
                &job,
                dir,
                false,
                None,
                STEP_CHUNKS,
            )
            .await
            .unwrap();
            if progress.phase == "collected" {
                break progress;
            }
            assert!(matches!(progress.phase.as_str(), "waiting" | "running"));
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("worker failure evidence did not arrive");
    assert_eq!(collected.exit_code, None);
    assert_eq!(worker.jobs(), 1);
    let unpacked = dir.join("report");
    archive::unpack(&dir.join("result.tar.gz"), &unpacked).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(unpacked.join("result.json")).unwrap()).unwrap();
    assert_eq!(report["failure"], "spawn_failed");
    assert!(report["started_at"].is_null());
    let reply = step(
        worker.command("rpc"),
        &identity,
        &job,
        dir,
        false,
        Some(Collected {
            digest: &collected.result_sha256,
            release_requested: false,
        }),
        STEP_CHUNKS,
    )
    .await
    .unwrap();
    assert_eq!(reply.phase, "released");
    assert_eq!(worker.jobs(), 0);
    service.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn pid_write_failure_after_spawn_preserves_the_output_until_verified() {
    let worker = Worker::new();
    let (mut service, identity) = worker.start().await;
    let origin = tempdir().unwrap();
    let dir = origin.path();
    let job = snapshot(dir);
    let remote = worker.reserve(&identity, &job, dir).await;
    // The atomic rename to pid.json fails, but the command itself can still run.
    fs::create_dir(remote.join("pid.json")).unwrap();
    let result = worker.collect_reserved(&identity, &job, dir).await;
    let acknowledge = async || {
        step(
            worker.command("rpc"),
            &identity,
            &job,
            dir,
            false,
            Some(Collected {
                digest: &result.result_sha256,
                release_requested: false,
            }),
            STEP_CHUNKS,
        )
        .await
        .unwrap()
    };
    let expected = fs::read(dir.join("input")).unwrap();
    assert!(fs::read(remote.join("work/output")).unwrap() == expected);
    let archive = dir.join("result.tar.gz");
    assert_eq!(digest_file(&archive).unwrap(), result.result_sha256);
    let unpacked = dir.join("unpacked");
    archive::unpack(&archive, &unpacked).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(unpacked.join("result.json")).unwrap()).unwrap();
    assert_eq!(report["failure"], "process_metadata_failed");
    assert!(report["started_at"].is_u64());
    assert_eq!(report["exit_code"], 0);
    assert!(fs::read(unpacked.join("outputs/output")).unwrap() == expected);
    fs::write(&archive, b"damaged").unwrap();
    assert_eq!(acknowledge().await.phase, "collected");
    assert_eq!(digest_file(&archive).unwrap(), result.result_sha256);
    assert_eq!(worker.jobs(), 1);
    assert_eq!(acknowledge().await.phase, "released");
    assert_eq!(worker.jobs(), 0);
    service.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn uncertain_starts_repack_safe_outputs_without_rerunning_or_releasing() {
    for reason in ["launch_failed", "supervisor_interrupted"] {
        let worker = Worker::new();
        let (mut service, identity) = worker.start().await;
        let origin = tempdir().unwrap();
        let dir = origin.path();
        let job = snapshot(dir);
        let remote = worker.reserve(&identity, &job, dir).await;
        // Resume packaging after a crash. Only a marker, or the legacy report,
        // survived. Running the command again would overwrite this output.
        fs::create_dir(remote.join("work")).unwrap();
        fs::write(remote.join("work/output"), b"original").unwrap();
        fs::write(remote.join("started"), b"1").unwrap();
        if reason == "launch_failed" {
            let report = serde_json::json!({"failure":reason,"exit_code":null,
                "started_at":null,"finished_at":1,"measured":{}});
            fs::write(remote.join("execution.json"), report.to_string()).unwrap();
        }
        let result = worker.collect_reserved(&identity, &job, dir).await;
        let unpacked = dir.join("unpacked");
        archive::unpack(&dir.join("result.tar.gz"), &unpacked).unwrap();
        assert_eq!(
            fs::read(unpacked.join("outputs/output")).unwrap(),
            b"original"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(unpacked.join("result.json")).unwrap()).unwrap();
        assert_eq!(report["failure"], reason);
        assert!(report["started_at"].is_null());
        let held = step(
            worker.command("rpc"),
            &identity,
            &job,
            dir,
            false,
            Some(Collected {
                digest: &result.result_sha256,
                release_requested: false,
            }),
            STEP_CHUNKS,
        )
        .await
        .unwrap();
        assert_eq!(held.phase, "outputs_incomplete");
        assert_eq!(worker.jobs(), 1);
        service.kill().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires DEVCOORDINATOR2_TEST_WORKER pointing to the candidate worker binary"]
async fn legacy_launch_failure_needs_explicit_recovery_after_restart() {
    for outputs in [vec!["output".into()], vec![]] {
        recover_legacy_result(outputs).await;
    }
}

async fn recover_legacy_result(outputs: Vec<String>) {
    let worker = Worker::new();
    let (mut service, identity) = worker.start().await;
    let origin = tempdir().unwrap();
    let dir = origin.path();
    let mut job = snapshot(dir);
    job.outputs = outputs;
    let remote = worker.reserve(&identity, &job, dir).await;
    service.kill().await.unwrap();

    // Recreate an older worker's completed on-disk record and logs-only bundle.
    // Its result digest is correct even though the workspace contains the only output.
    fs::create_dir(remote.join("work")).unwrap();
    fs::write(remote.join("work/output"), b"keep me").unwrap();
    for log in ["stdout.log", "stderr.log"] {
        fs::write(remote.join(log), b"").unwrap();
    }
    let report = serde_json::json!({"failure":"launch_failed","exit_code":null,
        "started_at":null,"finished_at":1,"measured":{}});
    fs::write(remote.join("result.json"), report.to_string()).unwrap();
    let result = remote.join("result.tar.gz");
    archive::pack(
        &remote,
        &[
            "stdout.log".into(),
            "stderr.log".into(),
            "result.json".into(),
        ],
        &result,
    )
    .unwrap();
    let digest = digest_file(&result).unwrap();
    let record_path = remote.join("record.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["phase"] = "failed".into();
    record["result"] = serde_json::json!({"failed":true,"bytes":result.metadata().unwrap().len(),
        "sha256":digest,"exit_code":null,"measured":{}});
    fs::write(record_path, record.to_string()).unwrap();
    let (mut service, restarted) = worker.start().await;
    assert_eq!(identity, restarted);
    let advance = async |verified: Option<bool>| {
        step(
            worker.command("rpc"),
            &identity,
            &job,
            dir,
            false,
            verified.map(|release_requested| Collected {
                digest: &digest,
                release_requested,
            }),
            STEP_CHUNKS,
        )
        .await
        .unwrap()
    };
    let collected = advance(None).await;
    assert_eq!(collected.phase, "collected");
    assert_eq!(collected.result_sha256, digest);
    assert_eq!(advance(Some(false)).await.phase, "outputs_incomplete");
    assert_eq!(worker.jobs(), 1);
    fs::write(dir.join("result.tar.gz"), b"damaged").unwrap();
    assert_eq!(advance(Some(true)).await.phase, "collected");
    assert_eq!(worker.jobs(), 1);
    assert_eq!(digest_file(&dir.join("result.tar.gz")).unwrap(), digest);
    assert_eq!(advance(Some(false)).await.phase, "outputs_incomplete");
    fs::copy(remote.join("work/output"), dir.join("recovered")).unwrap();
    assert_eq!(fs::read(dir.join("recovered")).unwrap(), b"keep me");
    assert_eq!(advance(Some(true)).await.phase, "released");
    assert_eq!(worker.jobs(), 0);
    service.kill().await.unwrap();
}
