use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

const KEY: &str = "item-request-9";
const THREAD: &str = "01928b7e-a8cb-7732-8220-31c020ce2310";
const UPLOAD: &str = "agent.runtime.telegram.upload";
const CHUNK: &str = "agent.runtime.telegram.chunk";
const SEND: &str = "agent.runtime.telegram.send";

fn receipt(key: &str, state: &str, n: u64) -> Value {
    let reason = match state {
        "failed" => Some("rejected"),
        "unconfirmed" => Some("delivery_uncertain"),
        _ => None,
    };
    json!({"request_key":key,"state":state,"received":n,"message_id":(state=="accepted").then_some(81),"reason":reason})
}

fn params() -> Value {
    json!({"path":"private-input","request_key":KEY,"chat_id":123,"caption":"private-caption"})
}

fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Exercise the real command grammar and framing against only a local,
// disposable Unix listener. The fixture cannot contact a configured bot.
async fn cli(
    dir: &Path,
    args: &[&str],
    input: &[u8],
    mut respond: impl FnMut(RequestEnvelope) -> Option<ResponseEnvelope>,
) -> Output {
    let socket_dir = tempfile::tempdir().unwrap();
    let socket = socket_dir.path().join("fixture.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_devcoordinator2"))
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TOKIO_WORKER_THREADS", "2")
        .env("DEVCOORDINATOR2_INSTANCE_ENV", dir.join("absent.env"))
        .env("DEVCOORDINATOR2_SOCKET", &socket)
        .env("CODEX_THREAD_ID", THREAD)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let output = tokio::time::timeout(Duration::from_secs(30), async {
        let _ = stdin.write_all(input).await;
        drop(stdin);
        let done = child.wait_with_output();
        tokio::pin!(done);
        loop {
            let stream = tokio::select! {
                result=&mut done => break result.unwrap(),
                connection=listener.accept() => connection.unwrap().0
            };
            let mut reader = BufReader::new(stream);
            let mut bytes = Vec::new();
            reader.read_until(b'\n', &mut bytes).await.unwrap();
            assert!(bytes.len() <= devcoordinator2_api::MAX_REQUEST_BYTES);
            let request = devcoordinator2_api::parse_request(&bytes).unwrap();
            assert_eq!(request.client.kind, devcoordinator2_api::ClientKind::Codex);
            assert_eq!(request.client.session.as_deref(), Some(THREAD));
            assert!(!String::from_utf8_lossy(&bytes).contains(dir.to_str().unwrap()));
            if let Some(response) = respond(request) {
                reader
                    .get_mut()
                    .write_all(&serde_json::to_vec(&response).unwrap())
                    .await
                    .unwrap();
            }
        }
    })
    .await
    .expect("file command blocked");
    for channel in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(channel);
        for private in ["private-", "cHJpdmF0ZS", dir.to_str().unwrap()] {
            assert!(!text.contains(private), "private CLI output");
        }
    }
    output
}

const COMMAND: &[&str] = &["telegram-send-file", "--params-file", "-"];

#[tokio::test]
async fn lost_commit_uses_status_once_and_text_sends_keep_their_contract() {
    let dir = tempfile::tempdir().unwrap();
    let data = b"private-dummy";
    let size = data.len() as u64;
    std::fs::write(dir.path().join("private-input"), data).unwrap();
    let mut sequence = Vec::new();
    let result = cli(
        dir.path(),
        COMMAND,
        params().to_string().as_bytes(),
        |request| {
            sequence.push(request.operation.clone());
            assert_eq!(request.params["request_key"], KEY);
            let value = match request.operation.as_str() {
                UPLOAD => receipt(KEY, "uploading", size),
                SEND => return None,
                "agent.runtime.telegram.status" => receipt(KEY, "accepted", size),
                _ => panic!("unexpected repeat after an interrupted commit"),
            };
            Some(ResponseEnvelope::success(request.id, value).unwrap())
        },
    )
    .await;
    assert!(result.status.success());
    assert_eq!(sequence, [UPLOAD, SEND, "agent.runtime.telegram.status"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["data"]["message_id"],
        81
    );

    sequence.clear();
    let result = cli(
        dir.path(),
        COMMAND,
        params().to_string().as_bytes(),
        |request| {
            sequence.push(request.operation.clone());
            match request.operation.as_str() {
                UPLOAD => Some(
                    ResponseEnvelope::success(request.id, receipt(KEY, "uploading", size)).unwrap(),
                ),
                SEND => None,
                "agent.runtime.telegram.status" => Some(ResponseEnvelope::failure(
                    request.id,
                    devcoordinator2_api::ProtocolError::new(
                        devcoordinator2_api::ErrorCode::DaemonUnavailable,
                        "private-error",
                    ),
                )),
                _ => panic!("unexpected repeat after an interrupted commit"),
            }
        },
    )
    .await;
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(sequence, [UPLOAD, SEND, "agent.runtime.telegram.status"]);
    assert!(String::from_utf8_lossy(&result.stdout).contains("original request_key"));

    // The operator may inspect the receipt directly in another CLI process.
    // Low-level calls must bind the same publisher, including old text sends.
    for (operation, input, response) in [
        (
            "agent.runtime.telegram.status",
            json!({"request_key": KEY}),
            receipt(KEY, "accepted", size),
        ),
        (
            UPLOAD,
            json!({"chat_id":123,"request_key":"manual","bytes":size,"kind":"document","filename":"private-input","sha256":digest(data)}),
            receipt("manual", "uploading", 0),
        ),
        (
            CHUNK,
            json!({"request_key":"manual","offset":0,"base64":STANDARD.encode(data)}),
            receipt("manual", "uploading", size),
        ),
        (
            SEND,
            json!({"chat_id":123,"text":"private-text"}),
            json!({}),
        ),
    ] {
        let result = cli(
            dir.path(),
            &["call", operation, "--params-file", "-"],
            input.to_string().as_bytes(),
            |request| {
                assert_eq!(request.operation, operation);
                assert!(request.params == input);
                Some(ResponseEnvelope::success(request.id, &response).unwrap())
            },
        )
        .await;
        assert!(result.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stdout).unwrap()["data"],
            response
        );
    }
}

#[tokio::test]
async fn interrupted_chunk_resumes_from_the_receipt_in_a_new_process() {
    let dir = tempfile::tempdir().unwrap();
    let size = 32768 + 21;
    let mut data = vec![3; size];
    data[32768..].fill(5);
    std::fs::write(dir.path().join("private-input"), &data).unwrap();
    let mut offsets = Vec::new();
    let mut previous_upload = None;
    for pass in 0..=1 {
        let result = cli(
            dir.path(),
            COMMAND,
            params().to_string().as_bytes(),
            |request| {
                assert_eq!(request.params["request_key"], KEY);
                let value = match request.operation.as_str() {
                    UPLOAD => {
                        if let Some(first) = &previous_upload {
                            assert!(first == &request.params);
                        }
                        previous_upload = Some(request.params);
                        receipt(KEY, "uploading", pass * 32768)
                    }
                    CHUNK => {
                        let offset = request.params["offset"].as_u64().unwrap() as usize;
                        offsets.push(offset);
                        let bytes = STANDARD
                            .decode(request.params["base64"].as_str().unwrap())
                            .unwrap();
                        assert!(bytes == data[offset..(offset + 32768).min(size)]);
                        if pass == 0 {
                            return None;
                        }
                        receipt(KEY, "uploading", size as u64)
                    }
                    SEND => {
                        assert_eq!(pass, 1);
                        receipt(KEY, "queued", size as u64)
                    }
                    _ => panic!("unexpected upload operation"),
                };
                Some(ResponseEnvelope::success(request.id, value).unwrap())
            },
        )
        .await;
        assert_eq!(result.status.code(), Some(if pass == 0 { 2 } else { 0 }));
    }
    assert_eq!(offsets, [0, 32768]);
}

#[tokio::test]
async fn oversized_images_fall_back_to_documents_unless_a_photo_is_required() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = 10 * 1024 * 1024 + 1;
    std::fs::File::create(dir.path().join("private-input.png"))
        .unwrap()
        .set_len(bytes)
        .unwrap();
    let mut input = params();
    input["path"] = json!("private-input.png");
    let mut called = false;
    let result = cli(
        dir.path(),
        COMMAND,
        input.to_string().as_bytes(),
        |request| {
            called = true;
            assert_eq!(request.operation, UPLOAD);
            assert_eq!(request.params["kind"], "document");
            Some(ResponseEnvelope::success(request.id, receipt(KEY, "accepted", bytes)).unwrap())
        },
    )
    .await;
    assert!(called && result.status.success());
    input["kind"] = json!("photo");
    let refused = cli(dir.path(), COMMAND, input.to_string().as_bytes(), |_| {
        panic!("oversized photo sent")
    })
    .await;
    assert_eq!(refused.status.code(), Some(2));
}

#[tokio::test]
async fn private_images_have_distinct_keys_and_resume_only_the_missing_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = vec![7u8; 2 * 32768 + 3];
    for (index, filename) in ["private-one.PNG", "private-two.jpg", "private-three.jpeg"]
        .iter()
        .enumerate()
    {
        let key = format!("item-{index}");
        data[0] = index as u8;
        let digest = digest(&data);
        std::fs::write(dir.path().join("private-input"), &data).unwrap();
        let mut input = params();
        input["request_key"] = json!(key);
        input["filename"] = json!(filename);
        let mut progress = if index == 1 { 32768usize } else { 0usize };
        let mut calls = 0;
        let state = ["queued", "failed", "unconfirmed"][index];
        let expected = json!({
            "chat_id":123,
            "kind":"photo",
            "filename":filename,
            "request_key":key,
            "bytes":data.len(),
            "sha256":digest,
            "caption":"private-caption"
        });
        let result = cli(
            dir.path(),
            COMMAND,
            input.to_string().as_bytes(),
            |request| {
                calls += 1;
                let response = match request.operation.as_str() {
                    UPLOAD => {
                        assert_eq!(calls, 1);
                        assert!(request.params == expected);
                        receipt(&key, "uploading", progress as u64)
                    }
                    CHUNK => {
                        assert_eq!(request.params["request_key"], key);
                        assert_eq!(request.params["offset"], progress);
                        let bytes = STANDARD
                            .decode(request.params["base64"].as_str().unwrap())
                            .unwrap();
                        let end = (progress + 32768).min(data.len());
                        assert!(bytes == data[progress..end]);
                        progress = end;
                        receipt(&key, "uploading", progress as u64)
                    }
                    SEND => {
                        assert_eq!(progress, data.len());
                        assert_eq!(request.params, json!({"chat_id":123,"request_key":key}));
                        receipt(&key, state, progress as u64)
                    }
                    _ => panic!("unexpected operation"),
                };
                Some(ResponseEnvelope::success(request.id, response).unwrap())
            },
        )
        .await;
        assert_eq!(calls, if index == 1 { 4 } else { 5 });
        assert_eq!(
            result.status.code(),
            Some(if state == "queued" { 0 } else { 1 })
        );
        let body: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(body["data"], receipt(&key, state, data.len() as u64));
    }
}

#[tokio::test]
async fn existing_receipts_never_replay_media_and_override_names_determine_type() {
    let dir = tempfile::tempdir().unwrap();
    let data = b"private-dummy";
    let size = data.len() as u64;
    std::fs::write(dir.path().join("private-input"), data).unwrap();
    for (name, forced, kind, state) in [
        ("private-audio.mp3", None, "audio", "accepted"),
        ("private-video.mP4", None, "video", "sending"),
        ("private-recording.ogg", None, "voice", "queued"),
        ("private-motion.gif", None, "animation", "accepted"),
        ("private-raw.png", Some("document"), "document", "failed"),
        ("private-opaque.bin", None, "document", "unconfirmed"),
        (
            "private-note.mp4",
            Some("video_note"),
            "video_note",
            "accepted",
        ),
        ("private-note.webp", Some("sticker"), "sticker", "accepted"),
        ("private-note.m4a", Some("voice"), "voice", "accepted"),
    ] {
        let mut input = params();
        input["filename"] = json!(name);
        if let Some(kind) = forced {
            input["kind"] = json!(kind);
        }
        input.as_object_mut().unwrap().remove("caption");
        std::fs::write(dir.path().join("private-request"), input.to_string()).unwrap();
        let mut called = false;
        let result = cli(
            dir.path(),
            &[
                "--client",
                "codex",
                "telegram-send-file",
                "--params-file",
                "private-request",
            ],
            b"",
            |request| {
                assert!(!called);
                called = true;
                assert_eq!(request.operation, UPLOAD);
                assert_eq!(request.params["kind"], kind);
                Some(ResponseEnvelope::success(request.id, receipt(KEY, state, size)).unwrap())
            },
        )
        .await;
        assert!(called);
        assert_eq!(
            result.status.success(),
            !matches!(state, "failed" | "unconfirmed")
        );
        let body: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(body["data"], receipt(KEY, state, size));
    }
}

#[tokio::test]
async fn invalid_receipts_and_a_changed_source_never_commit_or_disclose_the_input() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private-input");
    let payload = b"private-dummy";
    for case in [
        "unknown",
        "key",
        "offset",
        "accepted",
        "message_id",
        "stalled",
        "changed",
        "replaced",
        "late-change",
        "disappeared",
        "error",
        "busy",
        "lost",
    ] {
        std::fs::write(&file, payload).unwrap();
        let mut calls = 0;
        let result = cli(
            dir.path(),
            COMMAND,
            params().to_string().as_bytes(),
            |request| {
                calls += 1;
                assert!(calls <= 2 && request.operation != SEND);
                let mut answer = receipt(KEY, "uploading", 0);
                match case {
                    "unknown" => answer["raw_error"] = json!("private-secret"),
                    "key" => answer["request_key"] = json!("private-key"),
                    "offset" => answer["received"] = json!(1),
                    "accepted" => answer = receipt(KEY, "accepted", 0),
                    "message_id" => {
                        answer = receipt(KEY, "accepted", payload.len() as u64);
                        answer["message_id"] = Value::Null;
                    }
                    "changed" => {
                        std::fs::write(&file, b"private-other").unwrap();
                    }
                    "replaced" => {
                        let replacement = dir.path().join("private-replacement");
                        std::fs::write(&replacement, payload).unwrap();
                        std::fs::rename(replacement, &file).unwrap();
                    }
                    "late-change" => {
                        if request.operation == CHUNK {
                            std::fs::write(&file, b"private-other").unwrap();
                            answer = receipt(KEY, "uploading", payload.len() as u64);
                        }
                    }
                    "disappeared" => {
                        std::fs::remove_file(&file).unwrap();
                    }
                    "error" | "busy" => {
                        return Some(ResponseEnvelope::failure(
                            request.id,
                            devcoordinator2_api::ProtocolError::new(
                                if case == "busy" {
                                    devcoordinator2_api::ErrorCode::Busy
                                } else {
                                    devcoordinator2_api::ErrorCode::ParamsInvalid
                                },
                                "private-error",
                            ),
                        ));
                    }
                    "lost" => return None,
                    "stalled" => {}
                    _ => unreachable!(),
                }
                Some(ResponseEnvelope::success(request.id, answer).unwrap())
            },
        )
        .await;
        assert!(!result.status.success());
        if case == "busy" {
            assert!(String::from_utf8_lossy(&result.stdout).contains("identical inputs"));
        }
        assert_eq!(
            calls,
            if matches!(case, "stalled" | "late-change") {
                2
            } else {
                1
            }
        );
    }
}

#[tokio::test]
async fn unsafe_local_inputs_are_refused_before_any_rpc() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("private-input"), b"private-data").unwrap();
    std::fs::write(dir.path().join("private-empty"), b"").unwrap();
    std::fs::File::create(dir.path().join("private-big"))
        .unwrap()
        .set_len(50 * 1024 * 1024 + 1)
        .unwrap();
    std::os::unix::fs::symlink("private-input", dir.path().join("private-link")).unwrap();
    std::fs::write(dir.path().join("private-params"), params().to_string()).unwrap();
    std::os::unix::fs::symlink("private-params", dir.path().join("private-params-link")).unwrap();
    std::os::unix::fs::symlink(".", dir.path().join("private-parent")).unwrap();
    let pipe =
        std::ffi::CString::new(dir.path().join("private-pipe").as_os_str().as_bytes()).unwrap();
    // SAFETY: the name is NUL terminated and lives through this call.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o400) }, 0);
    let no_rpc = |_| -> Option<ResponseEnvelope> { panic!("unexpected upload") };
    for bad in [
        json!({"path":"."}),
        json!({"path":"private-empty"}),
        json!({"path":"private-pipe"}),
        json!({"path":"private-link"}),
        json!({"path":"private-parent/private-input"}),
        json!({"path":"private-big"}),
        json!({"path":"private-absent"}),
        json!({"filename":"../private-invalid"}),
        json!({"filename":" private-leading"}),
        json!({"filename":"private-scheme:asset"}),
        json!({"filename":"private-line\nsecond"}),
        json!({"filename":"a".repeat(161)}),
        json!({"filename":".."}),
        json!({"chat_id":0}),
        json!({"chat_id":-2}),
        json!({"kind":"private-invalid"}),
        json!({"kind":"sticker"}),
        json!({"kind":"video_note"}),
        json!({"request_key":"private invalid"}),
        json!({"request_key":"a".repeat(97)}),
        json!({"caption":"🎵".repeat(513)}),
        json!({"caption":"private-null\0"}),
        json!({"private-unknown":true}),
    ] {
        let mut input = params();
        input
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let result = cli(dir.path(), COMMAND, input.to_string().as_bytes(), no_rpc).await;
        assert_eq!(result.status.code(), Some(2));
    }
    let input = format!(
        "{}{}",
        params(),
        " ".repeat(devcoordinator2_api::MAX_REQUEST_BYTES)
    );
    assert!(
        !cli(dir.path(), COMMAND, input.as_bytes(), no_rpc)
            .await
            .status
            .success()
    );
    for name in ["private-params-link", "private-pipe", "private-absent"] {
        let result = cli(
            dir.path(),
            &["telegram-send-file", "--params-file", name],
            b"",
            no_rpc,
        )
        .await;
        assert_eq!(result.status.code(), Some(2));
    }
    let args = ["telegram-send-file", "private-raw-argument"];
    assert_eq!(
        cli(dir.path(), &args, b"", no_rpc).await.status.code(),
        Some(2)
    );
}
