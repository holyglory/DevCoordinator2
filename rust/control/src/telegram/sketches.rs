//! Private design albums use the same outbox, retained files, revision check,
//! activation history, and agent notification as the rest of the service.

use super::*;
use crate::database::params;
use crate::events::NewEvent;
use crate::sketches::{SketchService, verified_file};
use devcoordinator2_api::params::{SketchActivate, SketchActivationAction};
use devcoordinator2_api::results::{OtherOwnedEvent, OwnedEvent};
use reqwest::multipart::{Form, Part};

const HOW_TO_CHOOSE: &str = "Reply to any sketch in this set with 1, 2 or 3. To choose several, reply with numbers such as 1,3.";
const STALE_CHOICE: &str = "This design has changed. Your reply did not change the selection. Check the latest set or open Sketches in the Console.";
const UNKNOWN_ALBUM: &str =
    "I couldn't match this album to a sketch set. Reply to a sketch in the latest set.";

pub(crate) fn queue_sketch_set(
    tx: &Transaction<'_>,
    batch: &str,
    surface: &str,
    revision: u32,
    now: &str,
) -> Result<(), DatabaseError> {
    let mut statement =
        tx.prepare("SELECT chat_id, user_id, linked_at FROM telegram_sketch_owners")?;
    let owners = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (chat, owner, linked_at) in owners {
        let outbox = queue_text(tx, chat, "", now)?;
        tx.execute(
            "INSERT INTO telegram_sketch_albums
             (chat_id,owner_id,linked_at,batch_id,surface_id,revision,pending_outbox_id)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
            params![chat, owner, linked_at, batch, surface, revision, outbox],
        )?;
    }
    Ok(())
}

pub(super) fn album_form(
    chat_id: i64,
    items: Vec<TelegramSketch>,
) -> Result<Form, TelegramHttpError> {
    // Telegram only accepts a uniform document album. Send the original PNGs
    // as documents if any one sketch exceeds its photo size or shape limits.
    let photos = items.iter().all(|i| {
        i.png.len() <= 10_000_000
            && i.width.saturating_add(i.height) <= 10_000
            && i.width.max(i.height) <= i.width.min(i.height).saturating_mul(20)
    });
    let kind = if photos { "photo" } else { "document" };
    let mut media = Vec::new();
    let mut form = Form::new().text("chat_id", chat_id.to_string());
    for (index, item) in items.into_iter().enumerate() {
        let name = format!("sketch{}", index + 1);
        media
            .push(json!({"type":kind, "media":format!("attach://{name}"), "caption":item.caption}));
        let part = Part::bytes(item.png)
            .file_name(format!("{name}.png"))
            .mime_str("image/png")
            .map_err(|_| TelegramHttpError::InvalidResponse)?;
        form = form.part(name, part);
    }
    Ok(form.text("media", Value::Array(media).to_string()))
}

fn album_message_ids(result: Value, chat: i64) -> Result<Value, TelegramHttpError> {
    let messages = result
        .as_array()
        .filter(|v| v.len() == 3)
        .ok_or(TelegramHttpError::InvalidResponse)?;
    let mut ids = Vec::new();
    for message in messages {
        let id = message["message_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(TelegramHttpError::InvalidResponse)?;
        if message["chat"]["id"] != chat
            || message["chat"]["type"] != "private"
            || ids.contains(&id)
        {
            return Err(TelegramHttpError::InvalidResponse);
        }
        ids.push(id);
    }
    Ok(json!(ids))
}

struct AlbumFile {
    position: u16,
    project: String,
    set: String,
    title: String,
    path: String,
    size: u64,
    sha: String,
    width: u32,
    height: u32,
}

impl AlbumFile {
    fn load(self) -> Result<TelegramSketch, ProtocolError> {
        let project = self.project.chars().take(120).collect::<String>();
        Ok(TelegramSketch {
            caption: format!(
                "{}/3 · {}\n{project} · {}\n{HOW_TO_CHOOSE}",
                self.position, self.title, self.set
            ),
            png: verified_file(&self.path, self.size, &self.sha)?,
            width: self.width,
            height: self.height,
        })
    }
}

struct Album {
    repository: String,
    batch: String,
    surface: String,
    revision: u32,
    last_reply: Option<i64>,
    actor: Option<String>,
}

impl Album {
    fn for_reply(
        tx: &Transaction<'_>,
        chat: i64,
        reply: i64,
    ) -> Result<Option<Self>, DatabaseError> {
        let album = tx
            .query_row(
                "SELECT b.repository_id,a.batch_id,a.surface_id,a.revision,a.last_reply_update_id,
                    (SELECT email FROM telegram_sketch_owners o
                     WHERE o.chat_id=a.chat_id AND o.user_id=a.owner_id
                       AND o.linked_at=a.linked_at FOR SHARE)
             FROM telegram_sketch_albums a JOIN sketch_batches b ON b.batch_id=a.batch_id
             WHERE a.chat_id=$1 AND a.message_ids @> jsonb_build_array($2::bigint)
             FOR UPDATE OF a",
                params![chat, reply],
                |r| {
                    Ok(Self {
                        repository: r.get(0)?,
                        batch: r.get(1)?,
                        surface: r.get(2)?,
                        revision: r.get(3)?,
                        last_reply: r.get(4)?,
                        actor: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(album)
    }

    fn select(
        &self,
        tx: &Transaction<'_>,
        selected: &[u16],
        actor: &str,
        now: &str,
    ) -> Result<String, DatabaseError> {
        let mut statement = tx.prepare(
            "SELECT display_order,sketch_id FROM sketches WHERE batch_id=$1
             AND repository_id=$2 AND surface_id=$3 AND legacy=0 ORDER BY display_order",
        )?;
        let options = statement
            .query_map(params![self.batch, self.repository, self.surface], |r| {
                Ok((r.get::<_, u16>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let ids = options
            .into_iter()
            .filter(|(pos, _)| selected.contains(pos))
            .map(|(_, id)| id)
            .collect::<Vec<_>>();
        if ids.len() != selected.len() {
            return Err(telegram_unavailable("The sketch set is unavailable.").into());
        }
        let positions = selected
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let request = SketchActivate {
            repository_id: self.repository.clone(),
            surface_id: self.surface.clone(),
            sketch_ids: ids,
            expected_revision: self.revision,
            action: SketchActivationAction::Select,
            rationale: format!("Selected in Telegram by displayed position ({positions})."),
        };
        SketchService::activate_in_transaction(tx, &request, actor, now)?;
        Ok(format!("Saved your sketch selection ({positions})."))
    }
}

impl TelegramService {
    fn album_files(&self, outbox: i64, chat: i64) -> Result<Vec<AlbumFile>, ProtocolError> {
        self.inner
            .database
            .read(|db| {
                let mut statement = db.prepare(
                    "SELECT s.display_order,r.display_name,b.sketch_set,s.title,s.file_path,
                        s.byte_size,s.sha256,s.width,s.height
                 FROM telegram_sketch_albums a
                 JOIN sketch_batches b ON b.batch_id=a.batch_id
                 JOIN repositories r ON r.repository_id=b.repository_id
                 JOIN sketches s ON s.batch_id=b.batch_id AND s.repository_id=b.repository_id
                   AND s.surface_id=a.surface_id AND s.legacy=0
                 WHERE a.pending_outbox_id=$1 AND a.chat_id=$2 ORDER BY s.display_order",
                )?;
                let files = statement.query_map(params![outbox, chat], |r| {
                    Ok(AlbumFile {
                        position: r.get(0)?,
                        project: r.get(1)?,
                        set: r.get(2)?,
                        title: r.get(3)?,
                        path: r.get(4)?,
                        size: r.get(5)?,
                        sha: r.get(6)?,
                        width: r.get(7)?,
                        height: r.get(8)?,
                    })
                })?;
                Ok(files.collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(database_error)
    }

    // Recheck the exact account and current grants after reading the files
    // and on every retry. Reserve the row for this upload so overlapping
    // delivery calls cannot both send the same album.
    fn claim_album(
        &self,
        outbox: i64,
        chat: i64,
        timeout: StdDuration,
    ) -> Result<bool, ProtocolError> {
        let now = self.inner.clock.now_utc();
        let retry_after = timestamp(now + Duration::seconds(timeout.as_secs() as i64 + 5))?;
        let now = timestamp(now)?;
        self.inner
            .database
            .transaction(|tx| {
                let allowed: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM telegram_sketch_albums a
                 JOIN telegram_sketch_owners o ON o.chat_id=a.chat_id AND o.user_id=a.owner_id
                   AND o.linked_at=a.linked_at
                 WHERE a.pending_outbox_id=$1 AND a.chat_id=$2)",
                    params![outbox, chat],
                    |r| r.get(0),
                )?;
                if !allowed {
                    tx.execute("DELETE FROM telegram_outbox WHERE message_id=$1", [outbox])?;
                    return Ok(false);
                }
                Ok(tx.execute(
                    "UPDATE telegram_outbox SET next_attempt_at=$1
                 WHERE message_id=$2 AND next_attempt_at<=$3",
                    params![retry_after, outbox, now],
                )? == 1)
            })
            .map_err(database_error)
    }

    pub(super) async fn send_sketch_album(
        &self,
        row: &OutboxRow,
        http: &dyn TelegramHttp,
        timeout: StdDuration,
        direct: bool,
    ) -> Result<Option<Result<Value, TelegramHttpError>>, ProtocolError> {
        let (outbox, chat) = (row.message_id, row.chat_id);
        let items = self
            .blocking(direct, move |service| {
                let mut items = Vec::new();
                for file in service.album_files(outbox, chat)? {
                    if usize::from(file.position) != items.len() + 1 {
                        break;
                    }
                    let Ok(item) = file.load() else { break };
                    items.push(item);
                }
                Ok(service.claim_album(outbox, chat, timeout)?.then_some(items))
            })
            .await?;
        let Some(items) = items else { return Ok(None) };
        if items.len() != 3 {
            return Ok(Some(Err(TelegramHttpError::InvalidResponse)));
        }
        Ok(Some(
            http.send_media_group(chat, items, timeout)
                .await
                .and_then(|sent| album_message_ids(sent, chat)),
        ))
    }

    /// Consume every reply to a known album, including stale and invalid
    /// choices. None of these messages are instructions for a CLI or hub room.
    pub(super) fn sketch_reply(
        &self,
        message: &TelegramAgentMessage,
    ) -> Result<bool, ProtocolError> {
        let Some(reply) = message.reply_to_message_id else {
            return Ok(false);
        };
        if message.chat_type != "private" || message.sender_id != Some(message.chat_id) {
            return Ok(false);
        }
        let chat = message.chat_id;
        let now = timestamp(self.inner.clock.now_utc())?;
        let selected = message.text.as_deref().and_then(selection);
        let mut activation = None;
        let handle = |tx: &Transaction<'_>| -> Result<bool, DatabaseError> {
            let Some(album) = Album::for_reply(tx, chat, reply)? else {
                // A reply may race persistence of a successful upload, or may
                // refer to an album sent before unlinking. Never pass an
                // unbound album choice to the privileged agent as a command.
                if message
                    .raw
                    .pointer("/reply_to_message/media_group_id")
                    .is_some()
                    && selected.is_some()
                {
                    queue_text(tx, chat, UNKNOWN_ALBUM, &now)?;
                    return Ok(true);
                }
                return Ok(false);
            };
            let Some(actor) = album.actor.as_deref() else {
                return Ok(true);
            };
            if album.last_reply.is_some_and(|id| id >= message.update_id) {
                return Ok(true);
            }
            let response = match selected {
                Some(positions) => match album.select(tx, &positions, actor, &now) {
                    Ok(response) => {
                        activation = Some(OwnedEvent::Other(OtherOwnedEvent {
                            review: None,
                            kind: "sketch.activation.changed".to_owned(),
                            repository_id: Some(album.repository),
                            deployment_id: None,
                            subject_kind: "sketch_surface".to_owned(),
                            subject_id: album.surface,
                        }));
                        response
                    }
                    Err(DatabaseError::Domain(error))
                        if error.code == ErrorCode::ConfigurationConflict =>
                    {
                        STALE_CHOICE.to_owned()
                    }
                    Err(error) => return Err(error),
                },
                None => HOW_TO_CHOOSE.to_owned(),
            };
            tx.execute(
                "UPDATE telegram_sketch_albums SET last_reply_update_id=$1
                 WHERE chat_id=$2 AND batch_id=$3",
                params![message.update_id, chat, album.batch],
            )?;
            queue_text(tx, chat, &response, &now)?;
            Ok(true)
        };
        let handled = self
            .inner
            .database
            .transaction(handle)
            .map_err(database_error)?;
        if handled {
            self.inner.delivery_wake.notify_one();
        }
        // As in the Console, publish to live subscribers after commit. The
        // repository agent's notification was persisted with the selection.
        if let (Some(events), Some(event)) = (&self.sketch_events, activation) {
            let _ = events.publish(NewEvent {
                occurred_at: now,
                event,
                dedupe_key: None,
            });
        }
        Ok(handled)
    }
}

fn selection(text: &str) -> Option<Vec<u16>> {
    let mut positions = Vec::new();
    for part in text.split(',') {
        let position = match part.trim() {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => return None,
        };
        if positions.contains(&position) {
            return None;
        }
        positions.push(position);
    }
    positions.sort_unstable();
    Some(positions)
}
