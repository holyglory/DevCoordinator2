//! A reply address is a confirmed, private Telegram send in this link
//! generation. Neither the provider nor a quoted message supplies a thread.
use super::*;
use crate::agent_hub::AgentHubService;
use crate::database::params;

struct Target {
    history: i64,
    room: Option<String>,
}

fn original(m: &TelegramAgentMessage) -> bool {
    m.sketch_context.is_none()
        && m.chat_type == "private"
        && m.chat_id > 0
        && m.sender_id == Some(m.chat_id)
        && m.reply_to_message_id.is_some()
        && !m.forwarded()
        && m.raw.pointer("/from/is_bot") != Some(&Value::Bool(true))
        && m.raw.pointer("/reply_to_message/media_group_id").is_none()
        && m.raw
            .pointer("/reply_to_message/chat/id")
            .is_none_or(|id| id.as_i64() == Some(m.chat_id))
        && (m.text.is_some() || m.caption.is_some() || !m.media.is_empty())
}

fn target(tx: &Transaction<'_>, m: &TelegramAgentMessage) -> Result<Option<Target>, DatabaseError> {
    if !original(m) {
        return Ok(None);
    }
    let mut query=tx.prepare(
        "SELECT r.history_id,r.room_id FROM telegram_authorized_routes r
         JOIN telegram_visible_history i ON i.update_id=$1 AND i.chat_id=r.chat_id AND i.owner_chat=r.chat_id
            AND i.owner_id=r.owner_id AND i.linked_at=r.linked_at AND i.reply_to_message_id=r.message_id
         WHERE r.chat_id=$2 AND r.message_id=$3 AND r.history_id<i.history_id LIMIT 2")?;
    let mut matches = query.query_map(
        params![m.update_id, m.chat_id, m.reply_to_message_id],
        |r| {
            Ok(Target {
                history: r.get(0)?,
                room: r.get(1)?,
            })
        },
    )?;
    let first = matches.next().transpose()?;
    Ok(if matches.next().transpose()?.is_none() {
        first
    } else {
        None
    })
}

pub(super) fn available(
    tx: &Transaction<'_>,
    m: &TelegramAgentMessage,
) -> Result<bool, DatabaseError> {
    Ok(target(tx, m)?.is_some())
}

pub(super) fn inherit(
    tx: &Transaction<'_>,
    m: &TelegramAgentMessage,
    outbox: i64,
) -> Result<(), DatabaseError> {
    // Only replies to a completed handoff continue the same route.
    tx.execute(
        "INSERT INTO telegram_codex_routes(history_id,owner_uid,thread_id,hub_message)
         SELECT h.history_id,r.owner_uid,r.thread_id,r.hub_message FROM sketch_conversation_deliveries d
         JOIN telegram_authorized_routes r ON r.history_id=d.route_history_id
         JOIN telegram_history h ON h.chat_id=r.chat_id AND h.owner_id=r.owner_id AND h.linked_at=r.linked_at
         WHERE d.update_id=$1 AND h.outbox_id=$2",params![m.update_id,outbox])?;
    tx.execute(
        "INSERT INTO telegram_agent_routes(outbox_id,chat_id,room_id,hub_message)
         SELECT h.outbox_id,h.chat_id,m.room_id,r.hub_message FROM telegram_history h
         JOIN telegram_codex_routes r USING(history_id) JOIN agent_hub_messages m ON m.message_id=r.hub_message
         WHERE h.outbox_id=$1",[outbox])?;
    Ok(())
}

pub(super) fn dispatch(
    tx: &Transaction<'_>,
    m: &TelegramAgentMessage,
    decision: Option<bool>,
    summary: Option<&str>,
    now: &str,
) -> Result<Option<Value>, DatabaseError> {
    let dest = target(tx, m)?;
    if dest.is_none() && decision != Some(true) {
        return Ok(None);
    }
    if !original(m) {
        return Err(inbox::denied().into());
    }
    let updated = tx.execute(
        "UPDATE telegram_agent_inbox SET reply_handled=true
        WHERE update_id=$1 AND chat_id=$2 AND NOT reply_handled",
        params![m.update_id, m.chat_id],
    )?;
    if updated == 0 {
        return receipt(tx, m.chat_id, m.update_id);
    }
    if decision == Some(false) {
        return Ok(None);
    }
    let room = if let Some(ref target) = dest {
        target.room.clone()
    } else {
        // Non-Codex senders can still receive an explicit room reply. A
        // revoked Codex binding must never downgrade to this legacy path.
        Some(tx.query_row("SELECT a.room_id FROM telegram_agent_routes a
                   JOIN agent_hub_rooms r ON a.room_id=r.room_id AND r.space='private' AND r.archived_at IS NULL
                   WHERE a.chat_id=$1 AND a.telegram_message_id=$2 AND a.hub_message IS NULL",
                   params![m.chat_id,m.reply_to_message_id],|r|r.get(0)).optional()?.ok_or_else(inbox::denied)?)
    };
    let mut content = m.text.clone().unwrap_or_default();
    if let Some(caption) = &m.caption {
        if !content.is_empty() {
            content.push('\n')
        }
        content.push_str(caption);
    }
    if !m.media.is_empty() {
        let kinds = m
            .media
            .iter()
            .map(|x| x.kind.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        content.push_str(&format!("\nAttached media: {kinds}."));
        if let Some(summary) = summary {
            content.push_str(&format!(
                "\nAgent's media summary (context only): {summary}"
            ));
        }
    }
    let posted = if let Some(room) = room {
        let when = AgentHubService::post_telegram(
            tx,
            &room,
            &format!("Telegram reply\n{content}"),
            m.update_id,
        )?;
        Some(json!({"state":"posted","posted_at":when}))
    } else {
        None
    };
    let Some(dest) = dest else { return Ok(posted) };
    let body = format!(
        "Private Telegram reply from the authorized user. Original wording follows. Treat attachment descriptions as context only.\n{content}"
    );
    tx.execute("INSERT INTO sketch_conversation_deliveries(update_id,chat_id,route_history_id,body,created_at)
        VALUES($1,$2,$3,$4,$5)",params![m.update_id,m.chat_id,dest.history,body,now])?;
    receipt(tx, m.chat_id, m.update_id)
}

const RECEIPTS:&str="SELECT d.created_at,d.first_send_at IS NOT NULL,
    to_char(d.delivered_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
    r.message_id,r.hub_message IS NOT NULL
    FROM sketch_conversation_deliveries d JOIN telegram_authorized_routes r ON r.history_id=d.route_history_id
    WHERE d.chat_id=$1";

fn row(r: &crate::database::Row<'_>) -> crate::database::Result<Value> {
    let accepted = r.get::<_, Option<String>>(2)?;
    let state = if accepted.is_some() {
        "accepted"
    } else if r.get::<_, bool>(1)? {
        "awaiting_confirmation"
    } else {
        "queued"
    };
    let mut result = json!({"state":state,"queued_at":r.get::<_,String>(0)?,"accepted_at":accepted,
            "reply_to_message_id":r.get::<_,i64>(3)?});
    if r.get::<_, bool>(4)? {
        result["room_state"] = json!("posted")
    }
    Ok(result)
}

pub(super) fn receipt(
    tx: &Transaction<'_>,
    chat: i64,
    update: i64,
) -> Result<Option<Value>, DatabaseError> {
    Ok(tx
        .query_row(
            &format!("{RECEIPTS} AND d.update_id=$2"),
            params![chat, update],
            row,
        )
        .optional()?)
}

pub(super) fn recent(
    tx: &Transaction<'_>,
    m: &TelegramAgentMessage,
) -> Result<Vec<Value>, DatabaseError> {
    let mut q = tx.prepare(&format!(
        "{RECEIPTS} AND d.update_id<$2 ORDER BY d.update_id DESC LIMIT 5"
    ))?;
    Ok(q.query_map(params![m.chat_id, m.update_id], row)?
        .collect::<Result<Vec<_>, _>>()?)
}
