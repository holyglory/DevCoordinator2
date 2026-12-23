//! Exercise the real CLI against a disposable Unix socket. The fake Hub
//! issues distinctive inert values. No live registration is performed.
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Output, Stdio};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::process::{Child, Command};
#[cfg(target_os = "linux")]
use {
    base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD},
    devcoordinator2_api::RequestEnvelope,
    std::os::unix::fs::MetadataExt,
    tokio::io::{AsyncBufReadExt, BufReader},
};

const SAVED: &[u8] = b"{\"status\":\"profile_saved\"}\n";
const INVALID: &[u8] = b"{\"status\":\"registration_not_sent\"}\n";
#[cfg(target_os = "linux")]
const UNKNOWN: &[u8] = b"{\"status\":\"registration_unconfirmed\"}\n";
#[cfg(target_os = "linux")]
const ID: &str = "a0000000012345678";
const MARKER: &str = "never-echo-this-private-marker";

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_devcoordinator2"));
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TOKIO_WORKER_THREADS", "2")
        .env("RUST_LOG", "trace")
        .env("DEVCOORDINATOR2_INSTANCE_ENV", root.join("absent.env"))
        .env("DEVCOORDINATOR2_SOCKET", root.join("hub.sock"))
        .arg("agent-hub-register-private")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn assert_result(out: Output, expected: &[u8]) {
    assert_eq!(out.status.success(), expected == SAVED);
    assert_eq!(out.stdout, expected);
    assert!(out.stderr.is_empty(), "unexpected terminal diagnostic");
}

async fn start(root: &Path, profile: &Path, input: &[u8]) -> Child {
    let mut child = command(root).arg("--profile").arg(profile).spawn().unwrap();
    let mut writer = child.stdin.take().unwrap();
    // A client may reject the destination before consuming stdin.
    let _ = writer.write_all(input).await;
    child
}

fn fixture() -> (tempfile::TempDir, std::path::PathBuf, UnixListener) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("profiles");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let listener = UnixListener::bind(root.path().join("hub.sock")).unwrap();
    (root, dir.join("identity.json"), listener)
}

fn input(callback: bool) -> Value {
    let mut value = json!({"display_name":MARKER,"space":"private"});
    if callback {
        value["callback_url"] = json!("https://example.invalid/fixture");
    }
    value
}

#[cfg(target_os = "linux")]
async fn accept(listener: &UnixListener, callback: bool) -> (tokio::net::UnixStream, Value) {
    let (stream, _) = tokio::time::timeout(std::time::Duration::from_secs(8), listener.accept())
        .await
        .expect("private client did not reach the disposable Hub")
        .unwrap();
    let mut stream = BufReader::new(stream);
    let mut request = Vec::new();
    stream.read_until(b'\n', &mut request).await.unwrap();
    let request: RequestEnvelope = devcoordinator2_api::parse_request(&request).unwrap();
    assert_eq!(request.operation, "agent.hub.register");
    assert_eq!(request.params["space"], "private");
    assert_eq!(request.params["display_name"], MARKER);
    assert_eq!(
        request.params["callback_url"],
        input(callback)["callback_url"]
    );
    let mut response = json!({"protocol":3,"id":request.id,"ok":true,"data":{
        "agent":{"agent_id":ID,"handle":"agent-0000000012345678","space":"private",
            "display_name":MARKER,"state":"active","capabilities":[],
            "lease_expires_at":"2027-01-02T00:00:00Z","callback_configured":callback},
        "lease_seconds":90, "token":URL_SAFE_NO_PAD.encode([42;32])
    }});
    if callback {
        response["data"]["callback_secret"] = json!(URL_SAFE_NO_PAD.encode([37; 32]));
    }
    (stream.into_inner(), response)
}

#[cfg(target_os = "linux")]
async fn respond(mut stream: tokio::net::UnixStream, bytes: &[u8], child: Child) -> Output {
    let _ = stream.write_all(bytes).await;
    drop(stream);
    child.wait_with_output().await.unwrap()
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn unsupported_private_profile_creation_never_contacts_the_hub() {
    let (root, path, listener) = fixture();
    let dir = path.parent().unwrap().canonicalize().unwrap();
    for callback in [false, true] {
        let child = start(
            root.path(),
            &dir.join("identity.json"),
            input(callback).to_string().as_bytes(),
        )
        .await;
        assert_result(child.wait_with_output().await.unwrap(), INVALID);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert_no_request(&listener).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn private_profiles_are_owner_only_atomic_and_never_echo_registration_fields() {
    for callback in [false, true] {
        let (root, path, listener) = fixture();
        let data = input(callback).to_string();
        let child = start(root.path(), &path, data.as_bytes()).await;
        let (stream, response) = accept(&listener, callback).await;
        assert!(!path.exists());
        let rival = start(root.path(), &path, data.as_bytes()).await;
        assert_result(rival.wait_with_output().await.unwrap(), INVALID);
        assert_result(
            respond(stream, response.to_string().as_bytes(), child).await,
            SAVED,
        );
        let info = path.symlink_metadata().unwrap();
        assert!(info.is_file());
        assert_eq!(info.nlink(), 1);
        assert_eq!(info.mode() & 0o7777, 0o600);
        assert_eq!(info.uid(), rustix::process::geteuid().as_raw());
        let actual: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut expected = json!({"agent_id":ID,"token":response["data"]["token"]});
        if callback {
            expected["callback_secret"] = response["data"]["callback_secret"].clone();
        }
        assert_eq!(actual, expected);
        let retry = start(root.path(), &path, data.as_bytes()).await;
        assert_result(retry.wait_with_output().await.unwrap(), INVALID);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert_no_request(&listener).await;
    }
}

async fn assert_no_request(listener: &UnixListener) {
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn invalid_input_or_unsafe_profile_never_sends_registration() {
    let (root, path, listener) = fixture();
    let dir = path.parent().unwrap();
    let data = input(false).to_string();
    let child = command(root.path()).arg(MARKER).output().await.unwrap();
    assert_result(child, INVALID);
    for invalid in [
        MARKER.to_owned(),
        "x".repeat(65537),
        json!({"display_name":MARKER,"space":"public"}).to_string(),
    ] {
        let child = start(root.path(), &path, invalid.as_bytes()).await;
        assert_result(child.wait_with_output().await.unwrap(), INVALID);
    }
    let linked = root.path().join("linked");
    symlink(dir, &linked).unwrap();
    symlink("does-not-exist", dir.join("target-link")).unwrap();
    for invalid in [
        linked.join("file"),
        dir.join("target-link"),
        dir.join(".git"),
        dir.join("../profiles/file"),
        "profiles/relative".into(),
    ] {
        let child = start(root.path(), &invalid, data.as_bytes()).await;
        assert_result(child.wait_with_output().await.unwrap(), INVALID);
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
    let child = start(root.path(), &path, data.as_bytes()).await;
    assert_result(child.wait_with_output().await.unwrap(), INVALID);
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.path().join(".git"), "gitdir: elsewhere").unwrap();
    let child = start(root.path(), &path, data.as_bytes()).await;
    assert_result(child.wait_with_output().await.unwrap(), INVALID);
    fs::remove_file(root.path().join(".git")).unwrap();
    for name in ["refs", "objects"] {
        fs::create_dir(root.path().join(name)).unwrap();
    }
    fs::write(root.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let child = start(root.path(), &path, data.as_bytes()).await;
    assert_result(child.wait_with_output().await.unwrap(), INVALID);
    assert!(!path.exists());
    assert_no_request(&listener).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_private_write_keeps_the_directory_empty_and_the_result_uncertain() {
    let (root, path, listener) = fixture();
    let mut cmd = command(root.path());
    // SAFETY: In this disposable child only, use async-signal-safe syscalls
    // to turn a full-file signal into the write error the caller must handle.
    unsafe {
        cmd.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 1,
                rlim_max: 1,
            };
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.arg("--profile").arg(&path).spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input(false).to_string().as_bytes())
        .await
        .unwrap();
    let (stream, response) = accept(&listener, false).await;
    assert_result(
        respond(stream, response.to_string().as_bytes(), child).await,
        UNKNOWN,
    );
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
    assert_no_request(&listener).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn unconfirmed_registration_never_retries_or_leaks_and_never_clobbers_a_race() {
    let (root, path, listener) = fixture();
    for scenario in [
        "truncated",
        "oversized",
        "error",
        "wrong-id",
        "malformed",
        "wrong-space",
        "bad-token",
        "bad-callback",
        "duplicate",
        "concurrent",
        "changed-mode",
        "directory-replaced",
    ] {
        let child = start(root.path(), &path, input(true).to_string().as_bytes()).await;
        let (stream, mut response) = accept(&listener, true).await;
        let dir = path.parent().unwrap();
        let raw = match scenario {
            "truncated" => {let mut raw = response.to_string(); raw.pop(); raw}
            "oversized" => format!("{}{}", response, " ".repeat(262145)),
            "error" => json!({"id":response["id"],"protocol":3,"ok":false,"error":{"code":"permission_denied","message":MARKER,"detail":response["data"]}}).to_string(),
            "malformed" => format!("[{MARKER}"),
            "wrong-id" => { response["id"] = json!(MARKER); response.to_string() }
            "wrong-space" => {response["data"]["agent"]["space"] = json!("public"); response.to_string()}
            "bad-token" => {response["data"]["token"] = json!(MARKER); response.to_string()}
            "bad-callback" => {response["data"]["callback_secret"] = Value::Null;response.to_string()}
            "duplicate" => response.to_string().replace("\"token\":", "\"token\":\"duplicate\",\"token\":"),
            "concurrent" => {fs::write(&path, "original").unwrap(); response.to_string()}
            "changed-mode" => {fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();response.to_string()}
            "directory-replaced" => {
                fs::rename(dir, root.path().join("original")).unwrap();
                fs::create_dir(dir).unwrap();
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
                response.to_string()
            }
            _ => unreachable!(),
        };
        assert_result(respond(stream, raw.as_bytes(), child).await, UNKNOWN);
        if scenario == "concurrent" {
            assert_eq!(fs::read(&path).unwrap(), b"original");
            fs::remove_file(&path).unwrap();
        }
        if scenario == "changed-mode" {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        if scenario == "directory-replaced" {
            assert_eq!(
                fs::read_dir(root.path().join("original")).unwrap().count(),
                0
            );
        }
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }
    let mut child = start(root.path(), &path, input(false).to_string().as_bytes()).await;
    let (_stream, _) = accept(&listener, false).await;
    child.kill().await.unwrap();
    let out = child.wait_with_output().await.unwrap();
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
    assert_no_request(&listener).await;
}
