//! A single provider turn may talk to its owner without placing user messages
//! on the ordinary daemon RPC, bridge, operation catalog or tracing path.

use devcoordinator2_api::{ErrorCode, MAX_REQUEST_BYTES, ProtocolError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

const ENVIRONMENT: &str = "DEVCOORDINATOR2_AGENT_INBOX";
const MAX_REPLY: usize = 1024 * 1024;
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The CLI returns only the successful payload. Never forward a handler's
/// diagnostic strings, request contents, paths or private recovery context.
#[derive(Serialize, Deserialize)]
enum Reply {
    Data(Value),
    Error(ErrorCode),
}

fn safe_error(code: ErrorCode) -> ProtocolError {
    let message = match code {
        ErrorCode::RequestTooLarge => "The inbox frame is too large. Request fewer messages.",
        ErrorCode::PermissionDenied => "This account cannot access the current agent turn.",
        ErrorCode::ParamsInvalid | ErrorCode::ProtocolInvalid => "Invalid agent inbox request.",
        ErrorCode::DaemonUnavailable => "The current Telegram agent turn is unavailable.",
        ErrorCode::WaitDeadlineReached => "The inbox timed out. Check delivery before retrying.",
        _ => "The agent inbox could not complete this request.",
    };
    ProtocolError::new(code, message)
}

fn unavailable() -> ProtocolError {
    safe_error(ErrorCode::DaemonUnavailable)
}

fn allowed_owner(owner: u32) -> bool {
    owner == 0
        || (cfg!(any(test, feature = "test-fixtures"))
            && owner == rustix::process::geteuid().as_raw())
}

pub(super) struct Channel {
    uid: u32,
    listener: UnixListener,
    path: PathBuf,
    // Removing the containing directory unlinks the socket on every exit.
    _directory: tempfile::TempDir,
}

impl Channel {
    pub(super) fn open(uid: u32) -> Result<Self, ProtocolError> {
        // The authorized Telegram account has its own existing sudo access.
        // Never start the provider as the daemon's root account.
        if (uid == 0 && !cfg!(test)) || !allowed_owner(rustix::process::geteuid().as_raw()) {
            return Err(safe_error(ErrorCode::PermissionDenied));
        }
        let directory = tempfile::Builder::new()
            .prefix(".dc2-inbox-")
            .rand_bytes(24)
            .tempdir_in("/tmp")
            .map_err(|_| unavailable())?;
        let path = directory
            .path()
            .join(devcoordinator2_worker::fresh_id().map_err(|_| unavailable())?);
        let listener = UnixListener::bind(&path).map_err(|_| unavailable())?;
        // The parent is initially 0700. Allow traversal only after the socket
        // is private and belongs to the provider, keeping the name unlistable.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .and_then(|_| chown(&path, Some(uid), None))
            .and_then(|_| {
                std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o711))
            })
            .map_err(|_| unavailable())?;
        Ok(Self {
            uid,
            listener,
            path,
            _directory: directory,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) async fn accept(&self) -> Result<Incoming<'_>, ProtocolError> {
        let (mut stream, _) = self.listener.accept().await.map_err(|_| unavailable())?;
        if !stream
            .peer_cred()
            .is_ok_and(|credentials| credentials.uid() == self.uid)
        {
            return Err(safe_error(ErrorCode::PermissionDenied));
        }
        let frame = timeout(FRAME_TIMEOUT, read_frame(&mut stream, MAX_REQUEST_BYTES))
            .await
            .map_err(|_| safe_error(ErrorCode::WaitDeadlineReached))?;
        // A provider can be cancelled midway through a request. Only an
        // accept error on the listener itself should stop the serving loop.
        let value = frame
            .map_err(|error| {
                if error.code == ErrorCode::DaemonUnavailable {
                    safe_error(ErrorCode::ProtocolInvalid)
                } else {
                    error
                }
            })
            .and_then(|payload| {
                serde_json::from_slice::<Value>(&payload)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| safe_error(ErrorCode::ParamsInvalid))
            });
        match value {
            Ok(value) => Ok(Incoming {
                stream,
                value,
                _turn: self,
            }),
            Err(error) => {
                let _ = send_reply(&mut stream, Reply::Error(error.code)).await;
                Err(error)
            }
        }
    }
}

pub(super) struct Incoming<'a> {
    stream: UnixStream,
    value: Value,
    _turn: &'a Channel,
}

impl Incoming<'_> {
    pub(super) fn take_value(&mut self) -> Value {
        self.value.take()
    }

    pub(super) async fn respond(
        mut self,
        result: Result<Value, ProtocolError>,
    ) -> Result<(), ProtocolError> {
        let reply = match result {
            Ok(value) => Reply::Data(value),
            Err(error) => Reply::Error(error.code),
        };
        send_reply(&mut self.stream, reply).await
    }
}

async fn read_frame(stream: &mut UnixStream, limit: usize) -> Result<Vec<u8>, ProtocolError> {
    let length = stream.read_u32().await.map_err(|_| unavailable())? as usize;
    if length > limit {
        return Err(safe_error(ErrorCode::RequestTooLarge));
    }
    let mut frame = vec![0; length];
    stream
        .read_exact(&mut frame)
        .await
        .map_err(|_| unavailable())?;
    Ok(frame)
}

async fn write_frame(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(bytes).await
}

// Enforce the bound while escaping JSON, including when a handler accidentally
// hands the transport a much larger page than requested.
fn encode(value: &impl Serialize, limit: usize) -> Result<Vec<u8>, ProtocolError> {
    struct Bounded(Vec<u8>, usize);
    impl Write for Bounded {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > self.1 - self.0.len() {
                return Err(io::Error::other("agent inbox frame too large"));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Bounded(Vec::new(), limit);
    serde_json::to_writer(&mut buffer, value)
        .map_err(|_| safe_error(ErrorCode::RequestTooLarge))?;
    Ok(buffer.0)
}

async fn send_reply(stream: &mut UnixStream, reply: Reply) -> Result<(), ProtocolError> {
    let (bytes, result) = match encode(&reply, MAX_REPLY) {
        Ok(bytes) => (bytes, Ok(())),
        Err(error) => (encode(&Reply::Error(error.code), MAX_REPLY)?, Err(error)),
    };
    timeout(FRAME_TIMEOUT, write_frame(stream, &bytes))
        .await
        .map_err(|_| safe_error(ErrorCode::WaitDeadlineReached))?
        .map_err(|_| unavailable())?;
    result
}

/// Local CLI entry point. Never fall back to a configured service or bridge.
pub async fn request(value: Value) -> Result<Value, ProtocolError> {
    let path = std::env::var_os(ENVIRONMENT).ok_or_else(unavailable)?;
    request_at(Path::new(&path), value).await
}

pub(super) async fn request_at(path: &Path, value: Value) -> Result<Value, ProtocolError> {
    if !value.is_object() {
        return Err(safe_error(ErrorCode::ParamsInvalid));
    }
    let bytes = encode(&value, MAX_REQUEST_BYTES)?;
    let parent = path.parent().ok_or_else(unavailable)?;
    if !path.is_absolute()
        || parent.parent() != Some(Path::new("/tmp"))
        || !parent
            .file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b".dc2-inbox-"))
    {
        return Err(unavailable());
    }
    let directory = std::fs::symlink_metadata(parent).map_err(|_| unavailable())?;
    let socket = std::fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !directory.is_dir()
        || !allowed_owner(directory.uid())
        || directory.mode() & 0o7777 != 0o711
        || !socket.file_type().is_socket()
        || socket.uid() != rustix::process::geteuid().as_raw()
        || socket.mode() & 0o7777 != 0o600
    {
        return Err(safe_error(ErrorCode::PermissionDenied));
    }
    timeout(REQUEST_TIMEOUT, async {
        let mut stream = UnixStream::connect(path).await.map_err(|_| unavailable())?;
        if stream.peer_cred().map_err(|_| unavailable())?.uid() != directory.uid() {
            return Err(safe_error(ErrorCode::PermissionDenied));
        }
        write_frame(&mut stream, &bytes)
            .await
            .map_err(|_| unavailable())?;
        let bytes = read_frame(&mut stream, MAX_REPLY).await?;
        match serde_json::from_slice::<Reply>(&bytes).map_err(|_| unavailable())? {
            Reply::Data(value) => Ok(value),
            Reply::Error(code) => Err(safe_error(code)),
        }
    })
    .await
    .map_err(|_| safe_error(ErrorCode::WaitDeadlineReached))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "supply candidate DEVCOORDINATOR2_TEST_CLI built with test-fixtures"]
    async fn private_inbox_cli_uses_only_the_current_channel_and_standard_input() {
        let uid = rustix::process::geteuid().as_raw();
        assert_ne!(uid, 0);
        cli_round_trip(uid).await;
    }

    #[tokio::test]
    #[ignore = "run this exact fixture via sudo with an absolute candidate DEVCOORDINATOR2_TEST_CLI"]
    async fn root_listener_accepts_only_the_invoking_unprivileged_account() {
        assert_eq!(rustix::process::geteuid().as_raw(), 0);
        let uid: u32 = std::env::var("SUDO_UID").unwrap().parse().unwrap();
        assert_ne!(uid, 0);
        cli_round_trip(uid).await;
    }

    async fn cli_round_trip(uid: u32) {
        use std::process::Stdio;
        let binary =
            PathBuf::from(std::env::var_os("DEVCOORDINATOR2_TEST_CLI").expect("candidate CLI"));
        assert!(binary.is_absolute());
        let channel = Channel::open(uid).unwrap();
        let mut command = if rustix::process::geteuid().as_raw() == 0 {
            let directory = std::fs::symlink_metadata(channel.path().parent().unwrap()).unwrap();
            let socket = std::fs::symlink_metadata(channel.path()).unwrap();
            assert_eq!((directory.uid(), directory.mode() & 0o7777), (0, 0o711));
            assert_eq!((socket.uid(), socket.mode() & 0o7777), (uid, 0o600));
            // Root can bypass the filesystem check, but its kernel credentials
            // do not authorize a command addressed to another Unix account.
            let wrong = UnixStream::connect(channel.path()).await.unwrap();
            assert!(
                matches!(channel.accept().await, Err(e) if e.code==ErrorCode::PermissionDenied)
            );
            drop(wrong);
            // Use the real transient service launcher and an isolated
            // account-owned workspace. No provider, network or live state.
            let home = tempfile::tempdir().unwrap();
            let account = crate::usage::user_record(uid).unwrap();
            std::os::unix::fs::chown(home.path(), Some(uid), Some(account.gid)).unwrap();
            let workspace =
                crate::persistent_agent::workspace::prepare(home.path(), uid, account.gid).unwrap();
            let launch = crate::persistent_agent::LaunchSpec {
                provider: devcoordinator2_api::persistent_agent::Provider::Codex,
                uid,
                executable: binary.clone(),
                home: home.path().to_owned(),
                working_directory: workspace.clone(),
                arguments: vec!["agent-inbox".into()],
                environment: vec![
                    ("HOME".into(), home.path().as_os_str().to_owned()),
                    (
                        "DEVCOORDINATOR2_AGENT_WORKSPACE".into(),
                        workspace.as_os_str().to_owned(),
                    ),
                    (
                        "DEVCOORDINATOR2_SOCKET".into(),
                        channel.path().as_os_str().to_owned(),
                    ),
                    (ENVIRONMENT.into(), channel.path().as_os_str().to_owned()),
                ],
            };
            let (mut service, _) = super::super::service_command(&launch).unwrap();
            let exchange = async {
                let mut incoming = channel.accept().await.unwrap();
                assert_eq!(incoming.take_value(), json!({}));
                incoming.respond(Ok(json!({"ok":true}))).await.unwrap();
            };
            let (output, ()) = timeout(Duration::from_secs(30), async {
                tokio::join!(service.output(), exchange)
            })
            .await
            .unwrap();
            let output = output.unwrap();
            assert!(output.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                json!({"ok":true})
            );
            let mut launcher = tokio::process::Command::new("/usr/bin/setpriv");
            launcher
                .arg(format!("--reuid={uid}"))
                .arg(format!("--regid={}", account.gid))
                .args(["--init-groups", "--no-new-privs", "--"])
                .arg(&binary);
            launcher
        } else {
            tokio::process::Command::new(&binary)
        };
        command
            .env_clear()
            .current_dir("/")
            .env("DEVCOORDINATOR2_SOCKET", channel.path())
            .arg("agent-inbox")
            .kill_on_drop(true);
        let stale = timeout(Duration::from_secs(8), command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            !stale.status.success(),
            "A regular daemon path cannot authorize a turn."
        );
        let request = json!({"reply":"private test 🌿"});
        let mut child = command
            .env(ENVIRONMENT, channel.path())
            .args(["--params-file", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(request.to_string().as_bytes())
            .await
            .unwrap();
        drop(stdin);
        let mut incoming = timeout(Duration::from_secs(8), channel.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(incoming.take_value(), request);
        let reply = json!({"received":true});
        incoming.respond(Ok(reply.clone())).await.unwrap();
        let result = timeout(Duration::from_secs(8), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
            reply
        );
        assert!(result.stderr.is_empty());
    }

    #[tokio::test]
    async fn private_inbox_is_a_single_turn_with_real_kernel_credentials() {
        let uid = rustix::process::geteuid().as_raw();
        let mut channel = Channel::open(uid).unwrap();
        let path = channel.path().to_owned();
        let parent = path.parent().unwrap();
        let directory = std::fs::symlink_metadata(parent).unwrap();
        let socket = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!((directory.uid(), directory.mode() & 0o7777), (uid, 0o711));
        assert_eq!((socket.uid(), socket.mode() & 0o7777), (uid, 0o600));
        assert!(socket.file_type().is_socket());
        // This peer is connecting with the correct socket permissions, while
        // the server expects a different UID. Permission bits alone cannot grant access.
        channel.uid = uid.wrapping_add(1);
        let intruder = UnixStream::connect(&path).await.unwrap();
        assert!(matches!(channel.accept().await, Err(e) if e.code == ErrorCode::PermissionDenied));
        drop(intruder);
        channel.uid = uid;
        let request = json!({"reply":"Use 1st one 🌿"});
        let response = json!({"messages":[{"id":"fixture","text":"ok"}]});
        let (reply, ()) = tokio::join!(request_at(&path, request.clone()), async {
            let mut message = channel.accept().await.unwrap();
            assert_eq!(message.take_value(), request);
            assert!(message.take_value().is_null());
            message.respond(Ok(response.clone())).await.unwrap();
        });
        assert_eq!(reply.unwrap(), response);
        let (reply, ()) = tokio::join!(request_at(&path, json!({})), async {
            let message = channel.accept().await.unwrap();
            message
                .respond(Err(ProtocolError::new(
                    ErrorCode::ParamsInvalid,
                    "private text",
                )
                .with_detail("private detail")))
                .await
                .unwrap();
        });
        let error = reply.unwrap_err();
        assert_eq!(error.code, ErrorCode::ParamsInvalid);
        assert!(!error.message.contains("private text") && error.detail.is_empty());
        drop(channel);
        assert!(!path.exists() && !parent.exists());
        let next = Channel::open(uid).unwrap();
        assert_ne!(next.path(), path);
        assert!(request_at(&path, json!({})).await.is_err());
        assert!(
            timeout(Duration::from_millis(40), next.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unrelated_sockets_malformed_frames_and_oversize_results_stay_private() {
        let temp = tempfile::tempdir().unwrap();
        let other_path = temp.path().join("unrelated");
        let other = UnixListener::bind(&other_path).unwrap();
        assert!(request_at(&other_path, json!({})).await.is_err());
        assert!(
            timeout(Duration::from_millis(40), other.accept())
                .await
                .is_err()
        );

        let channel = Channel::open(rustix::process::geteuid().as_raw()).unwrap();
        let path = channel.path();
        assert_eq!(
            request_at(path, json!({"oversized":"x".repeat(MAX_REQUEST_BYTES)}))
                .await
                .unwrap_err()
                .code,
            ErrorCode::RequestTooLarge
        );
        let mut peer = UnixStream::connect(path).await.unwrap();
        peer.write_u32(u32::MAX).await.unwrap();
        assert!(matches!(channel.accept().await, Err(e) if e.code == ErrorCode::RequestTooLarge));
        let mut abandoned = UnixStream::connect(path).await.unwrap();
        abandoned.write_u32(32).await.unwrap();
        drop(abandoned);
        assert!(matches!(channel.accept().await, Err(e) if e.code == ErrorCode::ProtocolInvalid));
        let mut bad = UnixStream::connect(path).await.unwrap();
        write_frame(&mut bad, b"private malformed text")
            .await
            .unwrap();
        assert!(matches!(channel.accept().await, Err(e) if e.code == ErrorCode::ParamsInvalid));
        let reply = read_frame(&mut bad, MAX_REPLY).await.unwrap();
        assert!(
            !String::from_utf8(reply)
                .unwrap()
                .contains("private malformed text")
        );
        let (reply, ()) = tokio::join!(request_at(path, json!({})), async {
            let incoming = channel.accept().await.unwrap();
            let failure = incoming
                .respond(Ok(json!({"too_many":"x".repeat(MAX_REPLY)})))
                .await
                .unwrap_err();
            assert_eq!(failure.code, ErrorCode::RequestTooLarge);
        });
        assert_eq!(reply.unwrap_err().code, ErrorCode::RequestTooLarge);
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_inbox_request_cannot_hold_the_turn() {
        let channel = Channel::open(rustix::process::geteuid().as_raw()).unwrap();
        let mut client = UnixStream::connect(channel.path()).await.unwrap();
        client.write_u32(32).await.unwrap();
        assert!(
            matches!(channel.accept().await, Err(e) if e.code == ErrorCode::WaitDeadlineReached)
        );
    }
}
