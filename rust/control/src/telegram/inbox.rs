//! Agent tools exist only for the lifetime of the running provider turn.
//! A list is an observation. Only an explicit acknowledgement consumes
//! another item. The active message already has its own durable claim.
use super::*;
use crate::agent_hub::AgentHubService;
use crate::database::params;
use devcoordinator2_api::persistent_agent::Settings;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Action {
    #[serde(deserialize_with = "nonempty_choices")]
    pub(super) select: Vec<u16>,
    pub(super) forward: Option<bool>,
    pub(super) reply: Option<String>,
    pub(super) media_summary: Option<String>,
    mark_read: bool,
}

fn nonempty_choices<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u16>, D::Error> {
    let choices = Vec::<u16>::deserialize(d)?;
    if choices.is_empty() {
        return Err(serde::de::Error::custom(
            "Choose at least one displayed option.",
        ));
    }
    Ok(choices)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {
        #[serde(default)]
        after_message: i64,
        #[serde(default)]
        after_diagnostic: i64,
        #[serde(default)]
        after_hub: Option<String>,
        #[serde(default)]
        after_repository: i64,
    },
    Repository {
        id: i64,
    },
    History {
        id: Option<i64>,
        chat_id: i64,
        #[serde(default)]
        query: String,
        before: Option<i64>,
        after: Option<i64>,
        limit: Option<u16>,
    },
    Open {
        id: i64,
    },
    Act {
        #[serde(default)]
        id: Option<i64>,
        action: Action,
    },
    Diagnostic {
        id: i64,
        version: String,
        #[serde(default)]
        decision: Option<Value>,
    },
    Receipt {
        #[serde(default)]
        id: Option<i64>,
    },
    Hub {
        id: String,
        forward: bool,
    },
}

fn invalid() -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, "Invalid agent inbox request.")
}
pub(super) fn changed() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ConfigurationConflict,
        "Read the current inbox again.",
    )
}
pub(super) fn denied() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "The active agent or recipient changed.",
    )
}

const RECEIPT_SQL:&str="SELECT left(p.display_name,120), b.sketch_set, d.created_at,
      d.first_send_at IS NOT NULL, to_char(d.delivered_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
    FROM sketch_conversation_deliveries d
    JOIN telegram_sketch_albums a ON a.chat_id=d.chat_id AND a.batch_id=d.batch_id
    JOIN telegram_sketch_owners o ON o.chat_id=a.chat_id AND o.user_id=a.owner_id AND o.linked_at=a.linked_at
    JOIN sketch_batches b ON b.batch_id=d.batch_id
    JOIN repositories p ON p.repository_id=b.repository_id
    WHERE d.chat_id=$1";

fn receipt_row(row: &Row<'_>) -> crate::database::Result<Value> {
    let accepted = row.get::<_, Option<String>>(4)?;
    let state = if accepted.is_some() {
        "accepted"
    } else if row.get::<_, bool>(3)? {
        "awaiting_confirmation"
    } else {
        "queued"
    };
    Ok(
        json!({"state":state,"project":row.get::<_,String>(0)?,"album":row.get::<_,String>(1)?,
        "queued_at":row.get::<_,String>(2)?,"accepted_at":accepted}),
    )
}

pub(crate) fn sketch_receipt(
    tx: &Transaction<'_>,
    chat: i64,
    update: i64,
) -> Result<Option<Value>, DatabaseError> {
    Ok(tx
        .query_row(
            &format!("{RECEIPT_SQL} AND d.update_id=$2"),
            params![chat, update],
            receipt_row,
        )
        .optional()?)
}

pub(crate) fn delivery_receipt(
    tx: &Transaction<'_>,
    chat: i64,
    update: i64,
) -> Result<Option<Value>, DatabaseError> {
    if let Some(value) = sketch_receipt(tx, chat, update)? {
        return Ok(Some(value));
    }
    replies::receipt(tx, chat, update)
}

impl TelegramService {
    pub(crate) fn delivery_context(
        &self,
        message: &TelegramAgentMessage,
    ) -> Result<Value, ProtocolError> {
        if message.chat_type != "private" || message.sender_id != Some(message.chat_id) {
            return Ok(Value::Null);
        }
        self.inner.database.read_transaction(|tx| {
            let mut query=tx.prepare(&format!("{RECEIPT_SQL} AND d.update_id<$2 ORDER BY d.update_id DESC LIMIT 5"))?;
            let mut designs=query.query_map(params![message.chat_id,message.update_id],receipt_row)?.collect::<Result<Vec<_>,_>>()?;
            designs.extend(replies::recent(tx,message)?);
            designs.sort_by(|a,b| b["queued_at"].as_str().cmp(&a["queued_at"].as_str()));
            designs.truncate(5);
            let mut hub=tx.prepare(
                "SELECT left(h.name,120),m.created_at FROM telegram_agent_inbox i
                 JOIN telegram_sketch_owners o ON o.chat_id=i.chat_id AND o.linked_at<=i.created_at
                 JOIN telegram_agent_routes r ON r.chat_id=i.chat_id AND r.telegram_message_id=i.reply_to_message_id
                 JOIN agent_hub_rooms h ON h.room_id=r.room_id AND h.space='private' AND h.archived_at IS NULL
                 JOIN agent_hub_agents a ON a.handle='devcoordinator-telegram-agent' AND a.token_hash='local-runtime'
                 JOIN agent_hub_room_members rm ON rm.room_id=h.room_id AND rm.agent_id=a.agent_id
                 JOIN agent_hub_messages m ON m.sender_agent_id=a.agent_id AND m.client_message_id='telegram:'||i.update_id::text AND m.room_id=r.room_id
                 WHERE i.chat_id=$1 AND i.sender_id=i.chat_id AND i.update_id<$2 ORDER BY i.update_id DESC LIMIT 5")?;
            let posts=hub.query_map(params![message.chat_id,message.update_id],|r|Ok(json!({
                "room":r.get::<_,String>(0)?,"posted_at":r.get::<_,String>(1)?,"state":"posted"
            })))?.collect::<Result<Vec<_>,_>>()?;
            Ok(json!({"codex":designs,"hub":posts}))
        }).map_err(database_error)
    }

    pub(crate) fn describe(
        &self,
        message: &TelegramAgentMessage,
        files: &[TelegramAgentMediaFile],
    ) -> Result<Value, ProtocolError> {
        let mut data = json!({"id":message.inbox_id,"chat_id":message.chat_id,"chat_type":message.chat_type,
            "message_id":message.message_id,"reply_to_message_id":message.reply_to_message_id,
            "sender":message.sender_label,"chat":message.chat_label,"received_at":message.created_at,
            "user":message.reply_content(files)});
        data["reply_to"] = self.reply_history(message)?;
        if files.is_empty() && message.text.is_none() && message.caption.is_none() {
            let mut raw = message.raw.clone();
            if let Some(fields) = raw.as_object_mut() {
                fields.remove("reply_to_message");
            }
            data["structured_message"] = raw;
        }
        if message.sketch_context.is_some() {
            data["design"] = self.sketch_context(message)?;
            if data["design"]["automatic_reply"] == true {
                data["codex_reply"] = json!(true);
            }
        } else if message
            .raw
            .pointer("/reply_to_message/media_group_id")
            .is_some()
        {
            data["unverified_album"] = json!(true);
        } else if let Some(reply) = message.reply_to_message_id
            && let Some(room) = self.agent_route(message.chat_id, reply)?
        {
            data["hub_room"] = json!(room);
            data["hub_room_name"] = json!(self.hub_room_name(&room)?);
        }
        if message.chat_type == "private" {
            if message.reply_to_message_id.is_some()
                && self
                    .inner
                    .database
                    .read_transaction(|tx| replies::available(tx, message))
                    .map_err(database_error)?
            {
                data["codex_reply"] = json!(true);
            }
            data["recent_deliveries"] = self.delivery_context(message)?;
        }
        Ok(data)
    }

    #[cfg(test)]
    pub(crate) fn finish_message(
        &self,
        message: &TelegramAgentMessage,
        session: Option<&str>,
        error: Option<&str>,
        reply: &str,
    ) -> Result<(), ProtocolError> {
        self.finish_review(message, session, error, reply, true)
    }

    pub(crate) fn finish_review(
        &self,
        message: &TelegramAgentMessage,
        session: Option<&str>,
        error: Option<&str>,
        reply: &str,
        automatic: bool,
    ) -> Result<(), ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        let key = format!("telegram-{}", message.inbox_id);
        self.inner.database.transaction(|tx|{
            let updated=tx.execute("UPDATE agent_runtime_session SET provider_session_id=COALESCE($1,provider_session_id),
                   status=$2,active_request_id=NULL,last_error=$3,updated_at=$4
                 WHERE singleton=1 AND active_request_id=$5",
                params![session,if error.is_some() {"failed"}else{"waiting"},error,now,key])?;
            if updated==1 && automatic && error.is_none() {
                if message.sketch_context.is_some() {
                    sketch_replies::automatic(tx,message,&now)?;
                }else {
                    replies::dispatch(tx,message,None,None,&now)?;
                }
            }
            if updated==1 && !reply.is_empty() {
                if message.sketch_context.is_some(){
                    sketch_replies::queue_final(tx,message,reply,&now)?;
                } else {
                    history::queue_reply(tx,message,reply,&now)?;
                }
            }
            Ok(())
        }).map_err(database_error)?;
        self.inner.delivery_wake.notify_one();
        self.inner.sketch_wake.notify_one();
        Ok(())
    }
}

pub(crate) struct Turn<'a> {
    service: &'a TelegramService,
    hub: &'a AgentHubService,
    settings: &'a Settings,
    key: String,
    current: Option<&'a TelegramAgentMessage>,
    opened: BTreeMap<i64, (TelegramAgentMessage, AgentMedia)>,
    diagnostics: BTreeMap<i64, String>,
    seen_repository: BTreeSet<i64>,
    hub_pending: BTreeMap<String, devcoordinator2_api::agent_hub::Delivery>,
    forwarded: BTreeMap<i64, (i64, i64)>,
    pub(crate) replied: bool,
    pub(crate) rejected_action: bool,
}

impl<'a> Turn<'a> {
    pub(crate) fn new(
        service: &'a TelegramService,
        hub: &'a AgentHubService,
        settings: &'a Settings,
        key: String,
        current: Option<&'a TelegramAgentMessage>,
    ) -> Self {
        Self {
            service,
            hub,
            settings,
            key,
            current,
            opened: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            seen_repository: BTreeSet::new(),
            hub_pending: BTreeMap::new(),
            forwarded: BTreeMap::new(),
            replied: false,
            rejected_action: false,
        }
    }

    fn authenticate(&self, tx: &Transaction<'_>) -> Result<(), DatabaseError> {
        let valid=tx.query_row("SELECT 1 FROM agent_runtime_settings WHERE singleton=1 AND enabled AND execution_uid=$1 AND revision=$2 FOR SHARE",
            params![i64::from(self.settings.execution_uid),self.settings.revision], |_| Ok(())).optional()?.is_some();
        if !valid || tx.query_row("SELECT 1 FROM agent_runtime_session WHERE singleton=1 AND active_request_id=$1 FOR SHARE",
             [&self.key], |_|Ok(())).optional()?.is_none(){
            return Err(denied().into())
        }
        Ok(())
    }

    async fn allowed(&self, message: &TelegramAgentMessage) -> Result<bool, ProtocolError> {
        Ok(self
            .service
            .authorized_message(message, &self.settings.chat_allowlist)?
            && self.service.addressed_to_agent(message).await?)
    }

    pub(crate) async fn handle(&mut self, value: Value) -> Result<Value, ProtocolError> {
        let current_action = value["op"] == "act"
            && self
                .current
                .is_some_and(|m| value.get("id").is_none_or(|id| *id == m.inbox_id));
        let result = self.execute(value).await;
        // A rejected action must never become an automatic handoff on exit.
        if current_action {
            self.rejected_action = result.is_err()
        }
        result
    }

    async fn execute(&mut self, value: Value) -> Result<Value, ProtocolError> {
        let request = if value == json!({}) {
            Request::List {
                after_message: 0,
                after_diagnostic: 0,
                after_hub: None,
                after_repository: 0,
            }
        } else {
            serde_json::from_value(value).map_err(|_| invalid())?
        };
        self.service
            .inner
            .database
            .transaction(|tx| self.authenticate(tx))
            .map_err(database_error)?;
        match request {
            Request::List {
                after_message,
                after_diagnostic,
                after_hub,
                after_repository,
            } => {
                self.list(
                    after_message,
                    after_diagnostic,
                    after_hub.as_deref(),
                    after_repository,
                )
                .await
            }
            Request::History {
                id,
                chat_id,
                query,
                before,
                after,
                limit,
            } => {
                let target = match id {
                    Some(id) => Some(self.target(Some(id))?),
                    None => self.current,
                };
                if self
                    .current
                    .is_some_and(|m| m.chat_type != "private" && m.chat_id != chat_id)
                {
                    return Err(denied());
                }
                self.service
                    .inner
                    .database
                    .transaction(|tx| {
                        self.authenticate(tx)?;
                        history::search(tx, target, chat_id, &query, before, after, limit)
                    })
                    .map_err(database_error)
            }
            Request::Repository { id } => {
                if !self.seen_repository.contains(&id) {
                    return Err(denied());
                }
                self.service
                    .inner
                    .database
                    .transaction(|tx| {
                        self.authenticate(tx)?;
                        if tx.execute("DELETE FROM telegram_repository_inbox WHERE seq=$1", [id])?
                            != 1
                        {
                            return Err(changed().into());
                        }
                        Ok(())
                    })
                    .map_err(database_error)?;
                self.seen_repository.remove(&id);
                Ok(json!({"read":true}))
            }
            Request::Open { id } => self.open(id).await,
            Request::Act { id, action } => self.act(id, action).await,
            Request::Receipt { id } => self.receipt(id).await,
            Request::Diagnostic {
                id,
                version,
                decision,
            } => self.read_diagnostic(id, &version, decision),
            Request::Hub { id, forward } => self.hub_read(&id, forward, None),
        }
    }

    fn pending(&self, after: i64, limit: i64) -> Result<Vec<TelegramAgentMessage>, ProtocolError> {
        self.service
            .inner
            .database
            .read(|db| {
                let mut q = db.prepare(
                    "SELECT inbox_id,update_id,chat_id,message_id,sender_id,chat_type,chat_label,
                 sender_label,text,caption,raw_json,media_json,reply_to_message_id,created_at,
                 attempts,last_error,sketch_context::text FROM telegram_agent_inbox
                 WHERE processed_at IS NULL AND inbox_id>$1 ORDER BY inbox_id LIMIT $2",
                )?;
                Ok(q.query_map(params![after, limit], agent_message_row)?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(database_error)
    }

    async fn list(
        &mut self,
        after: i64,
        after_diag: i64,
        hub_cursor: Option<&str>,
        after_repository: i64,
    ) -> Result<Value, ProtocolError> {
        if after < 0 || after_diag < 0 || after_repository < 0 {
            return Err(invalid());
        }
        let mut messages = vec![];
        let mut rows = self.pending(after, 9)?;
        let more = rows.len() > 8;
        rows.truncate(8);
        let cursor = more.then(|| rows.last().unwrap().inbox_id);
        for m in rows {
            if self.allowed(&m).await? {
                messages.push(json!({"id":m.inbox_id,"chat_type":m.chat_type,"received_at":m.created_at,
                   "text":m.text,"caption":m.caption,"media":m.media.iter().map(|m|&m.kind).collect::<Vec<_>>(),
                   "open_for_context":true}));
            }
        }
        let now = timestamp(self.service.inner.clock.now_utc())?;
        let (mut items, mut repository) = self
            .service
            .inner
            .database
            .transaction(|tx| {
                self.authenticate(tx)?;
                Ok((
                    notifications::pending_diagnostics(tx, &now, after_diag, 9)?,
                    context::repository_mail(tx, after_repository, 9)?,
                ))
            })
            .map_err(database_error)?;
        let next_repo = (repository.len() > 8).then(|| repository[7]["id"].clone());
        repository.truncate(8);
        self.seen_repository
            .extend(repository.iter().filter_map(|m| m["id"].as_i64()));
        let more = items.len() > 8;
        items.truncate(8);
        let next_diag = more.then(|| items.last().unwrap().id);
        let mut diagnostics = Vec::new();
        for item in items {
            let facts: Value = serde_json::from_str(&item.body).map_err(|_| changed())?;
            let version = crate::storage::hash(item.body.as_bytes());
            diagnostics
                .push(json!({"id":item.id,"kind":item.kind,"version":version,"facts":facts}));
            self.diagnostics.insert(item.id, version);
        }
        let agent = self.hub.local_runtime_agent()?;
        let deliveries = self
            .hub
            .local_runtime_receive(&agent.agent_id, None, hub_cursor, 8)?;
        let mut rooms = vec![];
        for d in deliveries.deliveries {
            rooms.push(hub_context(self.service, &d)?);
            self.hub_pending.insert(d.delivery_id.clone(), d);
        }
        Ok(
            json!({"messages":messages,"diagnostics":diagnostics,"hub":rooms,"after_message":cursor,
            "repository":repository,"after_repository":next_repo,"after_diagnostic":next_diag,"after_hub":deliveries.next}),
        )
    }

    async fn open(&mut self, id: i64) -> Result<Value, ProtocolError> {
        if id <= 0 {
            return Err(invalid());
        }
        if !self.opened.contains_key(&id) {
            let message = self
                .pending(id - 1, 1)?
                .pop()
                .filter(|m| m.inbox_id == id)
                .ok_or_else(changed)?;
            if !self.allowed(&message).await? {
                return Err(denied());
            }
            // Bound temporary attachments, not the number of messages that
            // can be handled in this turn. Acknowledgement releases the files.
            if !message.media.is_empty()
                && self
                    .opened
                    .values()
                    .filter(|(_, m)| !m.files.is_empty())
                    .count()
                    >= 32
            {
                return Err(invalid());
            }
            let media = self
                .service
                .download_agent_media(&message, self.settings.execution_uid)
                .await?;
            self.opened.insert(id, (message, media));
        }
        let (message, media) = &self.opened[&id];
        if !self.allowed(message).await? {
            return Err(denied());
        }
        self.service.describe(message, &media.files)
    }

    fn target(&self, id: Option<i64>) -> Result<&TelegramAgentMessage, ProtocolError> {
        self.current
            .filter(|m| id.is_none_or(|id| id == m.inbox_id))
            .or_else(|| self.opened.get(&id?).map(|pair| &pair.0))
            .ok_or_else(invalid)
    }

    async fn receipt(&self, id: Option<i64>) -> Result<Value, ProtocolError> {
        let (chat_id, update_id) = if let Some(key) = id.and_then(|id| self.forwarded.get(&id)) {
            *key
        } else {
            let message = self.target(id)?;
            if !self.allowed(message).await? {
                return Err(denied());
            }
            (message.chat_id, message.update_id)
        };
        self.service
            .inner
            .database
            .transaction(|tx| {
                self.authenticate(tx)?;
                Ok(delivery_receipt(tx, chat_id, update_id)?
                    .unwrap_or_else(|| json!({"state":"no_receipt"})))
            })
            .map_err(database_error)
    }

    fn read_diagnostic(
        &mut self,
        id: i64,
        version: &str,
        decision: Option<Value>,
    ) -> Result<Value, ProtocolError> {
        if self.diagnostics.get(&id).map(String::as_str) != Some(version) {
            return Err(changed());
        }
        let now = timestamp(self.service.inner.clock.now_utc())?;
        let answer = decision.map(|v| v.to_string());
        self.service
            .inner
            .database
            .transaction(|tx| {
                self.authenticate(tx)?;
                let body = tx
                    .query_row(
                        "SELECT body FROM agent_runtime_notifications WHERE notification_id=$1",
                        [id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .ok_or_else(changed)?;
                if crate::storage::hash(body.as_bytes()) != version
                    || !notifications::read_diagnostic(tx, &now, id, &body, answer.as_deref())?
                {
                    return Err(changed().into());
                }
                Ok(())
            })
            .map_err(database_error)?;
        self.diagnostics.remove(&id);
        self.service.inner.delivery_wake.notify_one();
        Ok(json!({"read":true}))
    }

    pub(crate) fn pending_hub(&self, id: &str) -> bool {
        self.hub_pending.contains_key(id)
    }

    pub(crate) fn offer_hub(&mut self, d: devcoordinator2_api::agent_hub::Delivery) {
        self.hub_pending.insert(d.delivery_id.clone(), d);
    }

    pub(crate) fn finish_hub(&mut self, id: &str, answer: &str) -> Result<(), ProtocolError> {
        let send = answer.trim() != "NO_REPLY" && !answer.trim().is_empty();
        self.hub_read(id, send, Some(answer)).map(|_| ())
    }

    fn hub_read(
        &mut self,
        id: &str,
        forward: bool,
        summary: Option<&str>,
    ) -> Result<Value, ProtocolError> {
        let d = self.hub_pending.get(id).ok_or_else(changed)?;
        let agent = self.hub.local_runtime_agent()?;
        let chats = if forward {
            self.service.agent_chat_ids(&self.settings.chat_allowlist)?
        } else {
            vec![]
        };
        if forward && chats.is_empty() {
            return Err(denied());
        }
        let count = self
            .service
            .enqueue_hub_relay(&agent.agent_id, d, &chats, summary, |tx| {
                self.authenticate(tx)
            })?;
        self.hub_pending.remove(id);
        Ok(json!({"read":true,"queued":count}))
    }

    async fn act(&mut self, id: Option<i64>, mut action: Action) -> Result<Value, ProtocolError> {
        action.select.sort_unstable();
        if action.select.iter().any(|i| !(1..=3).contains(i))
            || action.select.windows(2).any(|p| p[0] == p[1])
            || action.reply.as_deref().is_some_and(|s| {
                s.trim().is_empty() || s.contains('\0') || s.chars().count() > MESSAGE_MAX_CHARS
            })
            || action.media_summary.as_deref().is_some_and(|s| {
                action.forward != Some(true) || s.contains('\0') || s.chars().count() > 1000
            })
            || !(action.mark_read
                || action.reply.is_some()
                || action.forward.is_some()
                || !action.select.is_empty())
        {
            return Err(invalid());
        }
        let message = self.target(id)?.clone();
        let current = self.current.is_some_and(|m| m.inbox_id == message.inbox_id);
        if !current && !action.mark_read {
            return Err(invalid());
        }
        if !self.allowed(&message).await? {
            return Err(denied());
        }
        let now = timestamp(self.service.inner.clock.now_utc())?;
        let design = message.sketch_context.is_some();
        if !design && !action.select.is_empty() {
            return Err(invalid());
        }
        // Subscribe before committing. A fast publisher can acknowledge
        // before the provider even asks about its first delivery.
        let signal = &self.service.inner.sketch_receipts;
        let progress = (action.forward != Some(false) && signal.strong_count() > 1)
            .then(|| signal.subscribe());
        let (mut receipt, activation) = self
            .service
            .inner
            .database
            .transaction(|tx| {
                self.authenticate(tx)?;
                let sender = message.sender_id.ok_or_else(denied)?;
                let auth = tx
                    .query_row(
                        "SELECT 1 FROM telegram_sketch_owners WHERE chat_id=$1 FOR SHARE",
                        [sender],
                        |_| Ok(()),
                    )
                    .optional()?;
                if auth.is_none() {
                    return Err(denied().into());
                }
                if !current
                    && tx.execute(
                        "UPDATE telegram_agent_inbox SET processed_at=$1,attempts=attempts+1
                WHERE inbox_id=$2 AND update_id=$3 AND processed_at IS NULL",
                        params![now, message.inbox_id, message.update_id],
                    )? != 1
                {
                    return Err(changed().into());
                }
                if design {
                    return sketch_replies::act(tx, &message, &action, &now);
                }
                let posted = replies::dispatch(
                    tx,
                    &message,
                    action.forward,
                    action.media_summary.as_deref(),
                    &now,
                )?;
                if let Some(text) = &action.reply {
                    history::queue_reply(tx, &message, text, &now)?;
                }
                Ok((
                    json!({"delivery":posted,"reply":action.reply.as_ref().map(|_|"queued")}),
                    None,
                ))
            })
            .map_err(database_error)?;
        if !current {
            if receipt["delivery"].is_object() {
                self.forwarded
                    .insert(message.inbox_id, (message.chat_id, message.update_id));
            }
            self.opened.remove(&message.inbox_id);
        }
        if current && receipt["reply"] == "queued" {
            self.replied = true
        }
        receipt["read"] = json!(true);
        sketch_replies::publish(self.service, now, activation);
        if let Some(mut updates) = progress
            && receipt["delivery"]["state"] == "queued"
        {
            // An unresponsive app-server must never hold up agent tools.
            // Only the durable receipt can confirm a delivery.
            let _ = tokio::time::timeout(StdDuration::from_secs(2), async {
                while let Ok(update) = updates.recv().await {
                    if update == message.update_id {
                        break;
                    }
                }
            })
            .await;
            if let Ok(Some(latest)) = self.service.inner.database.transaction(|tx| {
                self.authenticate(tx)?;
                delivery_receipt(tx, message.chat_id, message.update_id)
            }) {
                receipt["delivery"] = latest;
            }
        }
        Ok(receipt)
    }
}

pub(crate) fn hub_context(
    service: &TelegramService,
    d: &devcoordinator2_api::agent_hub::Delivery,
) -> Result<Value, ProtocolError> {
    let m = &d.message;
    let sender = &m.sender;
    Ok(
        json!({"id":d.delivery_id,"sender":sender.display_name,"project":sender.repository_label,
        "message_id":m.message_id,"room_id":m.room_id,"room_name":service.hub_room_name(&m.room_id)?,
        "agent_id":sender.agent_id,"handle":sender.handle,"repository_label":sender.repository_label,
        "domain":sender.domain_label,"subject":sender.current_subject,
        "message":m.body,"sent_at":m.created_at,"attachment_count":m.attachments.len()}),
    )
}
