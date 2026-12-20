//! Private return route for Telegram replies. The origin comes exclusively from
//! the local publishing process, never from an album, user text, or the model.
use crate::access::Caller;
use crate::codex_ipc::{connect, exchange};
use crate::config::CodexUsageSource;
use crate::database::{Database, DatabaseError, OptionalExtension, Transaction, params};
use devcoordinator2_api::ClientKind;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[cfg(test)]
#[path = "sketch_wake_tests.rs"]
pub(crate) mod tests;

pub(crate) fn address(caller: &Caller) -> Option<(u32, String)> {
    origin(caller).map(|thread| (caller.uid, thread.to_owned()))
}

fn origin(caller: &Caller) -> Option<&str> {
    if caller.is_console() || caller.client_kind != ClientKind::Codex {
        return None;
    }
    let attribution = caller.work.as_ref();
    if attribution.is_some_and(|work| work.diagnostic.is_some()) {
        return None;
    }
    let session = caller.client_session.as_deref()?;
    if let Some(context) = attribution.and_then(|work| work.context.as_ref())
        && session != context.thread_id
    {
        return None;
    }
    // Codex thread IDs are UUIDs. A client label or arbitrary session name
    // must not become an address for an agent turn.
    valid_codex_thread(session).then_some(session)
}

pub(crate) fn valid_codex_thread(session: &str) -> bool {
    session.len() == 36
        && session.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

pub(crate) fn bind(
    tx: &Transaction<'_>,
    batch: &str,
    caller: &Caller,
) -> Result<(), DatabaseError> {
    if let Some(thread) = origin(caller) {
        tx.execute(
            "INSERT INTO sketch_conversations(batch_id,owner_uid,thread_id) VALUES ($1,$2,$3)",
            params![batch, i64::from(caller.uid), thread],
        )?;
    }
    Ok(())
}

pub(crate) fn enqueue(
    tx: &Transaction<'_>,
    batch: &str,
    update_id: i64,
    body: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    // Pre-upgrade and non-Codex albums retain the repository notification.
    // Never guess a thread from a project, owner, or the latest open chat.
    tx.execute(
        "INSERT INTO sketch_conversation_deliveries(update_id,batch_id,chat_id,body,created_at)
         SELECT i.update_id,c.batch_id,i.chat_id,$3,$4
         FROM sketch_conversations c JOIN telegram_agent_inbox i ON i.update_id=$2
         JOIN telegram_sketch_albums a ON a.batch_id=c.batch_id AND a.chat_id=i.chat_id
         WHERE c.batch_id=$1 AND i.sender_id=i.chat_id AND i.chat_type='private'
         ON CONFLICT (update_id) DO NOTHING",
        params![batch, update_id, body, now],
    )?;
    Ok(())
}

struct Pending {
    id: i64,
    uid: u32,
    thread: String,
    client_id: String,
    first_send_ms: Option<i64>,
}

// Check authorization before every attempt and again at the actual send.
// Keep replies ordered per publisher, including across restart or reconnect.
// One daemon owns delivery after the installer fence opens.
fn claim(db: &Database) -> Result<Option<Pending>, DatabaseError> {
    db.transaction(|tx| {
        let row = tx.query_row(
            "SELECT d.update_id, c.owner_uid, c.thread_id, d.batch_id,
                    floor(extract(epoch from d.first_send_at)*1000)::bigint
             FROM sketch_conversation_deliveries d
             JOIN telegram_delivery_targets c USING (update_id)
             WHERE d.body IS NOT NULL AND d.next_attempt<=now() AND NOT EXISTS (
                 SELECT 1 FROM sketch_conversation_deliveries older
                 JOIN telegram_delivery_targets prior USING(update_id)
                 WHERE older.body IS NOT NULL AND prior.owner_uid=c.owner_uid
                   AND prior.thread_id=c.thread_id AND older.update_id<d.update_id)
             ORDER BY d.next_attempt, d.update_id LIMIT 1 FOR UPDATE OF d SKIP LOCKED",
            [],
            |r| Ok(Pending {
                id: r.get(0)?,
                uid: r.get(1)?,
                thread: r.get(2)?,
                client_id: match r.get::<_,Option<String>>(3)? {
                    Some(batch)=>format!("dc2-design-{batch}-{}",r.get::<_,i64>(0)?),
                    None=>format!("dc2-reply-{}",r.get::<_,i64>(0)?),
                },
                first_send_ms: r.get(4)?,
            }),
        ).optional()?;
        if let Some(item) = &row {
            tx.execute(
                "UPDATE sketch_conversation_deliveries SET attempts=attempts+1,
                 next_attempt=now() + make_interval(secs => LEAST(300, 10 * (1 << LEAST(attempts,5))))
                 WHERE update_id=$1", [item.id],
            )?;
        }
        Ok(row)
    })
}

fn authorized_body(db: &Database, id: i64, sending: bool) -> Result<Option<String>, DatabaseError> {
    db.transaction(|tx| {
        let body = tx.query_row(
            "UPDATE sketch_conversation_deliveries d SET first_send_at=
                CASE WHEN $2 THEN COALESCE(d.first_send_at,clock_timestamp()) ELSE d.first_send_at END
             WHERE d.update_id=$1 AND d.body IS NOT NULL AND (
               EXISTS (SELECT 1 FROM telegram_sketch_albums a JOIN telegram_sketch_owners o
                  ON o.chat_id=a.chat_id AND o.user_id=a.owner_id AND o.linked_at=a.linked_at
                  WHERE d.batch_id=a.batch_id AND d.chat_id=a.chat_id)
               OR EXISTS (SELECT 1 FROM telegram_authorized_routes r
                  WHERE r.history_id=d.route_history_id AND r.chat_id=d.chat_id)
             ) RETURNING d.body",
            params![id,sending], |r| r.get::<_, String>(0),
        ).optional()?;
        if body.is_none() {
            // A disabled, revoked or re-linked account cannot authorize
            // delayed instructions by subsequently enabling the bot again.
            tx.execute("DELETE FROM sketch_conversation_deliveries WHERE update_id=$1 AND body IS NOT NULL", [id])?;
        }
        Ok(body)
    })
}

fn deliver(db: &Database, source: &CodexUsageSource, item: &Pending) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(25);
    let (mut socket, _) = connect("devcoordinator2-sketch-replies", source, deadline)?;
    let mut id = 1;
    let mut call = |method, params| {
        id += 1;
        exchange(&mut socket, id, method, params, deadline)
    };
    let thread_id = &item.thread;
    let state = call(
        "thread/read",
        json!({"threadId":thread_id,"includeTurns":false}),
    )?;
    let thread = &state["thread"];
    if thread["id"] != *thread_id
        || thread["ephemeral"] == true
        || thread["canAcceptDirectInput"] == false
    {
        return Err("unavailable_destination".into());
    }
    if let Some(first_send_ms) = item.first_send_ms {
        // A turn summary omits inputs steered into a busy chat. Check message
        // identities in the actual timeline, newest first. Never persist or
        // log its contents, and never resend on a truncated or failed read.
        let mut cursor = Value::Null;
        loop {
            let recent = call(
                "thread/items/list",
                json!({
                    "threadId":thread_id, "limit":12, "sortDirection":"desc","cursor":cursor
                }),
            )?;
            let page = recent["data"].as_array().ok_or("unconfirmed_history")?;
            if page.iter().any(|v| {
                v["item"]["type"] == "userMessage" && v["item"]["clientId"] == item.client_id
            }) {
                return Ok(());
            }
            // Both processes run on this host. Allow a margin for timestamp
            // granularity. Compare user messages only, since a long-running
            // command can have started before later input in the same turn.
            if page.iter().any(|v| {
                v["item"]["type"] == "userMessage"
                    && v["startedAtMs"]
                        .as_i64()
                        .is_some_and(|t| t < first_send_ms.saturating_sub(5000))
            }) {
                break;
            }
            match recent.get("nextCursor") {
                Some(Value::Null) => break,
                Some(next) if next.is_string() && *next != cursor && !page.is_empty() => {
                    cursor = next.clone()
                }
                _ => return Err("unconfirmed_history".into()),
            }
        }
    }
    match thread["status"]["type"].as_str() {
        Some("notLoaded") => {
            let resumed = call(
                "thread/resume",
                json!({"threadId":thread_id,"excludeTurns":true}),
            )?;
            if resumed["thread"]["id"] != *thread_id
                || resumed["thread"]["canAcceptDirectInput"] == false
            {
                return Err("resume_mismatch".into());
            }
        }
        Some("idle" | "active") => {}
        _ => return Err("unavailable_thread".into()),
    }
    let Some(body) =
        authorized_body(db, item.id, true).map_err(|_| "delivery_state_unavailable")?
    else {
        return Ok(());
    };
    // Codex starts or steers atomically. Do not fork, interrupt, change
    // approval settings, or substitute a fresh conversation.
    let receipt = call(
        "turn/start",
        json!({
            "threadId":thread_id,
            "clientUserMessageId":item.client_id,
            "input":[{"type":"text","text":body,"text_elements":[]}]
        }),
    )?;
    if receipt["turn"]["id"].as_str().is_none_or(str::is_empty) {
        return Err("turn_unconfirmed".into());
    }
    Ok(())
}

fn step(db: &Database, sources: &[CodexUsageSource]) -> Result<Option<i64>, DatabaseError> {
    let Some(item) = claim(db)? else {
        return Ok(None);
    };
    if authorized_body(db, item.id, false)?.is_none() {
        return Ok(Some(item.id));
    }
    let Some(source) = sources.iter().find(|s| s.uid == item.uid) else {
        tracing::warn!("Telegram reply awaiting the publisher's configured Codex connection");
        return Ok(Some(item.id));
    };
    if deliver(db, source, &item).is_ok() {
        db.transaction(|tx| {
            tx.execute("UPDATE sketch_conversation_deliveries SET body=NULL, delivered_at=now() WHERE update_id=$1", [item.id])?;
            Ok(())
        })?;
    } else {
        tracing::warn!("Telegram reply pending, will retry the same Codex conversation");
    }
    Ok(Some(item.id))
}

pub async fn run(
    db: Database,
    sources: Vec<CodexUsageSource>,
    signal: std::sync::Arc<tokio::sync::Notify>,
    receipts: tokio::sync::broadcast::Sender<i64>,
    mut shutdown: watch::Receiver<bool>,
) {
    let sources = std::sync::Arc::new(sources);
    while !*shutdown.borrow() {
        let db = db.clone();
        let sources = sources.clone();
        match tokio::task::spawn_blocking(move || step(&db, &sources)).await {
            Ok(Ok(Some(id))) => {
                let _ = receipts.send(id);
                continue;
            }
            Ok(Ok(None)) => {}
            _ => tracing::warn!("Could not check pending Telegram replies"),
        }
        tokio::select! {
            // Committed replies wake the publisher immediately. Recheck the
            // durable queue for failed attempts and cross-process recovery.
            _ = tokio::time::timeout(Duration::from_secs(10), signal.notified()) => {},
            _ = shutdown.wait_for(|v| *v) => break,
        }
    }
}
