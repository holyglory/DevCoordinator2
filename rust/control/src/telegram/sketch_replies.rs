//! Only a Telegram Reply to a delivered album or its own clarification
//! carries authority for that album. The inbox binding, original messages
//! and follow-up prompts are private. Never derive them from quoted text.
use super::*;
use crate::database::params;
use crate::events::NewEvent;
use crate::sketches::SketchService;
use devcoordinator2_api::params::{SketchActivate, SketchActivationAction};
use devcoordinator2_api::results::{OtherOwnedEvent, OwnedEvent};

const STALE_CHOICE: &str = "This design has changed. Your reply did not change the selection. Check the latest set or open Sketches in the Console.";
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Binding {
    batch: String,
    revision: u32,
    owner: String,
    linked_at: String,
    position: Option<u16>,
    previous_update: Option<i64>,
}

pub(super) enum Route {
    Ordinary,
    Sketch(String),
    Skip,
}

struct Album {
    binding: Binding,
    repository: String,
    surface: String,
    title: String,
    actor: Option<String>,
    last_reply: Option<i64>,
    current_revision: u32,
    previous_prompt: Option<String>,
    previous_position: Option<u16>,
    project: String,
    has_origin: bool,
    previous_text: Option<String>,
    previous_caption: Option<String>,
}

impl Album {
    // Match only the IDs returned by our own successful Telegram sends.
    // Recheck the account and link generation at intake, before launching
    // the provider and again in the transaction that can change the design.
    fn for_reply(
        tx: &Transaction<'_>,
        message: &TelegramAgentMessage,
    ) -> Result<Vec<Self>, DatabaseError> {
        let Some(reply) = message.reply_to_message_id else {
            return Ok(vec![]);
        };
        let mut query = tx.prepare(
            "SELECT a.batch_id,a.revision,a.owner_id,a.linked_at,
                (SELECT n FROM jsonb_array_elements(a.message_ids) WITH ORDINALITY p(id,n)
                   WHERE p.id=to_jsonb($2::bigint)),r.update_id,
                b.repository_id,a.surface_id,b.sketch_set,
                (SELECT email FROM telegram_sketch_owners o
                   WHERE o.chat_id=a.chat_id AND o.user_id=a.owner_id
                     AND o.linked_at=a.linked_at FOR SHARE),
                a.last_reply_update_id,s.revision,r.prompt_text,i.text,i.caption,
                (i.sketch_context->>'position')::bigint, left(p.display_name,120),
                EXISTS(SELECT 1 FROM sketch_conversations c WHERE c.batch_id=a.batch_id)
             FROM telegram_sketch_albums a
             JOIN sketch_batches b ON b.batch_id=a.batch_id
             JOIN repositories p ON p.repository_id=b.repository_id
             JOIN sketch_surfaces s ON s.repository_id=b.repository_id AND s.surface_id=a.surface_id
             LEFT JOIN telegram_sketch_reply_routes r ON r.chat_id=a.chat_id
                AND r.batch_id=a.batch_id AND r.telegram_message_id=$2
             LEFT JOIN telegram_agent_inbox i ON i.update_id=r.update_id AND i.chat_id=r.chat_id
             WHERE a.chat_id=$1 AND a.message_ids IS NOT NULL AND
                (a.message_ids @> jsonb_build_array($2::bigint) OR r.update_id IS NOT NULL)
             LIMIT 2 FOR UPDATE OF a",
        )?;
        let rows = query.query_map(params![message.chat_id, reply], |r| {
            Ok(Self {
                binding: Binding {
                    batch: r.get(0)?,
                    revision: r.get(1)?,
                    owner: r.get(2)?,
                    linked_at: r.get(3)?,
                    position: r.get(4)?,
                    previous_update: r.get(5)?,
                },
                repository: r.get(6)?,
                surface: r.get(7)?,
                title: r.get(8)?,
                actor: r.get(9)?,
                last_reply: r.get(10)?,
                current_revision: r.get(11)?,
                previous_prompt: r.get(12)?,
                previous_text: r.get(13)?,
                previous_caption: r.get(14)?,
                previous_position: r.get(15)?,
                project: r.get(16)?,
                has_origin: r.get(17)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn automatic(&self, m: &TelegramAgentMessage) -> bool {
        self.has_origin
            && self.current_revision == self.binding.revision
            && self.last_reply.is_none_or(|id| id < m.update_id)
            && !m.forwarded()
            && m.raw.pointer("/from/is_bot") != Some(&Value::Bool(true))
            && (m.text.is_some() || m.caption.is_some() || !m.media.is_empty())
    }

    fn authorized(&self) -> bool {
        self.actor.is_some()
            && (self.binding.position.is_some() != self.binding.previous_update.is_some())
    }

    fn recheck(
        tx: &Transaction<'_>,
        message: &TelegramAgentMessage,
    ) -> Result<Option<Self>, DatabaseError> {
        let mut albums = Self::for_reply(tx, message)?;
        if let [album] = albums.as_slice()
            && album.authorized()
            && message.sketch_context.as_ref() == Some(&album.binding)
        {
            return Ok(albums.pop());
        }
        Ok(None)
    }

    fn choices(&self, tx: &Transaction<'_>) -> Result<Vec<Choice>, DatabaseError> {
        let mut statement = tx.prepare(
            "SELECT display_order,sketch_id,title,description FROM sketches WHERE batch_id=$1
             AND repository_id=$2 AND surface_id=$3 AND legacy=0 ORDER BY display_order",
        )?;
        let options = statement
            .query_map(
                params![self.binding.batch, self.repository, self.surface],
                |r| {
                    Ok(Choice {
                        position: r.get(0)?,
                        id: r.get(1)?,
                        title: r.get(2)?,
                        description: r.get(3)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        if !options.iter().map(|c| c.position).eq(1..=3) {
            return Err(telegram_unavailable("The sketch set is unavailable.").into());
        }
        Ok(options)
    }
}

#[derive(Serialize)]
struct Choice {
    position: u16,
    #[serde(skip)]
    id: String,
    title: String,
    description: String,
}

pub(super) fn bind(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
) -> Result<Route, DatabaseError> {
    if message.chat_type != "private" || message.reply_to_message_id.is_none() {
        return Ok(Route::Ordinary);
    }
    if message.chat_id <= 0
        || message.sender_id != Some(message.chat_id)
        || message
            .raw
            .pointer("/reply_to_message/chat/id")
            .is_some_and(|id| id.as_i64() != Some(message.chat_id))
    {
        return Ok(Route::Skip);
    }
    let albums = Album::for_reply(tx, message)?;
    if let [album] = albums.as_slice() {
        if !album.authorized() || album.last_reply.is_some_and(|id| id >= message.update_id) {
            return Ok(Route::Skip);
        }
        return Ok(Route::Sketch(json!(album.binding).to_string()));
    }
    // A reply can race persistence of a successful upload, or refer to an
    // old link. Never bind an ambiguous match. An unmatched reply goes
    // to the agent with an explicit request to clarify and no design route.
    if !albums.is_empty() {
        return Ok(Route::Skip);
    }
    Ok(Route::Ordinary)
}

// The inbox passes only the agent's explicit tool requests to these
// methods. Telegram text and captions are never parsed as actions.
impl TelegramService {
    pub(crate) fn sketch_context(
        &self,
        message: &TelegramAgentMessage,
    ) -> Result<Value, ProtocolError> {
        self.inner.database.transaction(|tx| {
            let album=Album::recheck(tx, message)?.ok_or_else(|| telegram_unavailable("Telegram sketch link changed."))?;
            let previous = match album.binding.previous_update {
                Some(id) => super::inbox::sketch_receipt(tx, message.chat_id, id)?,
                None => None,
            };
            Ok(json!({
                "context":super::context::repository(tx,&album.repository,None)?,
                "batch_id":album.binding.batch,
                "project": album.project, "album": album.title, "surface": album.surface,
                "displayed_options": album.choices(tx)?, "reply_to_position": album.binding.position,
                "design_has_changed": album.current_revision != album.binding.revision,
                "can_forward_to_publisher":album.has_origin,"automatic_reply":album.automatic(message),
                "previous_reply": album.previous_prompt, "previous_reply_to_position": album.previous_position,
                "previous_user_text": album.previous_text, "previous_user_caption": album.previous_caption,
                "previous_delivery": previous,
            }))
        }).map_err(database_error)
    }
}

impl Album {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        choices: &[u16],
        now: &str,
    ) -> Result<(String, Option<OwnedEvent>), DatabaseError> {
        let positions = choices
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let request = SketchActivate {
            repository_id: self.repository.clone(),
            surface_id: self.surface.clone(),
            sketch_ids: self
                .choices(tx)?
                .into_iter()
                .filter(|choice| choices.contains(&choice.position))
                .map(|choice| choice.id)
                .collect(),
            expected_revision: self.binding.revision,
            action: SketchActivationAction::Select,
            // History and ordinary agent notifications never contain private
            // user text, model output or Telegram identifiers.
            rationale: format!("Selected in Telegram by displayed position ({positions})."),
        };
        let actor = self
            .actor
            .as_deref()
            .ok_or_else(|| telegram_unavailable("Telegram link changed."))?;
        match SketchService::activate_in_transaction(tx, &request, actor, now) {
            Ok((_, id)) => {
                // The Telegram agent just made this selection. Only consume
                // its own copy, leaving the project notification untouched.
                tx.execute(
                    "DELETE FROM telegram_repository_inbox WHERE message_id=$1",
                    [id],
                )?;
                Ok((
                    format!("Saved your sketch selection ({positions})."),
                    Some(OwnedEvent::Other(OtherOwnedEvent {
                        review: None,
                        kind: "sketch.activation.changed".to_owned(),
                        repository_id: Some(self.repository.clone()),
                        deployment_id: None,
                        subject_kind: "sketch_surface".to_owned(),
                        subject_id: self.surface.clone(),
                    })),
                ))
            }
            Err(DatabaseError::Domain(error)) if error.code == ErrorCode::ConfigurationConflict => {
                Ok((STALE_CHOICE.into(), None))
            }
            Err(error) => Err(error),
        }
    }

    fn wake_body(
        &self,
        message: &TelegramAgentMessage,
        summary: Option<&str>,
        result: &str,
    ) -> String {
        let target = self.binding.position.map_or_else(
            || "a follow-up about this set".to_owned(),
            |position| format!("displayed option {position}"),
        );
        let mut body = format!(
            "Private Telegram reply to {target} in design batch {} for {}. {result} Resolve the current design before using it.\n",
            self.binding.batch, self.surface
        );
        if let Some(text) = &message.text {
            body.push_str("Original user text (verbatim)\n");
            body.push_str(text);
            body.push('\n');
        }
        if let Some(caption) = &message.caption {
            body.push_str("Original user caption (verbatim)\n");
            body.push_str(caption);
            body.push('\n');
        }
        if !message.media.is_empty() {
            let kinds = message
                .media
                .iter()
                .map(|m| m.kind.as_str())
                .collect::<Vec<_>>();
            body.push_str(&format!("Attached media: {}.\n", kinds.join(", ")));
            if let Some(summary) = summary {
                body.push_str(&format!(
                    "Agent's media summary (context only): {}\n",
                    summary
                ));
            }
        }
        // Telegram's text and caption fit before the bounded model summary.
        body.truncate(body.floor_char_boundary(24_000));
        body
    }
}

pub(super) fn automatic(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
    now: &str,
) -> Result<(), DatabaseError> {
    if let Some(album)=Album::recheck(tx,message)? && album.automatic(message)
        && tx.execute("UPDATE telegram_agent_inbox SET reply_handled=true WHERE update_id=$1 AND NOT reply_handled",[message.update_id])?==1{
        let body=album.wake_body(message,None,"No selection was made by the Telegram agent.");
        crate::sketch_wake::enqueue(tx,&album.binding.batch,message.update_id,&body,now)?;
        tx.execute("UPDATE telegram_sketch_albums SET last_reply_update_id=$1 WHERE chat_id=$2 AND batch_id=$3",
            params![message.update_id,message.chat_id,album.binding.batch])?;
    }
    Ok(())
}

pub(super) fn act(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
    request: &super::inbox::Action,
    now: &str,
) -> Result<(Value, Option<OwnedEvent>), DatabaseError> {
    let album = Album::recheck(tx, message)?
        .ok_or_else(|| telegram_unavailable("Telegram sketch link changed."))?;
    let batch = &album.binding.batch;
    let forward = request.forward.unwrap_or_else(|| album.automatic(message));
    tx.execute(
        "UPDATE telegram_agent_inbox SET reply_handled=true WHERE update_id=$1",
        [message.update_id],
    )?;
    let positions = &request.select;
    // Reading or replying to an earlier message remains possible after
    // handling a later one during this turn. Never apply an older choice
    // or send a project an out-of-order instruction.
    if (!positions.is_empty() || forward)
        && album.last_reply.is_some_and(|id| id > message.update_id)
    {
        return Err(telegram_unavailable(STALE_CHOICE).into());
    }
    if forward && !album.has_origin {
        return Err(telegram_unavailable("The album has no publishing chat.").into());
    }
    let mut event = None;
    let mut receipt = json!({});
    if !positions.is_empty() {
        if message.forwarded()
            || (message.text.is_none() && message.caption.is_none() && message.media.is_empty())
        {
            return Err(
                telegram_unavailable("A choice needs an original user instruction.").into(),
            );
        }
        let (detail, saved) = album.apply(tx, positions, now)?;
        receipt["selection"] = json!({"saved":saved.is_some(),"detail":detail});
        if saved.is_none() {
            return Ok((receipt, None));
        }
        event = saved;
    }
    if forward {
        let result = if event.is_some() {
            format!("Saved displayed options {positions:?} in Sketches.")
        } else {
            "The agent forwarded the user's words. Check the current selection in Sketches.".into()
        };
        let body = album.wake_body(message, request.media_summary.as_deref(), &result);
        crate::sketch_wake::enqueue(tx, batch, message.update_id, &body, now)?;
        receipt["delivery"] = json!(
            super::inbox::sketch_receipt(tx, message.chat_id, message.update_id)?.ok_or_else(
                || telegram_unavailable("The forwarding request could not be verified.")
            )?
        );
    }
    if forward || event.is_some() {
        tx.execute("UPDATE telegram_sketch_albums SET last_reply_update_id=$1 WHERE chat_id=$2 AND batch_id=$3",
            params![message.update_id,message.chat_id,batch])?;
    }
    if let Some(reply) = &request.reply {
        queue_response(tx, message, &album, reply, now)?;
        receipt["reply"] = json!("queued");
    }
    Ok((receipt, event))
}

// Preserve the exact bot reply for a later Telegram Reply to it. Sending
// an answer alone never changes a selection or wakes a project.
fn queue_response(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
    album: &Album,
    reply: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    let outbox = history::queue_reply(tx, message, reply, now)?;
    tx.execute(
        "INSERT INTO telegram_sketch_reply_routes(outbox_id,chat_id,batch_id,update_id,prompt_text)
        VALUES($1,$2,$3,$4,$5)",
        params![
            outbox,
            message.chat_id,
            album.binding.batch,
            message.update_id,
            reply
        ],
    )?;
    Ok(())
}

pub(super) fn queue_final(
    tx: &Transaction<'_>,
    message: &TelegramAgentMessage,
    reply: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    if let Some(album) = Album::recheck(tx, message)? {
        let text = reply.chars().take(MESSAGE_MAX_CHARS).collect::<String>();
        queue_response(tx, message, &album, &text, now)?;
    }
    Ok(())
}

pub(super) fn publish(service: &TelegramService, now: String, activation: Option<OwnedEvent>) {
    service.inner.delivery_wake.notify_one();
    service.inner.sketch_wake.notify_one();
    if let (Some(events), Some(event)) = (&service.sketch_events, activation) {
        let _ = events.publish(NewEvent {
            occurred_at: now,
            event,
            dedupe_key: None,
        });
    }
}
