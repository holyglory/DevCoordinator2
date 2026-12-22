//! Chat-scoped history for the authenticated, turn-local inbox. Never use
//! Telegram's quoted body as evidence of what this bot sent.
use super::*;
use crate::database::params;

pub(super) fn forget(tx: &Transaction<'_>, chat: i64) -> Result<(), DatabaseError> {
    // Two links may have the same timestamp. A relink is always a new grant.
    files::forget(tx, chat)?;
    tx.execute(
        "DELETE FROM telegram_history WHERE chat_id=$1 OR owner_chat=$1",
        [chat],
    )?;
    Ok(())
}

fn trim(tx: &Transaction<'_>) -> Result<(), DatabaseError> {
    tx.execute(
        "DELETE FROM telegram_history WHERE history_id <= (
            SELECT history_id FROM telegram_history ORDER BY history_id DESC OFFSET $1 LIMIT 1)",
        [i64::from(AGENT_INBOX_MAX_ROWS)],
    )?;
    Ok(())
}

pub(super) fn received(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
) -> Result<(), DatabaseError> {
    // Read the canonical inbox record. Redelivery of an existing update must
    // neither replace the original text nor create a second history entry.
    tx.execute(
        "INSERT INTO telegram_history(chat_id,owner_chat,owner_id,linked_at,update_id,message_id,
                                      reply_to_message_id,created_at,body,caption,media)
         SELECT i.chat_id,o.chat_id,o.user_id,o.linked_at,i.update_id,i.message_id,
                i.reply_to_message_id,i.created_at,dc2_history_text(i.text),dc2_history_text(i.caption),
                coalesce((SELECT jsonb_agg(m->>'kind') FROM jsonb_array_elements(i.media_json) AS m
                    WHERE m->>'kind' IN ('photo','audio','video','voice','document','animation','sticker','video_note')), '[]'::jsonb)
         FROM telegram_agent_inbox i
         JOIN telegram_sketch_owners o ON o.chat_id=i.sender_id AND o.linked_at<=i.created_at
         JOIN agent_runtime_settings s ON s.singleton=1
         WHERE i.update_id=$1 AND ((i.chat_type='private' AND i.chat_id=i.sender_id)
            OR (i.chat_type IN ('group','supergroup') AND i.chat_id<0 AND s.chat_allowlist @> jsonb_build_array(i.chat_id)))
           AND NOT jsonb_exists(i.raw_json,'sender_chat') AND (i.raw_json#>>'{from,is_bot}') IS DISTINCT FROM 'true'
         ON CONFLICT (update_id) DO NOTHING",
        [message.update_id],
    )?;
    trim(tx)
}

pub(super) fn queued(
    tx: &Transaction<'_>,
    outbox: i64,
    chat: i64,
    body: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    if body.starts_with("DevCoordinator2: link") || body.starts_with("DevCoordinator2: unlinked") {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO telegram_history(chat_id,owner_chat,owner_id,linked_at,outbox_id,created_at,body)
         SELECT $1::bigint,o.chat_id,o.user_id,o.linked_at,$2,$3,dc2_history_text($4)
         FROM agent_runtime_settings s
         LEFT JOIN telegram_sketch_owners o ON o.chat_id=$1
         WHERE s.singleton=1 AND s.enabled AND (o.chat_id IS NOT NULL OR
            ($1<0 AND s.chat_allowlist @> jsonb_build_array($1::bigint)
                AND EXISTS (SELECT 1 FROM telegram_sketch_owners)))",
        params![chat,outbox,now,body],
    )?;
    trim(tx)
}

pub(super) fn queue_reply(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
    reply: &str,
    now: &str,
) -> Result<i64, DatabaseError> {
    let id = queue_text(tx, message.chat_id, reply, now)?;
    tx.execute(
        "UPDATE telegram_history h SET reply_to_message_id=i.message_id,
             owner_chat=i.owner_chat,owner_id=i.owner_id,linked_at=i.linked_at
         FROM telegram_visible_history i
         WHERE h.outbox_id=$1 AND i.update_id=$2 AND i.chat_id=h.chat_id",
        params![id, message.update_id],
    )?;
    replies::inherit(tx, message, id)?;
    Ok(id)
}

pub(super) fn sent(
    tx: &Transaction<'_>,
    outbox: i64,
    chat: i64,
    sent: &Value,
) -> Result<(), DatabaseError> {
    if sent.is_array() {
        // The album transport returns exactly three verified Telegram IDs.
        // Store descriptive metadata only, never the pictures or local paths.
        tx.execute(
            "INSERT INTO telegram_history(chat_id,owner_chat,owner_id,linked_at,outbox_id,part,
                    message_id,created_at,caption,media,acknowledged)
             SELECT h.chat_id,h.owner_chat,h.owner_id,h.linked_at,h.outbox_id,s.display_order,
                 ($3::jsonb->>((s.display_order-1)::integer))::bigint,h.created_at,
                 dc2_history_text(concat(s.display_order,'/3 · ',s.title,chr(10),left(r.display_name,120),' · ',b.sketch_set)),
                 '[\"sketch\"]'::jsonb,true
             FROM telegram_history h
             JOIN telegram_sketch_albums a ON a.pending_outbox_id=h.outbox_id AND a.chat_id=h.chat_id
             JOIN sketch_batches b ON b.batch_id=a.batch_id
             JOIN repositories r ON r.repository_id=b.repository_id
             JOIN sketches s ON s.batch_id=b.batch_id AND s.repository_id=b.repository_id
               AND s.surface_id=a.surface_id AND s.legacy=0
             WHERE h.outbox_id=$1 AND h.chat_id=$2 AND h.part=0 ORDER BY s.display_order
             ON CONFLICT (outbox_id,part) DO NOTHING",
            params![outbox,chat,sent],
        )?;
        tx.execute(
            "DELETE FROM telegram_history WHERE outbox_id=$1 AND part=0",
            [outbox],
        )?;
        trim(tx)?;
    } else {
        let id = sent["message_id"].as_i64().filter(|id| {
            *id > 0
                && sent.get("chat").is_none_or(|c| {
                    c["id"] == chat
                        && (chat < 0 || c.get("type").is_none_or(|kind| kind == "private"))
                })
        });
        tx.execute(
            "UPDATE telegram_history SET message_id=$1,acknowledged=true
             WHERE outbox_id=$2 AND chat_id=$3 AND NOT acknowledged",
            params![id, outbox, chat],
        )?;
    }
    Ok(())
}

fn denied() -> DatabaseError {
    ProtocolError::new(ErrorCode::PermissionDenied, "Telegram history unavailable.").into()
}

// A Telegram turn is confined to the active or explicitly opened chat.
// Diagnostic and room turns can search a named, currently linked private
// administrator chat. They have no unscoped group access.
fn authorized(
    tx: &Transaction<'_>,
    target: Option<&TelegramAgentMessage>,
    chat: i64,
) -> Result<bool, DatabaseError> {
    if target.is_some_and(|m| m.chat_id != chat) || (chat < 0 && target.is_none()) {
        return Ok(false);
    }
    let sender = target.map_or(Some(chat), |m| m.sender_id);
    let update = target.map(|m| m.update_id);
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM telegram_sketch_owners o
           JOIN agent_runtime_settings s ON s.singleton=1
           WHERE o.chat_id=$1 AND (o.chat_id=$2 OR ($2<0 AND s.chat_allowlist @> jsonb_build_array($2::bigint)))
             AND ($3::bigint IS NULL OR EXISTS (SELECT 1 FROM telegram_visible_history h
                  WHERE h.update_id=$3 AND h.chat_id=$2 AND h.owner_chat=$1)))",
        params![sender,chat,update],
        |r|r.get(0),
    )?)
}

const FIELDS: &str = "history_id,update_id IS NOT NULL,status,message_id,reply_to_message_id,
                     created_at,body,caption,media";
fn entry(row: &Row<'_>) -> crate::database::Result<Value> {
    Ok(json!({
        "id":row.get::<_,i64>(0)?,
        "direction":if row.get::<_,bool>(1)? {"incoming"} else {"outgoing"},
        "status":row.get::<_,String>(2)?,
        "message_id":row.get::<_,Option<i64>>(3)?,
        "reply_to_message_id":row.get::<_,Option<i64>>(4)?,
        "created_at":row.get::<_,String>(5)?,
        "text":row.get::<_,Option<String>>(6)?,
        "caption":row.get::<_,Option<String>>(7)?,
        "media":row.get::<_,Value>(8)?,
    }))
}

pub(super) fn search(
    tx: &Transaction<'_>,
    target: Option<&TelegramAgentMessage>,
    chat: i64,
    query: &str,
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<u16>,
) -> Result<Value, DatabaseError> {
    let limit = limit.unwrap_or(10);
    if chat == 0
        || !(1..=25).contains(&limit)
        || query.chars().count() > 256
        || query.contains('\0')
        || (before.is_some() && after.is_some())
        || before.or(after).is_some_and(|i| i <= 0)
    {
        return Err(
            ProtocolError::new(ErrorCode::ParamsInvalid, "Invalid history request.").into(),
        );
    }
    if !authorized(tx, target, chat)? {
        return Err(denied());
    }
    // PostgreSQL 17's built-in UTF-8 collation works even on a C-locale
    // cluster. strpos treats % and _ as literal characters, not wildcards.
    let order = if after.is_some() { "ASC" } else { "DESC" };
    let mut statement = tx.prepare(&format!(
        "SELECT {FIELDS} FROM telegram_visible_history
         WHERE chat_id=$1 AND ($2::bigint IS NULL OR history_id<$2)
           AND ($3::bigint IS NULL OR history_id>$3)
           AND ($4::text='' OR strpos(lower(coalesce(body,caption,'') COLLATE pg_catalog.pg_c_utf8),
                                       lower($4::text COLLATE pg_catalog.pg_c_utf8))>0)
         ORDER BY history_id {order} LIMIT $5"
    ))?;
    let mut rows = statement
        .query_map(
            params![chat, before, after, query, i64::from(limit) + 1],
            entry,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let more = rows.len() > usize::from(limit);
    rows.truncate(usize::from(limit));
    let cursor = rows.last().and_then(|r| r["id"].as_i64()).filter(|_| more);
    Ok(json!({
        "chat_id":chat, "scope":"local_retained_only","complete_telegram_history":false, "messages":rows, "has_more":more,
        "next_before":if after.is_none() {cursor} else {None},
        "next_after":if after.is_some() {cursor} else {None},
    }))
}

impl TelegramService {
    pub(super) fn reply_history(
        &self,
        message: &TelegramAgentMessage,
    ) -> Result<Value, ProtocolError> {
        let Some(id) = message.reply_to_message_id.filter(|id| *id > 0) else {
            return Ok(Value::Null);
        };
        self.inner.database.read_transaction(|tx| {
            if !authorized(tx,Some(message),message.chat_id)? {
                return Ok(Value::Null);
            }
            // Require a genuine previous message in the same conversation.
            // A quoted body or an unconfirmed send cannot supply this fact.
            Ok(tx.query_row(
                &format!("SELECT {FIELDS} FROM telegram_visible_history WHERE chat_id=$1 AND message_id=$2
                   AND history_id < (SELECT history_id FROM telegram_visible_history WHERE update_id=$3)
                   ORDER BY history_id DESC LIMIT 1"),
                params![message.chat_id,id,message.update_id],
                entry,
            ).optional()?.unwrap_or(Value::Null))
        }).map_err(database_error)
    }
}
