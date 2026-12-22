//! Private attachment transfer. Paths and unsanitized RPC errors stay
//! local. A commit can be observed by key after a disconnect, never replayed.
use super::call;
use base64::{Engine, engine::general_purpose::STANDARD};
use devcoordinator2_api::{
    ClientContext, ErrorCode, MAX_REQUEST_BYTES, ProtocolError, ResponseEnvelope,
    persistent_agent::{
        TELEGRAM_CHUNK_BYTES as CHUNK, TELEGRAM_MAX_BYTES as MAX_FILE,
        TELEGRAM_PHOTO_MAX_BYTES as MAX_PHOTO, TelegramKind, TelegramReceipt, TelegramState,
    },
};
use rustix::fs::{self, Mode, OFlags};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    chat_id: i64,
    request_key: String,
    path: PathBuf,
    filename: Option<String>,
    kind: Option<TelegramKind>,
    #[serde(default)]
    caption: String,
}

fn invalid(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}

fn unreadable() -> ProtocolError {
    invalid("Use an accessible regular file without symbolic links.")
}

fn changed() -> ProtocolError {
    invalid(
        "The local file changed or became unreadable. Check the original file and upload receipt before continuing.",
    )
}

fn unverified() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ProtocolInvalid,
        "Telegram delivery is unverified. Check agent.runtime.telegram.status with the original request_key. Resume only an interrupted upload with identical inputs.",
    )
}

fn open(path: &Path) -> Result<(File, Metadata), ProtocolError> {
    // Refuse devices and pipes before opening them. The descriptor must
    // still identify the same regular file after path resolution.
    let before = std::fs::symlink_metadata(path).map_err(|_| unreadable())?;
    if !before.is_file() {
        return Err(unreadable());
    }
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
    #[cfg(target_os = "linux")]
    let fd = fs::openat2(
        fs::CWD,
        path,
        flags,
        Mode::empty(),
        fs::ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| unreadable())?;
    #[cfg(not(target_os = "linux"))]
    let fd = {
        let mut dir =
            fs::open(".", flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| unreadable())?;
        let mut parts = path.components().peekable();
        while let Some(part) = parts.next() {
            let mode = if parts.peek().is_some() {
                flags | OFlags::DIRECTORY
            } else {
                flags
            };
            dir = fs::openat(&dir, part.as_os_str(), mode, Mode::empty())
                .map_err(|_| unreadable())?;
        }
        dir
    };
    let file = File::from(fd);
    let meta = file.metadata().map_err(|_| unreadable())?;
    if !meta.is_file() || !same(&before, &meta) {
        return Err(unreadable());
    }
    Ok((file, meta))
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

fn stable(path: &Path, original: &Metadata) -> Result<(), ProtocolError> {
    let (_, now) = open(path).map_err(|_| changed())?;
    if !same(original, &now) {
        return Err(changed());
    }
    Ok(())
}

fn read_input(path: &Path) -> Result<Input, ProtocolError> {
    let mut buffer = Vec::new();
    let parse_error = || {
        invalid(
            "Supply private JSON up to 64 KiB with chat_id, request_key, path and optional kind, filename and caption.",
        )
    };
    let mut read = |input: &mut dyn Read| {
        input
            .take(MAX_REQUEST_BYTES as u64 + 1)
            .read_to_end(&mut buffer)
            .map_err(|_| parse_error())?;
        if buffer.len() > MAX_REQUEST_BYTES {
            return Err(parse_error());
        }
        serde_json::from_slice::<Input>(&buffer).map_err(|_| parse_error())
    };
    if path == Path::new("-") {
        return read(&mut std::io::stdin().lock());
    }
    let (mut file, before) = open(path)?;
    if before.len() > MAX_REQUEST_BYTES as u64 {
        return Err(parse_error());
    }
    let request = read(&mut file)?;
    stable(path, &before)?;
    Ok(request)
}

fn default_kind(filename: &str, bytes: u64) -> TelegramKind {
    use TelegramKind::*;
    let extension = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" if bytes <= MAX_PHOTO => Photo,
        "mp3" | "m4a" => Audio,
        "mp4" => Video,
        "ogg" | "oga" | "opus" => Voice,
        "gif" => Animation,
        _ => Document,
    }
}

struct Transfer<'a> {
    socket: &'a Path,
    context: ClientContext,
    key: &'a str,
    bytes: u64,
}

impl Transfer<'_> {
    async fn request(
        &self,
        operation: &str,
        params: Value,
    ) -> Result<TelegramReceipt, ProtocolError> {
        let mut result = call(self.socket, operation, params, self.context.clone()).await;
        let checking_commit = operation == "agent.runtime.telegram.send" && result.is_err();
        if checking_commit {
            result = call(
                self.socket,
                "agent.runtime.telegram.status",
                json!({"request_key":self.key}),
                self.context.clone(),
            )
            .await;
        }
        let data = match result {
            Ok(ResponseEnvelope::Success { data, .. }) => data,
            _ if checking_commit => return Err(unverified()),
            Ok(ResponseEnvelope::Failure { error, .. }) => {
                let message = match error.code {
                    ErrorCode::Busy => {
                        "The Coordinator is busy. Resume later with the original request_key and identical inputs."
                    }
                    ErrorCode::PermissionDenied => {
                        "Check access to the private chat and use the original publisher for this request_key."
                    }
                    _ => {
                        "The Coordinator refused the Telegram request. Check the original request_key, input and access."
                    }
                };
                return Err(ProtocolError::new(error.code, message));
            }
            Err(_) => return Err(unverified()),
        };
        let receipt: TelegramReceipt = serde_json::from_value(data).map_err(|_| unverified())?;
        use TelegramState::*;
        let n = receipt.received;
        if receipt.request_key != self.key
            || n > self.bytes
            || (n != self.bytes && !n.is_multiple_of(CHUNK as u64))
            || (!matches!(receipt.state, Uploading | Failed) && n != self.bytes)
            || (matches!(receipt.state, Accepted) != receipt.message_id.is_some())
            || receipt.message_id.is_some_and(|id| id <= 0)
            || (matches!(receipt.state, Failed | Unconfirmed) != receipt.reason.is_some())
        {
            return Err(unverified());
        }
        Ok(receipt)
    }
}

pub async fn send_file(
    socket: &Path,
    parameters: &Path,
    context: ClientContext,
) -> Result<(ResponseEnvelope, bool), ProtocolError> {
    let input = read_input(parameters)?;
    let (mut file, metadata) = open(&input.path)?;
    let bytes = metadata.len();
    let filename = input
        .filename
        .as_deref()
        .or_else(|| input.path.file_name()?.to_str())
        .filter(|s| {
            !s.is_empty()
                && s.trim() == *s
                && s.len() <= 160
                && !matches!(*s, "." | "..")
                && !s.contains(['/', '\\', '"', ':'])
                && !s.contains(char::is_control)
        })
        .ok_or_else(|| invalid("Supply a safe filename of at most 160 UTF-8 bytes."))?;
    let kind = input.kind.unwrap_or_else(|| default_kind(filename, bytes));
    if bytes == 0 || bytes > MAX_FILE || (matches!(kind, TelegramKind::Photo) && bytes > MAX_PHOTO)
    {
        return Err(invalid(
            "Use a nonempty file up to 50 MiB or a photo up to 10 MiB.",
        ));
    }
    if input.chat_id <= 0
        || !(1..=96).contains(&input.request_key.len())
        || !input
            .request_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid(
            "Use a private chat and a request key of 1–96 ASCII letters, digits or ._-.",
        ));
    }
    if input.caption.encode_utf16().count() > 1024 || input.caption.contains('\0') {
        return Err(invalid(
            "Supply a caption up to 1024 UTF-16 units without null characters.",
        ));
    }
    if !input.caption.is_empty() && matches!(kind, TelegramKind::VideoNote | TelegramKind::Sticker)
    {
        return Err(invalid("Omit the caption for a video note or sticker."));
    }
    // Hash the full descriptor even on resume. A matching prefix alone
    // cannot identify the remainder of an interrupted transfer.
    let mut buffer = vec![0; CHUNK];
    let mut digest = Sha256::new();
    let mut remaining = bytes as usize;
    while remaining > 0 {
        let n = remaining.min(CHUNK);
        file.read_exact(&mut buffer[..n]).map_err(|_| changed())?;
        digest.update(&buffer[..n]);
        remaining -= n;
    }
    stable(&input.path, &metadata)?;
    let transfer = Transfer {
        socket,
        context,
        key: &input.request_key,
        bytes,
    };
    let upload = json!({
        "chat_id": input.chat_id,
        "request_key": input.request_key,
        "filename": filename,
        "kind": kind,
        "bytes": bytes,
        "sha256": crate::storage::hex(&digest.finalize()),
        "caption": input.caption,
    });
    let mut report = transfer
        .request("agent.runtime.telegram.upload", upload)
        .await?;
    if matches!(report.state, TelegramState::Uploading) {
        file.seek(SeekFrom::Start(report.received))
            .map_err(|_| changed())?;
        while report.received < bytes {
            let offset = report.received;
            let n = ((bytes - offset) as usize).min(CHUNK);
            file.read_exact(&mut buffer[..n]).map_err(|_| changed())?;
            stable(&input.path, &metadata)?;
            let chunk = json!({
                "request_key": input.request_key,
                "offset": offset,
                "base64": STANDARD.encode(&buffer[..n]),
            });
            report = transfer
                .request("agent.runtime.telegram.chunk", chunk)
                .await?;
            if !matches!(report.state, TelegramState::Uploading) {
                break;
            }
            if report.received != offset + n as u64 {
                return Err(unverified());
            }
        }
        if matches!(report.state, TelegramState::Uploading) {
            stable(&input.path, &metadata)?;
            report = transfer
                .request(
                    "agent.runtime.telegram.send",
                    json!({
                        "request_key":input.request_key,"chat_id":input.chat_id
                    }),
                )
                .await?;
            if matches!(report.state, TelegramState::Uploading) {
                return Err(unverified());
            }
        }
    }
    let unsuccessful = matches!(
        report.state,
        TelegramState::Failed | TelegramState::Unconfirmed
    );
    let response =
        ResponseEnvelope::success("telegram-send-file", report).map_err(|_| unverified())?;
    Ok((response, unsuccessful))
}
