use devcoordinator2_api::work_context::WorkDiagnostic;
use devcoordinator2_api::{RequestEnvelope, ResponseEnvelope};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[path = "work_context_cli/telegram.rs"]
mod telegram;
#[path = "work_context_cli/telegram_process.rs"]
mod telegram_process;

fn fixture_command(root: &Path, socket: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_devcoordinator2"));
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("DEVCOORDINATOR2_INSTANCE_ENV", root.join("absent.env"))
        .env("DEVCOORDINATOR2_SOCKET", socket)
        .kill_on_drop(true);
    command
}

async fn client_error(operation: &str, params: Value, reply: &[u8]) -> Value {
    let temporary = tempfile::tempdir().unwrap();
    let socket = temporary.path().join("fixture.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let child = fixture_command(temporary.path(), &socket)
        .args(["call", operation, "--params", &params.to_string()])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(10), async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut raw = Vec::new();
        stream.read_until(b'\n', &mut raw).await.unwrap();
        let request = devcoordinator2_api::parse_request(&raw).unwrap();
        assert_eq!(request.operation, operation);
        assert_eq!(request.params, params);
        stream.get_mut().write_all(reply).await.unwrap();
        drop(stream);
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("client replayed {operation}"),
            output = child.wait_with_output() => output.unwrap(),
        }
    })
    .await
    .expect("client did not finish one request");
    assert_eq!(output.status.code(), Some(2));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["ok"], false);
    response["error"].clone()
}

#[tokio::test]
async fn missing_reply_allows_only_the_same_read_to_be_retried() {
    for (operation, params) in [
        (
            "deployment.status",
            json!({"deployment_id":"fixture","runtime_only":true}),
        ),
        ("deployment.status", json!({"deployment_id":"fixture"})),
        ("ping", json!({})),
    ] {
        let error = client_error(operation, params, b"").await;
        assert_eq!(error["code"], "daemon_unavailable");
        let recovery = &error["recovery"];
        assert_eq!(recovery["class"], "transient");
        assert_eq!(recovery["retryable"], true);
        assert_eq!(recovery["waitable"], false);
        assert_eq!(recovery["options"][0]["action"], "retry");
        assert_eq!(recovery["options"][0]["operation"], operation);
    }

    // Even an idempotent write can already have taken effect.
    let error = client_error("deployment.stop", json!({"deployment_id":"fixture"}), b"").await;
    assert_eq!(error["code"], "daemon_unavailable");
    assert_eq!(error["recovery"]["retryable"], false);
    assert_eq!(error["recovery"]["waitable"], false);
    assert_eq!(error["recovery"]["options"][0]["action"], "inspect");

    // This read verifies receipts for a removal that may already be complete.
    let job = "sj0123456789abcdef01234567";
    let params = json!({"project_id":"fixture","job_id":job});
    let error = client_error("project.checkout.remove.job", params, b"").await;
    let recovery = &error["recovery"];
    assert_eq!(recovery["state"], "checkout_removal_unconfirmed");
    assert_eq!(recovery["retryable"], false);
    assert_eq!(recovery["options"][0]["target"], job);
}

#[tokio::test]
async fn nonempty_invalid_replies_are_protocol_errors() {
    let oversized = vec![b' '; devcoordinator2_api::MAX_RESPONSE_BYTES + 1];
    for reply in [
        b" \n".as_slice(),
        b"not-json\n",
        br#"{"protocol":3,"id":"#,
        br#"{"protocol":3,"id":"wrong","ok":true,"data":{}}"#,
        &oversized,
    ] {
        let error = client_error("deployment.status", json!({}), reply).await;
        assert_eq!(error["code"], "protocol_invalid");
        assert_eq!(error["recovery"]["retryable"], false);
    }
    let old = br#"{"protocol":2,"id":"old","ok":true,"data":{}}"#;
    let error = client_error("deployment.status", json!({}), old).await;
    assert_eq!(error["code"], "protocol_unsupported");
}

#[tokio::test]
async fn work_context_real_cli_environment_is_bounded_nonfatal_and_session_aware() {
    let work = json!({"version":1,"native_project_id":"native-clock-hash","thread_id":"thread-1","turn_id":"turn-1","operation_id":"operation-1","workstream_id":"implementation","outcome_id":"outcome-1","experiment_ref":"review-1@2"}).to_string();
    for (environment, session, diagnostic) in [
        (work.clone(), None, None),
        (
            work.clone(),
            Some("different"),
            Some(WorkDiagnostic::SessionConflict),
        ),
        (
            "private-marker invalid".into(),
            None,
            Some(WorkDiagnostic::Invalid),
        ),
        ("x".repeat(2049), None, Some(WorkDiagnostic::TooLarge)),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("fixture.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
            let mut stream = BufReader::new(stream);
            let mut encoded = String::new();
            stream.read_line(&mut encoded).await.unwrap();
            let request: RequestEnvelope =
                devcoordinator2_api::parse_request(encoded.as_bytes()).unwrap();
            let response =
                ResponseEnvelope::success(request.id.clone(), json!({"accepted":true})).unwrap();
            stream
                .get_mut()
                .write_all(&serde_json::to_vec(&response).unwrap())
                .await
                .unwrap();
            request
        });
        let mut command = fixture_command(temporary.path(), &socket);
        command
            .env("DEVCOORDINATOR_WORK_CONTEXT", environment)
            .args(["call", "ping", "--client", "human", "--format", "json"]);
        if let Some(session) = session {
            command.args(["--session", session]);
        }
        let output = command.output().await.unwrap();
        let request = server.await.unwrap();
        assert!(output.status.success());
        assert_eq!(request.operation, "ping");
        assert_eq!(request.params, json!({}));
        assert_eq!(request.client.kind, devcoordinator2_api::ClientKind::Human);
        assert_eq!(request.client.work_diagnostic, diagnostic);
        assert_eq!(request.client.work.is_some(), diagnostic.is_none());
        if let Some(diagnostic) = diagnostic {
            assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic.code()));
        }
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-marker"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["data"],
            json!({"accepted":true})
        );
    }
}

#[tokio::test]
async fn native_alarm_activation_is_acknowledged_before_registration_or_falls_back() {
    for acknowledge in [true, false] {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("fixture.sock");
        let marker = temporary.path().join("activation");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut encoded = String::new();
            stream.read_line(&mut encoded).await.unwrap();
            let request = devcoordinator2_api::parse_request(encoded.as_bytes()).unwrap();
            let response =
                ResponseEnvelope::success(request.id.clone(), json!({"accepted":true})).unwrap();
            stream
                .get_mut()
                .write_all(&serde_json::to_vec(&response).unwrap())
                .await
                .unwrap();
            request
        });
        let receiver = marker.clone();
        let receipt = tokio::spawn(async move {
            if acknowledge {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        if let Ok(bytes) = tokio::fs::read(&receiver).await
                            && bytes == b"codex.alarm-route.v1\n"
                        {
                            tokio::fs::remove_file(&receiver).await.unwrap();
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
            }
        });
        let output=tokio::process::Command::new(env!("CARGO_BIN_EXE_devcoordinator2"))
            .current_dir(temporary.path()).env_clear().env("PATH","/usr/bin:/bin")
            .env("DEVCOORDINATOR2_INSTANCE_ENV",temporary.path().join("absent.env"))
            .env("DEVCOORDINATOR2_SOCKET",&socket)
            .env("DEVCOORDINATOR_WORK_CONTEXT",json!({"version":1,"native_project_id":"native","thread_id":"thread"}).to_string())
            .env("CODEX_ALARM_CONTEXT",json!({"alarm_namespace":"codex.review.v1","capability_revision":1,"lease_expires_at":1000000}).to_string())
            .env("CODEX_ALARM_ACTIVATION",&marker).args(["call", "ping","--format","json"]).output().await.unwrap();
        assert!(output.status.success());
        let request = server.await.unwrap();
        receipt.await.unwrap();
        assert_eq!(request.client.work.unwrap().alarm.is_some(), acknowledge);
        assert_eq!(marker.exists(), !acknowledge);
    }
}

#[path = "work_context_cli/private_registration.rs"]
mod private_registration;
