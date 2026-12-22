//! Local callers supply verified bytes, never a path for the daemon to read.
//! A committed upload has a single outbox entry. Only a positive private-chat
//! acknowledgement can replace its send claim with an accepted receipt.
use super::*;
use crate::{
    access::Caller,
    database::{Connection, params},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use devcoordinator2_api::persistent_agent::{
    TELEGRAM_CHUNK_BYTES, TELEGRAM_MAX_BYTES, TELEGRAM_PHOTO_MAX_BYTES, TelegramChunk,
    TelegramKind as Kind, TelegramReceipt as Receipt, TelegramSend, TelegramSendResult,
    TelegramStatus, TelegramUpload,
};
use reqwest::multipart::{Form, Part};
use sha2::{Digest, Sha256};

type DbResult<T> = Result<T, DatabaseError>;
const MAX_PENDING: i64 = 100;
const MAX_PENDING_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RECEIPTS: i64 = 50_000;
const RECEIPT_DAYS: i64 = 90;

fn invalid(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}
fn denied() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "Private Telegram file or authorized administrator unavailable.",
    )
}
fn sender(caller: &Caller, key: &str) -> Result<Option<String>, ProtocolError> {
    if caller.is_console() {
        return Err(denied());
    }
    if key.is_empty()
        || key.len() > 96
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid(
            "Use a unique opaque request_key of 1-96 ASCII letters, digits, dot, underscore or hyphen.",
        ));
    }
    Ok(crate::sketch_wake::address(caller).map(|(_, thread)| thread))
}

fn digest(bytes: &[u8]) -> String {
    crate::storage::hex(&Sha256::digest(bytes))
}

fn validate(upload: &TelegramUpload) -> Result<(), ProtocolError> {
    if upload.chat_id <= 0 {
        return Err(denied());
    }
    let name = &upload.filename;
    if name.trim().is_empty()
        || name.trim() != name
        || name.len() > 160
        || matches!(name.as_str(), "." | "..")
        || name.contains(['/', '\\', '"', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(invalid(
            "Supply a safe outgoing filename of at most 160 UTF-8 bytes without paths or URLs.",
        ));
    }
    if upload.bytes == 0
        || upload.bytes > TELEGRAM_MAX_BYTES
        || (upload.kind == Kind::Photo && upload.bytes > TELEGRAM_PHOTO_MAX_BYTES)
    {
        return Err(invalid(
            "Use a nonempty file up to 50 MiB. Photos above 10 MiB must be sent as documents.",
        ));
    }
    if upload.sha256.len() != 64
        || !upload
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(invalid(
            "Use the lowercase SHA-256 digest of the original file.",
        ));
    }
    if upload.caption.encode_utf16().count() > 1024
        || upload.caption.contains('\0')
        || (!upload.caption.is_empty() && matches!(upload.kind, Kind::Sticker | Kind::VideoNote))
    {
        return Err(invalid(
            "Use a caption up to 1024 UTF-16 units. Stickers and video notes have no caption.",
        ));
    }
    Ok(())
}

pub struct TelegramFile {
    chat: i64,
    kind: Kind,
    filename: String,
    caption: String,
    bytes: Vec<u8>,
}
impl TelegramFile {
    pub(super) fn form(self) -> Result<(&'static str, Form), TelegramHttpError> {
        let ext = self
            .filename
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        let audio = match ext.as_str() {
            "m4a" => "audio/mp4",
            "mp3" => "audio/mpeg",
            _ => "audio/ogg",
        };
        let (method, field, mime) = match self.kind {
            Kind::Photo => (
                "sendPhoto",
                "photo",
                if ext == "png" {
                    "image/png"
                } else {
                    "image/jpeg"
                },
            ),
            Kind::Audio => ("sendAudio", "audio", audio),
            Kind::Video => ("sendVideo", "video", "video/mp4"),
            Kind::Voice => ("sendVoice", "voice", audio),
            Kind::VideoNote => ("sendVideoNote", "video_note", "video/mp4"),
            Kind::Animation => (
                "sendAnimation",
                "animation",
                if ext == "gif" {
                    "image/gif"
                } else {
                    "video/mp4"
                },
            ),
            Kind::Sticker => (
                "sendSticker",
                "sticker",
                match ext.as_str() {
                    "tgs" => "application/x-tgsticker",
                    "webm" => "video/webm",
                    _ => "image/webp",
                },
            ),
            Kind::Document => ("sendDocument", "document", "application/octet-stream"),
        };
        let mut form = Form::new().text("chat_id", self.chat.to_string());
        if !self.caption.is_empty() {
            form = form.text("caption", self.caption)
        }
        if self.kind == Kind::Document {
            form = form.text("disable_content_type_detection", "true")
        }
        let part = Part::bytes(self.bytes)
            .file_name(self.filename)
            .mime_str(mime)
            .map_err(|_| TelegramHttpError::InvalidResponse)?;
        Ok((method, form.part(field, part)))
    }
}

struct Upload {
    id: i64,
    chat: i64,
    received: u64,
    size: u64,
    manifest: String,
    uploading: bool,
    authorized: bool,
}

fn locked(
    tx: &Transaction<'_>,
    uid: u32,
    thread: &Option<String>,
    key: &str,
) -> DbResult<Option<Upload>> {
    Ok(tx
        .query_row(
            "SELECT f.id,f.chat_id,f.received,f.byte_size,f.manifest_sha256,f.state='uploading',
          EXISTS(SELECT 1 FROM telegram_sketch_owners a WHERE a.chat_id=f.chat_id
                AND a.user_id=f.owner_id AND a.linked_at=f.linked_at)
        FROM telegram_file_transfers f WHERE sender_uid=$1 AND sender_thread IS NOT DISTINCT FROM $2
            AND request_key=$3 FOR UPDATE",
            params![uid, thread, key],
            |r| {
                Ok(Upload {
                    id: r.get(0)?,
                    chat: r.get(1)?,
                    received: r.get(2)?,
                    size: r.get(3)?,
                    manifest: r.get(4)?,
                    uploading: r.get(5)?,
                    authorized: r.get(6)?,
                })
            },
        )
        .optional()?)
}

fn receipt(db: &Connection, uid: u32, thread: &Option<String>, key: &str) -> DbResult<Receipt> {
    let value: Value = db
        .query_row(
            "SELECT jsonb_build_object('request_key',request_key,'received',received,
          'state',state,'message_id',message_id,'reason',reason)
        FROM telegram_file_transfers WHERE sender_uid=$1 AND sender_thread IS NOT DISTINCT FROM $2
          AND request_key=$3",
            params![uid, thread, key],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(denied)?;
    serde_json::from_value(value)
        .map_err(|_| telegram_unavailable("Telegram receipt is unavailable.").into())
}

fn fail(tx: &Transaction<'_>, id: i64, reason: &str) -> DbResult<()> {
    tx.execute(
        "UPDATE telegram_file_transfers SET state='failed',reason=$2,send_deadline=NULL,filename=NULL,caption=NULL
         WHERE id=$1 AND state IN ('uploading','queued','sending')",
        params![id, reason],
    )?;
    tx.execute(
        "DELETE FROM telegram_file_chunks WHERE transfer_id=$1",
        [id],
    )?;
    tx.execute(
        "DELETE FROM telegram_outbox WHERE file_transfer_id=$1",
        [id],
    )?;
    Ok(())
}

// The send claim is committed before the HTTP request. Never resend when
// the worker stopped after crossing that boundary, even after daemon restart.
pub(super) fn expire(tx: &Transaction<'_>, now: &str, cutoff: &str) -> DbResult<()> {
    tx.execute(
        "WITH expired AS (
            UPDATE telegram_file_transfers SET state='failed', reason='expired',filename=NULL,caption=NULL
            WHERE state IN ('uploading','queued') AND created_at<$1 RETURNING id)
        DELETE FROM telegram_file_chunks c USING expired e WHERE c.transfer_id=e.id",
        [cutoff],
    )?;
    finish_interrupted(tx, Some(now))
}

fn finish_interrupted(tx: &Transaction<'_>, deadline: Option<&str>) -> DbResult<()> {
    tx.execute(
        "WITH timed_out AS (
           UPDATE telegram_file_transfers SET state='unconfirmed', reason='delivery_uncertain',
               send_deadline=NULL,filename=NULL,caption=NULL
           WHERE state='sending' AND ($1::text IS NULL OR send_deadline<=$1) RETURNING id)
        UPDATE telegram_history h SET acknowledged=true
        FROM telegram_outbox b JOIN timed_out t ON b.file_transfer_id=t.id WHERE h.outbox_id=b.message_id",
        [deadline],
    )?;
    tx.execute(
        "DELETE FROM telegram_outbox b USING telegram_file_transfers t
        WHERE b.file_transfer_id=t.id AND t.state IN ('failed','unconfirmed')",
        [],
    )?;
    Ok(())
}

pub(super) fn forget(tx: &Transaction<'_>, chat: i64) -> DbResult<()> {
    tx.execute(
        "WITH revoked AS (
        UPDATE telegram_file_transfers SET state='failed',reason='access_changed',filename=NULL,caption=NULL
        WHERE chat_id=$1 AND state IN ('uploading','queued') RETURNING id)
        DELETE FROM telegram_file_chunks c USING revoked r WHERE c.transfer_id=r.id",
        [chat],
    )?;
    tx.execute(
        "DELETE FROM telegram_outbox WHERE chat_id=$1 AND file_transfer_id IS NOT NULL",
        [chat],
    )?;
    Ok(())
}

impl TelegramService {
    /// Called once by the daemon after it owns the endpoint and activation
    /// has committed, before the first delivery worker can claim new work.
    /// An inherited maintenance lease can outlive the interrupted HTTP call.
    pub fn recover_file_deliveries(&self) -> Result<(), ProtocolError> {
        self.inner
            .database
            .transaction(|tx| finish_interrupted(tx, None))
            .map_err(database_error)
    }

    pub(crate) fn begin_upload(
        &self,
        caller: &Caller,
        p: TelegramUpload,
    ) -> Result<Receipt, ProtocolError> {
        let thread = sender(caller, &p.request_key)?;
        validate(&p)?;
        if !self.configured() {
            return Err(denied());
        }
        let at = self.inner.clock.now_utc();
        let now = timestamp(at)?;
        let cutoff = timestamp(at - Duration::seconds(OUTBOX_MAX_AGE_SECONDS))?;
        let history = timestamp(at - Duration::days(RECEIPT_DAYS))?;
        let fingerprint =
            digest(&serde_json::to_vec(&p).map_err(|_| invalid("Invalid file metadata."))?);
        self.inner
            .database
            .transaction(|tx| {
                // Serialize admission only. File chunks and delivery lock their own item.
                tx.query_row("SELECT pg_advisory_xact_lock(29162844963183798)", [], |_| Ok(()))?;
                expire(tx, &now, &cutoff)?;
                tx.execute("DELETE FROM telegram_file_transfers WHERE created_at<$1 AND state IN ('accepted','failed','unconfirmed')", [history])?;
                if let Some(item) = locked(tx, caller.uid, &thread, &p.request_key)? {
                    if item.manifest != fingerprint {
                        return Err(invalid("This request_key is bound to another file or destination.").into());
                    }
                    return receipt(tx, caller.uid, &thread, &p.request_key);
                }
                let (count, active, bytes): (i64, i64, u64) = tx.query_row(
                    "SELECT count(*),
                count(*) FILTER(WHERE state IN ('uploading','queued','sending')),
                coalesce(sum(byte_size) FILTER(WHERE state IN ('uploading','queued','sending')),0)::bigint FROM telegram_file_transfers",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                if count >= MAX_RECEIPTS || active >= MAX_PENDING || bytes + p.bytes > MAX_PENDING_BYTES {
                    return Err(ProtocolError::new(ErrorCode::Busy, "Private Telegram upload capacity is full. Resume with the same request_key.").into());
                }
                let kind = json!(p.kind);
                let inserted = tx.execute(
                    "INSERT INTO telegram_file_transfers(sender_uid,sender_thread,request_key,chat_id,owner_id,linked_at,created_at,
                    manifest_sha256,expected_sha256,kind,filename,caption,byte_size)
                SELECT $1,$2,$3,a.chat_id,a.user_id,a.linked_at,$5,$6,$7,$8,$9,$10,$11 FROM telegram_sketch_owners a
                WHERE a.chat_id=$4 AND NOT EXISTS(SELECT 1 FROM telegram_file_transfers WHERE request_key=$3)",
                    params![caller.uid, thread, p.request_key, p.chat_id, now, fingerprint, p.sha256, kind.as_str(), p.filename, p.caption, p.bytes],
                )?;
                if inserted != 1 {
                    return Err(denied().into());
                }
                receipt(tx, caller.uid, &thread, &p.request_key)
            })
            .map_err(database_error)
    }

    pub(crate) fn file_status(
        &self,
        caller: &Caller,
        p: TelegramStatus,
    ) -> Result<Receipt, ProtocolError> {
        let thread = sender(caller, &p.request_key)?;
        self.inner
            .database
            .read(|db| receipt(db, caller.uid, &thread, &p.request_key))
            .map_err(database_error)
    }

    pub(crate) fn append_chunk(
        &self,
        caller: &Caller,
        p: TelegramChunk,
    ) -> Result<Receipt, ProtocolError> {
        let thread = sender(caller, &p.request_key)?;
        let bytes = STANDARD
            .decode(&p.base64)
            .map_err(|_| invalid("Supply a base64 file chunk."))?;
        if bytes.is_empty()
            || bytes.len() > TELEGRAM_CHUNK_BYTES
            || !p.offset.is_multiple_of(TELEGRAM_CHUNK_BYTES as u64)
        {
            return Err(invalid(
                "Use 32 KiB chunks at exact offsets, except for the final shorter chunk.",
            ));
        }
        let cutoff =
            timestamp(self.inner.clock.now_utc() - Duration::seconds(OUTBOX_MAX_AGE_SECONDS))?;
        self.inner
            .database
            .transaction(|tx| {
                let item = locked(tx, caller.uid, &thread, &p.request_key)?.ok_or_else(denied)?;
                if item.uploading && self.can_continue(tx, &item, &cutoff)? {
                    if p.offset > item.received || bytes.len() as u64 != (item.size.saturating_sub(p.offset)).min(TELEGRAM_CHUNK_BYTES as u64) {
                        return Err(invalid("Resume from the received offset with the next complete chunk.").into());
                    }
                    if p.offset < item.received {
                        let same: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM telegram_file_chunks WHERE transfer_id=$1 AND position=$2 AND content=$3)", params![item.id, p.offset, bytes], |r| r.get(0))?;
                        if !same {
                            return Err(invalid("This offset was already uploaded with different bytes.").into());
                        }
                    } else {
                        tx.execute("INSERT INTO telegram_file_chunks VALUES($1,$2,$3)", params![item.id, p.offset, bytes])?;
                        tx.execute("UPDATE telegram_file_transfers SET received=received+$2 WHERE id=$1", params![item.id, bytes.len()])?;
                    }
                }
                receipt(tx, caller.uid, &thread, &p.request_key)
            })
            .map_err(database_error)
    }

    fn can_continue(&self, tx: &Transaction<'_>, item: &Upload, cutoff: &str) -> DbResult<bool> {
        if !item.authorized || !self.configured() {
            fail(tx, item.id, "access_changed")?;
            return Ok(false);
        }
        if tx.query_row(
            "SELECT created_at<$2 FROM telegram_file_transfers WHERE id=$1",
            params![item.id, cutoff],
            |r| r.get::<_, bool>(0),
        )? {
            fail(tx, item.id, "expired")?;
            return Ok(false);
        }
        Ok(true)
    }

    pub(crate) fn send_agent_message(
        &self,
        caller: &Caller,
        p: TelegramSend,
    ) -> Result<TelegramSendResult, ProtocolError> {
        match (p.text, p.request_key) {
            (Some(text), None)
                if self.configured()
                    && p.chat_id != 0
                    && !text.trim().is_empty()
                    && text.chars().count() <= 4000 =>
            {
                self.enqueue_from(p.chat_id, &text, Some(caller))?;
                Ok(TelegramSendResult::Text(
                    devcoordinator2_api::EmptyParams {},
                ))
            }
            (None, Some(key)) => self
                .commit_upload(caller, p.chat_id, &key)
                .map(TelegramSendResult::File),
            _ => Err(invalid(
                "Specify a configured chat_id and either 1-4000 characters of text or one private upload request_key.",
            )),
        }
    }

    fn commit_upload(
        &self,
        caller: &Caller,
        chat: i64,
        key: &str,
    ) -> Result<Receipt, ProtocolError> {
        let thread = sender(caller, key)?;
        let at = self.inner.clock.now_utc();
        let now = timestamp(at)?;
        let cutoff = timestamp(at - Duration::seconds(OUTBOX_MAX_AGE_SECONDS))?;
        let result = self
            .inner
            .database
            .transaction(|tx| {
                let item = locked(tx, caller.uid, &thread, key)?.filter(|t| t.chat == chat).ok_or_else(denied)?;
                if item.uploading && self.can_continue(tx, &item, &cutoff)? {
                    if item.size != item.received {
                        return Err(invalid("Upload all file chunks before sending.").into());
                    }
                    let verified: bool = tx.query_row(
                        "SELECT expected_sha256=(
                    SELECT encode(sha256(string_agg(content,''::bytea ORDER BY position)),'hex')
                    FROM telegram_file_chunks WHERE transfer_id=f.id)
                    FROM telegram_file_transfers f WHERE id=$1",
                        [item.id],
                        |r| r.get(0),
                    )?;
                    if !verified {
                        fail(tx, item.id, "content_mismatch")?
                    } else {
                        lock_outbox_admission(tx)?;
                        let queued: u32 = tx.query_row(
                            "SELECT count(*) FROM telegram_outbox", [], |row| row.get(0)
                        )?;
                        if queued >= OUTBOX_MAX_ROWS {
                            return Err(ProtocolError::new(
                                ErrorCode::Busy,
                                "Private Telegram delivery queue is full. Resume with the same request_key.",
                            ).into());
                        }
                        let outbox: i64 = tx.query_row(
                            "INSERT INTO telegram_outbox(chat_id,text,created_at,attempts,next_attempt_at,file_transfer_id)
                        VALUES($1,'',$2,0,$2,$3) RETURNING message_id",
                            params![chat, now, item.id],
                            |r| r.get(0),
                        )?;
                        history::queued(tx, outbox, chat, "", &now)?;
                        let history: i64 = tx
                            .query_row(
                                "UPDATE telegram_history h SET body=NULL,
                        caption=dc2_history_text(nullif(f.caption,'')),media=jsonb_build_array(f.kind)
                        FROM telegram_file_transfers f WHERE f.id=$1 AND h.outbox_id=$2 AND h.owner_id=f.owner_id
                            AND h.linked_at=f.linked_at RETURNING h.history_id",
                                params![item.id, outbox],
                                |r| r.get(0),
                            )
                            .optional()?
                            .ok_or_else(denied)?;
                        if let Some(thread) = &thread {
                            tx.execute("INSERT INTO telegram_codex_routes(history_id,owner_uid,thread_id) VALUES($1,$2,$3)", params![history, caller.uid, thread])?;
                        }
                        tx.execute("UPDATE telegram_file_transfers SET state='queued' WHERE id=$1", [item.id])?;
                    }
                }
                receipt(tx, caller.uid, &thread, key)
            })
            .map_err(database_error)?;
        self.inner.delivery_wake.notify_one();
        Ok(result)
    }
}

impl TelegramService {
    fn claim_file(
        &self,
        id: i64,
        outbox: i64,
        chat: i64,
        timeout: StdDuration,
    ) -> Result<Option<TelegramFile>, ProtocolError> {
        let at = self.inner.clock.now_utc();
        let cutoff = timestamp(at - Duration::seconds(OUTBOX_MAX_AGE_SECONDS))?;
        let deadline = timestamp(at + Duration::seconds(timeout.as_secs().min(120) as i64 + 10))?;
        self.inner
            .database
            .transaction(|tx| {
                let Some((kind, filename, caption, size, hash, expired)) = tx
                    .query_row(
                        "SELECT f.kind,f.filename,f.caption,f.byte_size,f.expected_sha256,f.created_at<$4
                 FROM telegram_file_transfers f JOIN telegram_outbox b ON b.file_transfer_id=f.id
                 WHERE f.id=$1 AND f.state='queued' AND b.message_id=$2 AND b.chat_id=$3 AND f.chat_id=b.chat_id
                 FOR UPDATE OF b,f",
                        params![id, outbox, chat, cutoff],
                        |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get::<_, usize>(3)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?)),
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                if expired {
                    fail(tx, id, "expired")?;
                    return Ok(None);
                }
                let kind = serde_json::from_value(json!(kind)).map_err(|_| invalid("Unknown private file type."))?;
                let mut bytes = Vec::with_capacity(size);
                let mut statement = tx.prepare("SELECT position,content FROM telegram_file_chunks WHERE transfer_id=$1 ORDER BY position")?;
                for row in statement.query_map([id], |r| Ok((r.get::<_, usize>(0)?, r.get::<_, Vec<u8>>(1)?)))? {
                    let (offset, chunk) = row?;
                    if offset != bytes.len() || chunk.len() > size - bytes.len() {
                        fail(tx, id, "content_mismatch")?;
                        return Ok(None);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                if bytes.len() != size || digest(&bytes) != hash {
                    fail(tx, id, "content_mismatch")?;
                    return Ok(None);
                }
                // Keep the transaction out of network I/O. Only one worker can
                // claim a row and authorization is checked after loading the bytes.
                if tx.execute(
                    "UPDATE telegram_file_transfers f SET state='sending',send_deadline=$2
                FROM telegram_sketch_owners a WHERE f.id=$1 AND f.state='queued' AND a.chat_id=f.chat_id
                    AND a.user_id=f.owner_id AND a.linked_at=f.linked_at",
                    params![id, deadline],
                )? != 1
                {
                    fail(tx, id, "access_changed")?;
                    return Ok(None);
                }
                tx.execute("UPDATE telegram_outbox SET next_attempt_at=$2 WHERE message_id=$1", params![outbox, deadline])?;
                Ok(Some(TelegramFile { chat, kind, filename, caption, bytes }))
            })
            .map_err(database_error)
    }

    pub(super) async fn deliver_file(
        &self,
        id: i64,
        row: &OutboxRow,
        http: &dyn TelegramHttp,
        timeout: StdDuration,
        direct: bool,
    ) -> Result<bool, ProtocolError> {
        let outbox = row.message_id;
        let chat = row.chat_id;
        let Some(file) = self
            .blocking(direct, move |service| {
                service.claim_file(id, outbox, chat, timeout)
            })
            .await?
        else {
            return Ok(false);
        };
        // A timeout, broken response or unknown destination is ambiguous. An
        // automatic retry could send the same private content twice.
        let result = http.send_file(file, timeout).await;
        let message_id = result.as_ref().ok().and_then(|sent| {
            sent["message_id"].as_i64().filter(|n| {
                *n > 0 && sent["chat"]["id"] == chat && sent["chat"]["type"] == "private"
            })
        });
        let rejected = matches!(result, Err(TelegramHttpError::Rejected));
        self.blocking(direct, move |service| {
            service
                .inner
                .database
                .transaction(|tx| {
                    let claimed = tx
                        .query_row(
                            "SELECT 1 FROM telegram_outbox b JOIN telegram_file_transfers f ON b.file_transfer_id=f.id
                WHERE b.message_id=$1 AND f.id=$2 AND f.state='sending' FOR UPDATE OF b,f",
                            params![outbox, id],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    if !claimed {
                        return Ok(false);
                    }
                    if rejected {
                        fail(tx, id, "rejected")?;
                        return Ok(false);
                    }
                    let message_id = if let Some(n) = message_id {
                        let duplicate: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM telegram_history WHERE chat_id=$1 AND message_id=$2)
                    OR EXISTS(SELECT 1 FROM telegram_file_transfers WHERE chat_id=$1 AND message_id=$2)",
                            params![chat, n],
                            |r| r.get(0),
                        )?;
                        (!duplicate).then_some(n)
                    } else {
                        None
                    };
                    let (state, reason) = if message_id.is_some() { ("accepted", None) } else { ("unconfirmed", Some("delivery_uncertain")) };
                    tx.execute(
                        "UPDATE telegram_file_transfers SET state=$2,message_id=$3,reason=$4,
                  filename=NULL,caption=NULL,send_deadline=NULL WHERE id=$1",
                        params![id, state, message_id, reason],
                    )?;
                    history::sent(tx, outbox, chat, &json!({"message_id":message_id,"chat":{"id":chat,"type":"private"}}))?;
                    tx.execute("DELETE FROM telegram_outbox WHERE message_id=$1", [outbox])?;
                    Ok(message_id.is_some())
                })
                .map_err(database_error)
        })
        .await
    }
}
