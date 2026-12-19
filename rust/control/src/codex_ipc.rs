//! Same-owner Codex app-server IPC. Scope every connection to the configured
//! local socket, kernel peer and home. Never report raw peer errors or data.
use crate::config::CodexUsageSource;
use serde_json::{Value, json};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::time::Instant;
use tungstenite::{Message, WebSocket, protocol::WebSocketConfig};
#[path = "usage_api_notifications.rs"]
mod notifications;

pub(crate) const MAX_RESPONSE: usize = 2 * 1024 * 1024;
pub(crate) const MAX_REPLY_MESSAGES: usize = 64;
// A busy server can broadcast hundreds of updates during one source read.
// Bound both the number of notifications and their cumulative payload bytes.
pub(crate) const MAX_NOTIFICATIONS: usize = 4_096;
pub(crate) const MAX_NOTIFICATION_BYTES: usize = MAX_RESPONSE;
// Enforce the absolute deadline on every underlying I/O, including a peer
// that slowly streams one frame. A socket timeout alone resets on each read.
pub(crate) struct DeadlineStream {
    socket: UnixStream,
    deadline: Instant,
}
impl std::ops::Deref for DeadlineStream {
    type Target = UnixStream;
    fn deref(&self) -> &UnixStream {
        &self.socket
    }
}
impl io::Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        set_deadline(&self.socket, self.deadline)
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        self.socket.read(buffer)
    }
}
impl io::Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        set_deadline(&self.socket, self.deadline)
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        io::Write::write(&mut self.socket, buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.socket)
    }
}

pub(crate) fn connect(
    name: &str,
    source: &CodexUsageSource,
    deadline: Instant,
) -> Result<(WebSocket<DeadlineStream>, Value), String> {
    let path = source.api_socket.as_ref().ok_or("api_not_configured")?;
    let metadata = path.metadata().map_err(|_| "api_socket_unavailable")?;
    if !metadata.file_type().is_socket() || metadata.uid() != source.uid {
        return Err("api_socket_identity_mismatch".into());
    }
    let budget = deadline
        .checked_duration_since(Instant::now())
        .ok_or("query_budget_exhausted")?;
    // Connect has a deadline even when the server's accept queue is full.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| "api_unavailable")?;
    let stream = runtime.block_on(async {
        tokio::time::timeout(budget, tokio::net::UnixStream::connect(path))
            .await
            .map_err(|_| "query_budget_exhausted")?
            .map_err(|_| "api_unavailable")?
            .into_std()
            .map_err(|_| "api_unavailable")
    })?;
    stream
        .set_nonblocking(false)
        .map_err(|_| "api_unavailable")?;
    // Bind the configured same-owner source to the actual peer, including a replaced socket.
    if peer_uid(&stream)? != source.uid {
        return Err("api_peer_identity_mismatch".into());
    }
    set_deadline(&stream, deadline)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RESPONSE))
        .max_frame_size(Some(MAX_RESPONSE));
    let (mut socket, _) = tungstenite::client::client_with_config(
        "ws://localhost/rpc",
        DeadlineStream {
            socket: stream,
            deadline,
        },
        Some(config),
    )
    .map_err(|error| match error {
        tungstenite::HandshakeError::Failure(error) => transport_error(&error, "handshake"),
        tungstenite::HandshakeError::Interrupted(_) => "api_handshake_incomplete".into(),
    })?;
    let initialize = exchange(
        &mut socket,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":name,"version":env!("CARGO_PKG_VERSION")},
            "capabilities":{
                "experimentalApi":true,
                "optOutNotificationMethods":notifications::OPT_OUT_METHODS
            }
        }),
        deadline,
    )?;
    // Do not route a configured source to another account's daemon.
    if initialize.get("codexHome").and_then(Value::as_str) != source.codex_home.to_str() {
        return Err("api_source_identity_mismatch".into());
    }
    socket
        .send(Message::Text(
            json!({"method":"initialized"}).to_string().into(),
        ))
        .map_err(|_| "api_unavailable")?;
    Ok((socket, initialize))
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Result<u32, String> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err("api_unavailable".into());
    }
    Ok(credentials.uid)
}

#[cfg(target_vendor = "apple")]
fn peer_uid(stream: &UnixStream) -> Result<u32, String> {
    let mut uid = 0;
    let mut gid = 0;
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if result != 0 {
        return Err("api_unavailable".into());
    }
    u32::try_from(uid).map_err(|_| "api_unavailable".to_owned())
}

#[cfg(all(unix, not(any(target_os = "linux", target_vendor = "apple"))))]
fn peer_uid(_stream: &UnixStream) -> Result<u32, String> {
    Err("api_unavailable".into())
}

fn set_deadline(stream: &UnixStream, deadline: Instant) -> Result<(), String> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or("query_budget_exhausted")?;
    stream
        .set_read_timeout(Some(remaining))
        .and_then(|_| stream.set_write_timeout(Some(remaining)))
        .map_err(|_| "api_unavailable".into())
}
fn transport_error(error: &tungstenite::Error, stage: &str) -> String {
    if matches!(error, tungstenite::Error::Io(io) if matches!(io.kind(),io::ErrorKind::TimedOut|io::ErrorKind::WouldBlock))
    {
        format!("api_{stage}_timeout")
    } else {
        format!("api_{stage}_failed")
    }
}

fn is_notification(message: &Value) -> bool {
    // The app-server omits the JSON-RPC version. Requests (even with a null
    // ID), other replies and malformed envelopes keep the normal reply limit.
    message.get("id").is_none()
        && message.get("result").is_none()
        && message.get("error").is_none()
        && message
            .get("jsonrpc")
            .is_none_or(|version| version == "2.0")
        && message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| !method.trim().is_empty())
        && message
            .get("params")
            .is_none_or(|params| params.is_object() || params.is_array())
}

pub(crate) fn exchange(
    socket: &mut WebSocket<DeadlineStream>,
    id: u64,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, String> {
    let stage = match method {
        "initialize" => "initialize",
        "localUsage/repositoryIdentity" => "identity",
        _ => "summary",
    };
    set_deadline(socket.get_ref(), deadline)?;
    socket
        .send(Message::Text(
            json!({"id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .map_err(|error| transport_error(&error, stage))?;
    let mut remaining = MAX_REPLY_MESSAGES;
    let mut notifications = 0;
    let mut notification_bytes = 0;
    while remaining > 0 {
        set_deadline(socket.get_ref(), deadline)?;
        match socket
            .read()
            .map_err(|error| transport_error(&error, stage))?
        {
            Message::Text(text) => {
                let response: Value =
                    serde_json::from_str(&text).map_err(|_| "api_contract_unsupported")?;
                if response.get("id").and_then(Value::as_u64) == Some(id) {
                    return match (response.get("result"), response.get("error")) {
                        (Some(result), None) => Ok(result.clone()),
                        (None, Some(error)) => {
                            // Only recognize the producer's exact, public
                            // signals on their corresponding request. Never
                            // copy upstream text or data into reports or logs.
                            let reason = match error.get("code").and_then(Value::as_i64) {
                                Some(-32603)
                                    if method == "localUsage/summary"
                                        && params["includeReview"] == false
                                        && error["data"]["source"] == "usage-v2"
                                        && error["data"]["coverage"] == "unavailable"
                                        && error["data"]["retryable"] == true
                                        && matches!(
                                            error["data"]["reason"].as_str(),
                                            Some("reader_busy" | "snapshot_capacity_busy")
                                        ) =>
                                {
                                    "api_source_busy"
                                }
                                Some(-32603) => "api_source_unavailable",
                                Some(-32601) => "api_contract_unsupported",
                                Some(-32602)
                                    if method == "localUsage/summary"
                                        && params["expectedSnapshot"].is_string()
                                        && error["message"]
                                            == "local usage snapshot changed; restart pagination" =>
                                {
                                    "api_snapshot_expired"
                                }
                                Some(-32602) => "api_params_invalid",
                                Some(-32600 | -32700) => "api_request_invalid",
                                Some(_) => "api_source_error",
                                None => "api_contract_unsupported",
                            };
                            Err(reason.into())
                        }
                        _ => Err("api_contract_unsupported".into()),
                    };
                }
                // Opt-out is advisory. Discard broadcasts without retaining
                // their contents or restarting the absolute read deadline.
                if is_notification(&response) {
                    notifications += 1;
                    notification_bytes += text.len();
                    if notifications > MAX_NOTIFICATIONS
                        || notification_bytes > MAX_NOTIFICATION_BYTES
                    {
                        return Err("api_contract_unsupported".into());
                    }
                    continue;
                }
            }
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Err("api_contract_unsupported".into()),
        }
        remaining -= 1;
    }
    Err("api_contract_unsupported".into())
}
