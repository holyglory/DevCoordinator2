use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use devcoordinator2_api::{
    ClientContext, ErrorCode, MAX_RESPONSE_BYTES, PROTOCOL_VERSION, ProtocolError, RequestEnvelope,
    ResponseEnvelope,
};
use devcoordinator2_executor_core::supervised::Handoff;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::{Instant, sleep, timeout};

pub mod private_registration;
mod start;
pub mod telegram;

pub async fn supervised_call(
    socket_path: &Path,
    operation: String,
    params: Value,
    client: ClientContext,
    approval_fd: i32,
) -> Result<ResponseEnvelope, ProtocolError> {
    if !matches!(operation.as_str(), "test.start" | "test.retry") || client.identity.is_some() {
        return Err(crate::supervised::refuse());
    }
    let input = Handoff::from_cli(approval_fd).map_err(|_| crate::supervised::refuse())?;
    if params["supervised_check"] != input.binding().check {
        return Err(crate::supervised::refuse());
    }
    if params["wait_for_slot"] == false {
        return attempt(socket_path, operation, params, client, Some(&input))
            .await
            .map_err(start::uncertain_outcome);
    }
    start::submit(socket_path, operation, params, client, Some(&input)).await
}

pub async fn call(
    socket_path: &Path,
    operation: impl Into<String>,
    params: Value,
    client: ClientContext,
) -> Result<ResponseEnvelope, ProtocolError> {
    let operation = operation.into();
    if operation == "storage.register" {
        let target = crate::storage::registration::target(&params);
        return call_once(socket_path, operation, params, client)
            .await
            .map_err(|error| {
                if matches!(
                    error.code,
                    ErrorCode::DaemonUnavailable
                        | ErrorCode::ProtocolInvalid
                        | ErrorCode::ProtocolUnsupported
                ) {
                    crate::storage::registration::inspect(error, target)
                } else {
                    error
                }
            });
    }
    if matches!(operation.as_str(), "test.start" | "test.retry") {
        if params["wait_for_slot"] == false {
            return call_once(socket_path, operation, params, client)
                .await
                .map_err(start::uncertain_outcome);
        }
        let definition = devcoordinator2_api::operation(&operation).expect("known test operation");
        (definition.validate_params)(&params)?;
        return start::submit(socket_path, operation, params, client, None).await;
    }
    call_once(socket_path, operation, params, client).await
}

async fn call_once(
    socket_path: &Path,
    operation: String,
    params: Value,
    client: ClientContext,
) -> Result<ResponseEnvelope, ProtocolError> {
    attempt(socket_path, operation, params, client, None).await
}

async fn attempt(
    socket_path: &Path,
    operation: String,
    params: Value,
    client: ClientContext,
    input: Option<&Handoff>,
) -> Result<ResponseEnvelope, ProtocolError> {
    if matches!(operation.as_str(), "test.start" | "test.retry")
        && !params["supervised_check"].is_null()
        && input.is_none()
    {
        return Err(crate::supervised::refuse());
    }
    let definition = devcoordinator2_api::operation(&operation)
        .ok_or_else(|| ProtocolError::new(ErrorCode::OperationUnknown, "unknown operation"))?;
    (definition.validate_params)(&params)?;
    let request = RequestEnvelope {
        protocol: PROTOCOL_VERSION,
        id: request_id(),
        operation,
        params,
        client,
    };
    let stream = match timeout(Duration::from_secs(5), UnixStream::connect(socket_path)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) if error.raw_os_error() == Some(libc::EPERM) => {
            if input.is_some() {
                return Err(crate::supervised::refuse());
            }
            let bridge_directory = crate::config::sandbox_bridge_directory(socket_path);
            return call_via_sandbox_bridge(&request, &bridge_directory, definition).await;
        }
        Ok(Err(error)) => {
            let failed = ProtocolError::new(
                ErrorCode::DaemonUnavailable,
                format!("cannot reach daemon at {}", socket_path.display()),
            )
            .with_detail(error.to_string());
            if matches!(request.operation.as_str(), "test.start" | "test.retry")
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                )
            {
                return Err(start::not_connected(failed, &request.operation));
            }
            return Err(failed);
        }
        Err(_) => {
            let failed =
                ProtocolError::new(ErrorCode::DaemonUnavailable, "daemon connection timed out");
            if matches!(request.operation.as_str(), "test.start" | "test.retry") {
                return Err(start::not_connected(failed, &request.operation));
            }
            return Err(failed);
        }
    };
    let mut encoded = serde_json::to_vec(&request).map_err(|error| {
        ProtocolError::new(ErrorCode::ProtocolInvalid, "cannot encode request")
            .with_detail(error.to_string())
    })?;
    encoded.push(b'\n');
    exchange(stream, &encoded, &request, definition, input)
        .await
        .map_err(|error| missing_response(&request, error))
}

/// After submission a transport error cannot rule out an accepted write.
/// Connection failures and real daemon replies keep their own diagnostics.
pub(crate) fn missing_response(request: &RequestEnvelope, error: ProtocolError) -> ProtocolError {
    let Some(definition) = devcoordinator2_api::operation(&request.operation) else {
        return error;
    };
    if definition.execution == devcoordinator2_api::ExecutionProfile::CheckoutReceipt {
        return crate::project::cleanup::unconfirmed_receipt(
            error,
            request.params["job_id"].as_str(),
        );
    }
    // The default daemon_unavailable guidance permits a retry. Once a write
    // has been submitted, even an idempotent operation needs reconciliation.
    if error.code != ErrorCode::DaemonUnavailable
        || error.recovery.is_some()
        || definition.policy.read_only()
    {
        return error;
    }
    if matches!(definition.name, "test.start" | "test.retry") {
        return start::uncertain_outcome(error);
    }
    response_recovery(error, None)
}

fn response_recovery(error: ProtocolError, retry_read: Option<&str>) -> ProtocolError {
    use devcoordinator2_api::recovery::{Action, Guidance, RecoveryOption};
    let (state, id, action, effect) = if retry_read.is_some() {
        (
            "read_response_missing",
            "retry-read",
            Action::Retry,
            "Retry only the same read with the original parameters when the Coordinator is available.",
        )
    } else {
        (
            "operation_outcome_unknown",
            "inspect-outcome",
            Action::Inspect,
            "The request may have taken effect. Check its status before taking further action. Do not repeat the request.",
        )
    };
    let mut guidance = Guidance::transient(effect, state);
    guidance.retryable = retry_read.is_some();
    guidance.waitable = false;
    guidance.options.push(RecoveryOption {
        id: id.into(),
        action,
        operation: retry_read.map(str::to_owned),
        effect: effect.into(),
        target: None,
        cost: None,
        risk: None,
        prerequisites: vec![],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

async fn exchange(
    mut stream: UnixStream,
    encoded: &[u8],
    request: &RequestEnvelope,
    definition: &devcoordinator2_api::OperationDefinition,
    input: Option<&Handoff>,
) -> Result<ResponseEnvelope, ProtocolError> {
    let blocking_wait = definition.passive_wait();
    timeout(Duration::from_secs(5), stream.write_all(encoded))
        .await
        .map_err(|_| {
            ProtocolError::new(
                ErrorCode::DaemonUnavailable,
                "daemon request write timed out",
            )
        })?
        .map_err(transport_error)?;
    if let Some(input) = input {
        crate::supervised::submit(&mut stream, input).await?;
    }
    if !blocking_wait {
        timeout(Duration::from_secs(5), stream.shutdown())
            .await
            .map_err(|_| {
                ProtocolError::new(
                    ErrorCode::DaemonUnavailable,
                    "daemon request shutdown timed out",
                )
            })?
            .map_err(transport_error)?;
    }

    let mut response = Vec::new();
    let mut limited = (&mut stream).take((MAX_RESPONSE_BYTES + 1) as u64);
    let read = limited.read_to_end(&mut response);
    if blocking_wait {
        if let Err(error) = read.await {
            return Err(reconnectable_wait_error(
                request,
                &format!(
                    "Coordinator wait connection failed before returning a result: {error}; reconnect the same wait using its original identity"
                ),
            ));
        }
    } else if let Some(reply_seconds) = definition.response_timeout_seconds() {
        timeout(Duration::from_secs(reply_seconds), read)
            .await
            .map_err(|_| response_timeout_error(request, "daemon response timed out"))?
            .map_err(transport_error)?;
    } else {
        read.await.map_err(transport_error)?;
    }
    decode_response(&response, request, definition)
}

fn response_timeout_error(request: &RequestEnvelope, message: &str) -> ProtocolError {
    use devcoordinator2_api::recovery::{Action, Guidance, RecoveryOption};
    let error = ProtocolError::new(ErrorCode::DaemonUnavailable, message);
    if request.operation == "storage.history" {
        return crate::storage::history_retry(error);
    }
    if !matches!(
        request.operation.as_str(),
        "test.artifact.catalog" | "test.artifact.file"
    ) {
        return error;
    }
    let mut guidance = Guidance::transient(message, "artifact_response_timeout");
    guidance.retryable = true;
    guidance.waitable = false;
    guidance.run_id = request
        .params
        .get("run_id")
        .and_then(Value::as_str)
        .filter(|id| crate::test_state::validate_run_id(id).is_ok())
        .map(str::to_owned);
    guidance.options.push(RecoveryOption {
        id: "retry-retained-artifact-read".into(),
        action: Action::Retry,
        operation: Some(request.operation.clone()),
        effect: "Retry the same read with the original run, check, manifest and offset. The read cannot launch or replace a test.".into(),
        target: guidance.run_id.clone(),
        cost: Some("bounded by the artifact read deadline".into()),
        risk: Some("none".into()),
        prerequisites: vec![],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

pub(crate) fn is_passive_wait_operation(operation: &str) -> bool {
    devcoordinator2_api::operation(operation).is_some_and(|definition| definition.passive_wait())
}

pub(crate) fn reconnectable_wait_error(request: &RequestEnvelope, reason: &str) -> ProtocolError {
    let run_id = request
        .params
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let deployment_id = request
        .params
        .get("deployment_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    ProtocolError::new(ErrorCode::DaemonUnavailable, "wait connection was interrupted")
        .with_detail(reason)
        .with_recovery(devcoordinator2_api::recovery::Guidance {
            class: devcoordinator2_api::recovery::Class::Transient,
            retryable: true,
            waitable: true,
            safe_to_continue: true,
            state: Some("reconnect_required".into()),
            reason: reason.into(),
            run_id,
            deployment_id,
            generation: None,
            repository_id: None,
            options: vec![devcoordinator2_api::recovery::RecoveryOption {
                id: "reconnect-wait".into(),
                action: devcoordinator2_api::recovery::Action::Retry,
                operation: Some(request.operation.clone()),
                effect: "Reconnect the same wait with its original run or deployment identity; do not submit a duplicate start.".into(),
                target: request
                    .params
                    .get("run_id")
                    .and_then(Value::as_str)
                    .or_else(|| request.params.get("deployment_id").and_then(Value::as_str))
                    .map(str::to_owned),
                cost: Some("bounded by the original wait deadline".into()),
                risk: Some("none".into()),
                prerequisites: vec!["reuse the accepted request identity".into()],
                independent_work_safe: true,
                user_action_required: false,
            }],
            field_errors: vec![],
            example: None,
        })
}

async fn call_via_sandbox_bridge(
    request: &RequestEnvelope,
    directory: &Path,
    definition: &devcoordinator2_api::OperationDefinition,
) -> Result<ResponseEnvelope, ProtocolError> {
    let id = &request.id;
    let request_path = directory.join(format!("{id}.request"));
    let response_path = directory.join(format!("{id}.response"));
    let mut encoded = serde_json::to_vec(request).map_err(|error| {
        ProtocolError::new(ErrorCode::ProtocolInvalid, "cannot encode request")
            .with_detail(error.to_string())
    })?;
    encoded.push(b'\n');
    if encoded.len() > devcoordinator2_api::MAX_REQUEST_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::RequestTooLarge,
            "request exceeds 64 KiB frame cap",
        ));
    }
    write_bridge_request(directory, &request_path, &encoded)?;
    wait_for_bridge_response(request, &response_path, definition)
        .await
        .map_err(|error| missing_response(request, error))
}

async fn wait_for_bridge_response(
    request: &RequestEnvelope,
    response_path: &Path,
    definition: &devcoordinator2_api::OperationDefinition,
) -> Result<ResponseEnvelope, ProtocolError> {
    let deadline = definition
        .response_timeout_seconds()
        .map(|seconds| Instant::now() + Duration::from_secs(seconds));
    let mut delay = Duration::from_millis(10);
    loop {
        match read_bridge_response(response_path) {
            Ok(bytes) => {
                let _ = tokio::fs::remove_file(response_path).await;
                return decode_response(&bytes, request, definition);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                let _ = std::fs::remove_file(response_path);
                return Err(ProtocolError::new(
                    ErrorCode::ProtocolInvalid,
                    error.to_string(),
                ));
            }
            Err(error) => return Err(bridge_error("cannot read sandbox bridge response", error)),
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(response_timeout_error(
                request,
                "sandbox bridge response timed out; re-query accepted operations",
            ));
        }
        sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(100));
    }
}

fn read_bridge_response(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > (MAX_RESPONSE_BYTES + 1) as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bridge response is not a bounded regular file",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn decode_response(
    bytes: &[u8],
    request: &RequestEnvelope,
    definition: &devcoordinator2_api::OperationDefinition,
) -> Result<ResponseEnvelope, ProtocolError> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "daemon response exceeds size cap",
        ));
    }
    if definition.passive_wait() && bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(reconnectable_wait_error(
            request,
            "The Coordinator returned no wait result. Reconnect the same wait using its original identity.",
        ));
    }
    if bytes.is_empty() {
        let error = ProtocolError::new(
            ErrorCode::DaemonUnavailable,
            "The Coordinator returned no response.",
        );
        return Err(if definition.policy.read_only() {
            response_recovery(error, Some(definition.name))
        } else {
            error
        });
    }
    let response: ResponseEnvelope = serde_json::from_slice(bytes).map_err(|error| {
        ProtocolError::new(ErrorCode::ProtocolInvalid, "daemon response is invalid")
            .with_detail(error.to_string())
    })?;
    let (id, protocol) = match &response {
        ResponseEnvelope::Success { id, protocol, .. }
        | ResponseEnvelope::Failure { id, protocol, .. } => (id, protocol),
    };
    if *protocol != PROTOCOL_VERSION {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolUnsupported,
            "daemon response must use protocol 3",
        ));
    }
    if id != &request.id {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "daemon response id does not match request",
        ));
    }
    Ok(response)
}

fn write_bridge_request(
    directory: &Path,
    request: &Path,
    bytes: &[u8],
) -> Result<(), ProtocolError> {
    let metadata = std::fs::symlink_metadata(directory)
        .map_err(|error| bridge_error("sandbox bridge is unavailable", error))?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o1777 != 0o1777 {
        return Err(ProtocolError::new(
            ErrorCode::DaemonUnavailable,
            "sandbox bridge is unavailable",
        ));
    }
    let temporary = request.with_extension(format!("request.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .map_err(|error| bridge_error("cannot create sandbox bridge request", error))?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = std::fs::remove_file(&temporary);
        return Err(bridge_error("cannot write sandbox bridge request", error));
    }
    drop(file);
    std::fs::rename(temporary, request)
        .map_err(|error| bridge_error("cannot publish sandbox bridge request", error))
}

fn bridge_error(message: &str, error: std::io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::DaemonUnavailable, message).with_detail(error.to_string())
}

fn transport_error(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::DaemonUnavailable, "daemon connection failed")
        .with_detail(error.to_string())
}

fn request_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{nanos:x}{:x}", SEQUENCE.fetch_add(1, Ordering::Relaxed))
        .chars()
        .take(24)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::App;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn sandbox_bridge_client_round_trip_preserves_the_protocol_envelope() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(0o1777))
            .unwrap();
        let (signal, shutdown) = tokio::sync::watch::channel(false);
        let directory = temporary.path().to_owned();
        let bridge_directory = directory.clone();
        let bridge = tokio::spawn(async move {
            crate::sandbox_bridge::serve(
                Arc::new(App::new(Path::new("/run/test-daemon.sock"))),
                &bridge_directory,
                shutdown,
            )
            .await
        });
        let request = RequestEnvelope {
            protocol: PROTOCOL_VERSION,
            id: "a1b2c3d4".into(),
            operation: "ping".into(),
            params: serde_json::json!({}),
            client: ClientContext::default(),
        };
        let response = call_via_sandbox_bridge(
            &request,
            &directory,
            devcoordinator2_api::operation("ping").unwrap(),
        )
        .await
        .unwrap();
        assert!(response.is_ok());
        signal.send(true).unwrap();
        bridge.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn governed_catalog_reads_have_a_bounded_evidence_deadline_and_exact_retry() {
        for seconds in [11, 21] {
            let run = "t20261212T073106Z-a7cb24";
            let result = delayed_reply(
                "test.artifact.catalog",
                serde_json::json!({"path":"/private/worktree","check":"main","run_id":run}),
                seconds,
                seconds == 11,
            )
            .await;
            if seconds == 11 {
                assert!(result.unwrap().is_ok());
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.code, ErrorCode::DaemonUnavailable);
                assert!(!format!("{error:?}").contains("/private/worktree"));
                let guidance = error.recovery.unwrap();
                assert!(guidance.retryable && !guidance.waitable);
                assert_eq!(guidance.run_id.as_deref(), Some(run));
                assert_eq!(guidance.state.as_deref(), Some("artifact_response_timeout"));
                assert_eq!(
                    guidance.options[0].operation.as_deref(),
                    Some("test.artifact.catalog")
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn deployment_waits_for_the_result_beyond_the_ordinary_deadline() {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut encoded = String::new();
            stream.read_line(&mut encoded).await.unwrap();
            let request: RequestEnvelope = serde_json::from_str(&encoded).unwrap();
            let mut finished = Vec::new();
            stream.read_to_end(&mut finished).await.unwrap();
            tokio::time::advance(Duration::from_secs(11)).await;
            let response =
                ResponseEnvelope::success(request.id, serde_json::json!({"finished": true}))
                    .unwrap();
            stream
                .get_mut()
                .write_all(&serde_json::to_vec(&response).unwrap())
                .await
                .unwrap();
        });
        let result = call(
            &socket,
            "deployment.apply",
            serde_json::json!({}),
            ClientContext::default(),
        )
        .await;
        server.await.unwrap();
        assert!(result.unwrap().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn recovery_waits_for_verified_large_snapshot_results() {
        for operation in ["plan.recovery", "deployment.recovery"] {
            let mut params = serde_json::json!({
                "repository_id":"fixture-repository",
                "transaction_dir":"/fixture/recovery",
                "backup_sha256":"a".repeat(64)
            });
            if operation == "deployment.recovery" {
                params["deployment_id"] = "fixture-deployment".into();
            }
            let temporary = tempfile::tempdir().unwrap();
            let socket = temporary.path().join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut encoded = String::new();
                stream.read_line(&mut encoded).await.unwrap();
                let request: RequestEnvelope = serde_json::from_str(&encoded).unwrap();
                let mut finished = Vec::new();
                stream.read_to_end(&mut finished).await.unwrap();
                tokio::time::advance(Duration::from_secs(11)).await;
                let response =
                    ResponseEnvelope::success(request.id, serde_json::json!({"finished": true}))
                        .unwrap();
                stream
                    .get_mut()
                    .write_all(&serde_json::to_vec(&response).unwrap())
                    .await
                    .unwrap();
            });
            let result = call(&socket, operation, params, ClientContext::default()).await;
            assert!(result.unwrap().is_ok());
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn recovery_bridge_keeps_waiting_for_the_same_accepted_request() {
        let response =
            ResponseEnvelope::success("recovery1234", serde_json::json!({"status":"prepared"}))
                .unwrap();
        let bytes = serde_json::to_vec(&response).unwrap();
        for (operation, params, seconds) in [
            ("deployment.recovery", serde_json::json!({}), 11),
            (
                "project.checkout.remove.cancel",
                serde_json::json!({"project_id":"product","job_id":"sj0123456789abcdef01234567"}),
                61,
            ),
        ] {
            let reply = delayed_bridge_reply(operation, params, seconds, &bytes).await;
            assert!(reply.unwrap().is_ok());
        }
    }

    #[tokio::test]
    async fn missing_bridge_reply_preserves_read_wait_and_write_recovery() {
        use serde_json::json;
        let target = json!({"deployment_id":"fixture"});
        for (operation, params, retryable, waitable) in [
            ("deployment.status", target.clone(), true, false),
            ("deployment.stop", target.clone(), false, false),
            (
                "deployment.wait",
                json!({"deployment_id":"fixture","state":"ready","deadline_at":"2099-01-01T00:00:00Z"}),
                true,
                true,
            ),
        ] {
            let error = delayed_bridge_reply(operation, params, 1, b"")
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::DaemonUnavailable);
            let guidance = error.recovery.unwrap();
            assert_eq!(
                (guidance.retryable, guidance.waitable),
                (retryable, waitable)
            );
            if waitable {
                assert_eq!(guidance.deployment_id.as_deref(), Some("fixture"));
                assert_eq!(guidance.state.as_deref(), Some("reconnect_required"));
            }
        }
        let malformed = delayed_bridge_reply("deployment.status", target, 1, b"{")
            .await
            .unwrap_err();
        assert_eq!(malformed.code, ErrorCode::ProtocolInvalid);
    }

    async fn delayed_bridge_reply(
        operation: &str,
        params: Value,
        seconds: u64,
        bytes: &[u8],
    ) -> Result<ResponseEnvelope, ProtocolError> {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(0o1777))
            .unwrap();
        let directory = temporary.path().to_owned();
        let pending_directory = directory.clone();
        let request = RequestEnvelope {
            protocol: PROTOCOL_VERSION,
            id: "recovery1234".into(),
            operation: operation.into(),
            params,
            client: ClientContext::default(),
        };
        let pending = tokio::spawn(async move {
            let definition = devcoordinator2_api::operation(&request.operation).unwrap();
            call_via_sandbox_bridge(&request, &pending_directory, definition).await
        });
        for _ in 0..1024 {
            if directory.join("recovery1234.request").exists() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(directory.join("recovery1234.request").exists());
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
        assert!(!pending.is_finished());
        let response_path = directory.join("recovery1234.response");
        std::fs::write(&response_path, bytes).unwrap();
        tokio::time::resume();
        let result = timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap();
        assert!(!response_path.exists());
        result
    }

    #[tokio::test]
    async fn passive_wait_eof_returns_reconnectable_error_with_the_run_id() {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut encoded = String::new();
            stream.read_line(&mut encoded).await.unwrap();
            // Model a daemon restart before it can publish a wait response.
            drop(stream);
        });
        let result = call(
            &socket,
            "test.wait",
            serde_json::json!({
                "path":"/worktree",
                "run_id":"accepted-run",
                "deadline_at":"2099-01-01T00:00:00Z"
            }),
            ClientContext::default(),
        )
        .await
        .unwrap_err();
        server.await.unwrap();
        assert_eq!(result.code, ErrorCode::DaemonUnavailable);
        let recovery = result.recovery.expect("reconnectable wait guidance");
        assert!(recovery.retryable);
        assert!(recovery.waitable);
        assert_eq!(recovery.run_id.as_deref(), Some("accepted-run"));
        assert_eq!(recovery.options[0].operation.as_deref(), Some("test.wait"));
    }

    #[tokio::test]
    async fn a_lost_test_start_reply_requires_inspection_and_never_resubmits() {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        for operation in ["test.start", "test.retry"] {
            let mut params = serde_json::json!({"path":temporary.path()});
            if operation == "test.retry" {
                params["run_id"] = "t20261212T073106Z-a7cb24".into();
                params["check"] = "unit".into();
            }
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut raw = String::new();
                BufReader::new(stream).read_line(&mut raw).await.unwrap();
                let request: RequestEnvelope = serde_json::from_str(&raw).unwrap();
                assert_eq!(request.operation, operation);
                // Closing after the request was read gives the client no
                // information about whether the launch was accepted.
            };
            let (response, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(
                    call(&socket, operation, params, ClientContext::default()),
                    server
                )
            })
            .await
            .unwrap();
            let guidance = response.unwrap_err().recovery.unwrap();
            assert_eq!(
                guidance.state.as_deref(),
                Some("test_start_outcome_unknown")
            );
            assert!(!guidance.retryable && !guidance.waitable);
            assert_eq!(
                guidance.options[0].operation.as_deref(),
                Some("test.status")
            );
        }
        drop(listener);
        let error = call(
            &socket,
            "test.start",
            serde_json::json!({"path":temporary.path()}),
            ClientContext::default(),
        )
        .await
        .unwrap_err();
        let guidance = error.recovery.unwrap();
        assert_eq!(guidance.state.as_deref(), Some("test_start_not_connected"));
        assert!(guidance.retryable && !guidance.waitable);
        assert_eq!(guidance.options[0].operation.as_deref(), Some("test.start"));
    }

    async fn delayed_reply(
        operation: &'static str,
        params: Value,
        delay_seconds: u64,
        succeeds: bool,
    ) -> Result<ResponseEnvelope, ProtocolError> {
        let temporary = tempfile::tempdir().unwrap();
        let socket = temporary.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (ready_sender, ready_receiver) = tokio::sync::oneshot::channel();
        let (response_sender, response_receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut encoded = String::new();
            stream.read_line(&mut encoded).await.unwrap();
            let request: RequestEnvelope = serde_json::from_str(&encoded).unwrap();
            let mut finished = Vec::new();
            stream.read_to_end(&mut finished).await.unwrap();
            ready_sender.send(()).unwrap();
            response_receiver.await.unwrap();
            let response =
                ResponseEnvelope::success(request.id, serde_json::json!({"partial":true})).unwrap();
            let _ = stream
                .get_mut()
                .write_all(&serde_json::to_vec(&response).unwrap())
                .await;
        });
        let pending = tokio::spawn(async move {
            call(&socket, operation, params, ClientContext::default()).await
        });
        tokio::time::timeout(Duration::from_secs(2), ready_receiver)
            .await
            .expect("client must reach the mock transport")
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(delay_seconds)).await;
        let result = if succeeds {
            tokio::time::resume();
            response_sender.send(()).unwrap();
            pending.await.unwrap()
        } else {
            let result = timeout(Duration::from_secs(1), pending)
                .await
                .expect("client did not enforce its response deadline")
                .unwrap();
            tokio::time::resume();
            response_sender.send(()).unwrap();
            result
        };
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn checkout_receipt_deadline_covers_slow_probes_but_never_replays_a_write() {
        use devcoordinator2_api::recovery::Action;
        use serde_json::json;
        let job = "sj0123456789abcdef01234567";
        let reference = json!({"project_id":"fixture","job_id":job});
        let start = json!({"project_id":"fixture","plan_id":"plan","fingerprint":"private-fingerprint",
            "idempotency_key":"private-key","approval_receipt_id":"private-receipt"});
        let read = "project.checkout.remove.job";
        let cancel = "project.checkout.remove.cancel";
        let submit = "project.checkout.remove.start";
        for (operation, params, inspect, target) in [
            (read, reference.clone(), read, Some(job)),
            (cancel, reference, read, Some(job)),
            (submit, start.clone(), "storage.history", None),
        ] {
            let result = delayed_reply(operation, params.clone(), 61, true)
                .await
                .unwrap();
            assert!(
                matches!(result, ResponseEnvelope::Success {data,..} if data["partial"] == true)
            );
            let error = delayed_reply(operation, params, 101, false)
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::DaemonUnavailable);
            assert!(!format!("{error:?}").contains("private-"));
            let guidance = error.recovery.unwrap();
            assert!(!guidance.retryable && !guidance.waitable);
            assert_eq!(
                guidance.state.as_deref(),
                Some("checkout_removal_unconfirmed")
            );
            assert_eq!(guidance.options.len(), 1);
            let option = &guidance.options[0];
            assert_eq!(option.action, Action::Inspect);
            assert_eq!(option.operation.as_deref(), Some(inspect));
            assert_eq!(option.target.as_deref(), target);
        }
        let temp = tempfile::tempdir().unwrap();
        let failed = call(
            &temp.path().join("missing.sock"),
            submit,
            start,
            ClientContext::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(failed.code, ErrorCode::DaemonUnavailable);
        assert!(failed.message.contains("cannot reach daemon"));
        assert!(failed.recovery.is_none(), "connect failed before any write");
        let ordinary = delayed_reply("storage.job.status", json!({"job_id":job}), 11, false)
            .await
            .unwrap_err();
        assert_eq!(ordinary.code, ErrorCode::DaemonUnavailable);
        assert!(ordinary.recovery.is_none());
    }

    #[tokio::test]
    async fn lost_registration_reply_offers_only_inspection_without_private_inputs() {
        let id = "sa0123456789abcdef01234567";
        for target in [id, "/private/output"] {
            let error = delayed_reply(
                "storage.register",
                serde_json::json!({"artifact_id":target,"expected_revision":1,
                    "effect":"rebuildable","reason":"private-decision"}),
                11,
                false,
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::DaemonUnavailable);
            assert!(!format!("{error:?}").contains("private"));
            let guidance = error.recovery.unwrap();
            assert!(!guidance.retryable && !guidance.waitable);
            assert_eq!(guidance.options.len(), 1);
            let action = &guidance.options[0];
            assert_eq!(action.operation.as_deref(), Some("storage.artifact.get"));
            assert_eq!(action.target.as_deref(), (target == id).then_some(id));
        }
    }

    #[tokio::test]
    async fn completion_check_waits_for_the_source_inventory_on_both_transports() {
        let params = serde_json::json!({
            "path":"/tmp/fixture",
            "manifest":{
                "schema_version":1,"claim":"preliminary","source_sha256":"a".repeat(64),
                "capabilities":[{"id":"save","scope":"test_only","state":"fixture_only",
                    "expected_result":"saved data survives reload"}]
            }
        });
        let name = "completion.check";
        let result = delayed_reply(name, params.clone(), 16, true).await.unwrap();
        assert!(result.is_ok());
        let reply =
            ResponseEnvelope::success("recovery1234", serde_json::json!({"valid":true})).unwrap();
        let bytes = serde_json::to_vec(&reply).unwrap();
        let result = delayed_bridge_reply(name, params.clone(), 16, &bytes)
            .await
            .unwrap();
        assert!(result.is_ok());

        let error = delayed_reply(name, params, 21, false).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::DaemonUnavailable);
        assert_eq!(error.message, "daemon response timed out");
    }

    #[tokio::test]
    async fn review_reply_budget_is_bounded_without_extending_receipt_lookups() {
        for (operation, delay_seconds, succeeds) in [
            ("review.prepare", 16, true),
            ("review.record", 16, true),
            ("review.prepare", 21, false),
            ("review.receipt", 11, false),
            ("storage.history", 11, false),
        ] {
            let params = match operation {
                "review.prepare" => serde_json::json!({
                    "repository_id":"fixture", "window_start_ms":1, "window_end_ms":2
                }),
                "review.receipt" => serde_json::json!({"reference":"review-fixture@1"}),
                "storage.history" => {
                    serde_json::json!({"artifact_id":"private-fixture","before_ms":40,
                        "before_job_id":"private-cursor","limit":2})
                }
                "review.record" => serde_json::json!({
                    "expected_revision":0,
                    "record":{
                        "version":1,"repositoryId":"fixture","projectId":"fixture",
                        "windowStartMs":1,"windowEndMs":2,
                        "experiment":{
                            "hypothesis":"Transport fixture", "evidenceRefs":[],
                            "alternatives":[], "chosenAction":"Measure reply deadline",
                            "baseline":{"evidenceRefs":[],"interpretation":"Fixture","missingMeasurements":[]},
                            "successCriteria":"Expected transport deadline", "rollbackCondition":"Fixture",
                            "disposition":"inconclusive", "resultEvidenceRefs":[],
                            "scopeRepoId":"fixture", "preservesQuality":true,
                            "reason":"Transport fixture", "observations":[]
                        }
                    }
                }),
                _ => unreachable!(),
            };
            let result = delayed_reply(operation, params, delay_seconds, succeeds).await;
            assert_eq!(
                result.is_ok(),
                succeeds,
                "{operation} at {delay_seconds}s: {result:?}"
            );
            if operation == "storage.history" {
                let error = result.unwrap_err();
                assert_eq!(error.code, ErrorCode::DaemonUnavailable);
                assert!(!format!("{error:?}").contains("private-fixture"));
                assert!(!format!("{error:?}").contains("private-cursor"));
                let advice = error.recovery.expect("recover the same retained page");
                assert!(advice.retryable && !advice.waitable);
                assert_eq!(advice.options[0].operation.as_deref(), Some(operation));
                assert!(advice.options[0].effect.contains("before_job_id"));
            }
        }
    }
}
