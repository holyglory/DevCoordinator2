//! Coordinator events are delivered to the installation agent for a decision.
//! Telegram subscriber messages are created only after that agent explicitly
//! chooses to notify.
use super::*;
use crate::database::params;
use sha2::{Digest, Sha256};

const GROUP_SECONDS: i64 = 45;
const MAX_GROUP_RUNS: usize = 12;

impl From<crate::test_lifecycle::TestLifecycleEvent> for TelegramEvent {
    fn from(event: crate::test_lifecycle::TestLifecycleEvent) -> Self {
        Self {
            reply_origin: event.reply_origin,
            database_incidents: event.database_incidents,
            ..Self::new(event.kind)
        }
        .with("requester", event.requester)
        .with(
            "remote_checks",
            Value::Array(
                event
                    .remote_checks
                    .iter()
                    .filter_map(|(check, host, role)| {
                        Some(json!({"check":label(check)?,"logical_host":host,"role":role}))
                    })
                    .collect(),
            ),
        )
        .with("run_id", event.run_id)
        .with("test", event.test)
        .with("status", json!(event.status))
        .with("exit_code", event.exit_code)
        .with("repository_id", event.repository_id)
        .with("worktree_id", event.worktree_id)
        .with("duration_seconds", event.duration_seconds)
        .with("tier", json!(event.requested_tier))
        .with("proof", json!(event.proof))
        .with("cleanup_failed", event.cleanup_failed)
        .with("termination", json!(event.termination_reason))
        .with("client", event.client)
    }
}

fn field<'a>(event: &'a TelegramEvent, name: &str) -> &'a str {
    event
        .fields
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn label(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= 120
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || " ._()-".contains(c)))
    .then_some(value)
}

fn cleanup_failed(event: &TelegramEvent) -> bool {
    event.fields.get("cleanup_failed") == Some(&Value::Bool(true))
}

// Free-form event messages, logs, emails, credentials and call arguments
// are deliberately absent. Use the same verified facts with or without AI.
pub fn route_event(event: &TelegramEvent) -> RoutedTelegramEvent {
    let mut scopes = Vec::new();
    for (kind, key) in [
        ("deployment", "deployment_id"),
        ("repository", "repository_id"),
    ] {
        let id = field(event, key);
        if !id.is_empty() {
            scopes.push(format!("{kind}:{id}"));
        }
    }
    let name = label(field(event, "name")).unwrap_or("the deployment");
    let text = match event.kind.as_str() {
        "deployment.applied" => format!("Updated {name}."),
        "deployment.failed" => format!("Could not deploy {name}."),
        "deployment.rolled_back" => format!("Rolled back {name} to the previous version."),
        "deployment.stop" => format!("Stopped {name}."),
        "deployment.start" => format!("Started {name}."),
        "deployment.restart" => format!("Restarted {name}."),
        "deployment.removed" if event.fields.get("data_deleted") == Some(&Value::Bool(true)) => {
            format!("Removed {name} and its data.")
        }
        "deployment.removed" => format!("Removed {name}."),
        "deployment.domain_changed" => format!("Updated the domain for {name}."),
        "component.failed" => format!("A component of {name} failed."),
        "preview.expired" => format!("The preview of {name} expired and stopped."),
        "release.requested" => {
            scopes.insert(0, SCOPE_SERVER.into());
            format!("A preview of {name} was requested.")
        }
        "release.delivered" => {
            scopes.insert(0, SCOPE_SERVER.into());
            let preview = if event.fields.get("dirty") == Some(&Value::Bool(true)) {
                "work-in-progress preview"
            } else {
                "preview"
            };
            format!("The {preview} of {name} is available.")
        }
        "test.cleanup_failed" | "test.finished"
            if cleanup_failed(event) || event.kind == "test.cleanup_failed" =>
        {
            "Test cleanup did not finish.".to_owned()
        }
        "test.finished"
            if matches!(
                field(event, "status"),
                "failed" | "timed-out" | "superseded" | "interrupted"
            ) =>
        {
            let test = label(field(event, "test")).unwrap_or("the check");
            let result = match (field(event, "termination"), field(event, "status")) {
                ("memory_pressure", _) => "stopped because the server ran low on memory",
                ("storage_exhausted", _) => "stopped because the server ran out of storage",
                (_, "timed-out") => "ran out of time",
                (_, "superseded") => "was replaced by another run",
                (_, "interrupted") => "was interrupted",
                _ => "did not pass",
            };
            let stage = match (field(event, "proof"), field(event, "tier")) {
                ("selected", _) => "Focused check",
                ("retry", _) => "Retried check",
                (_, "release") => "Release check",
                (_, "pre-merge") => "Pre-merge check",
                (_, "development") => "Development check",
                _ => "Check",
            };
            format!("{stage} “{test}” {result}.")
        }
        "alert.opened" | "alert.recovered" => {
            let subject = field(event, "subject_id");
            let component = (field(event, "subject_kind") == "component")
                .then(|| subject.split_once('/'))
                .flatten();
            scopes = vec![
                component.map_or_else(|| SCOPE_SERVER.into(), |(id, _)| format!("deployment:{id}")),
            ];
            let what = match field(event, "alert_kind") {
                "host_cpu" => "Sustained high CPU use",
                "host_memory" => "Less than 10% of server memory available",
                "host_disk" => "Less than 10% free space on the system disk",
                "test_scratch" => "Temporary test files above 10 GiB",
                "component_unhealthy" => "Unhealthy deployment component",
                "crash_loop" => "Repeated component restarts",
                _ => "Server health warning",
            };
            let target = component
                .and_then(|(_, part)| label(part))
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            if event.kind == "alert.recovered" {
                format!("Resolved — {what}{target}.")
            } else {
                format!("{what}{target}.")
            }
        }
        "container.unmanaged_seen" | "container.orphaned_seen" => {
            scopes = vec![SCOPE_SERVER.into()];
            "A container has no active owner.".into()
        }
        "coordinator.started" => {
            scopes = vec![SCOPE_SERVER.into()];
            "DevCoordinator2 started.".into()
        }
        "bug.opened" | "bug.closed" => {
            scopes.insert(0, SCOPE_SERVER.into());
            if event.kind == "bug.opened" {
                "A new bug was reported.".into()
            } else {
                "A bug was closed.".into()
            }
        }
        "user.invited" | "user.removed" | "grant.set" | "grant.removed" => {
            scopes = vec![SCOPE_SERVER.into()];
            let what = match event.kind.as_str() {
                "user.invited" => "A user was invited",
                "user.removed" => "A user was removed",
                "grant.set" => "Deployment access changed",
                _ => "Deployment access was removed",
            };
            format!("{what}.")
        }
        _ => {
            return RoutedTelegramEvent {
                scopes: vec![],
                text: None,
            };
        }
    };
    RoutedTelegramEvent {
        scopes,
        text: Some(text),
    }
}

// Release links are for subscribers only. Never include a URL or access
// parameter in the provider request.
fn release_destination(event: &TelegramEvent) -> Option<String> {
    if event.kind != "release.delivered" {
        return None;
    }
    if let Ok(url) = reqwest::Url::parse(field(event, "url"))
        && matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= 1024
    {
        return Some(url.to_string());
    }
    event
        .fields
        .get("port")?
        .as_u64()
        .map(|port| format!("Server port {port}"))
}

#[derive(Deserialize, Serialize)]
struct Facts {
    project: Option<String>,
    event: String,
    count: u32,
    runs: Vec<Value>,
    #[serde(default, alias = "can_quiet")]
    selected_check: bool,
    #[serde(default)]
    subscriber_count: u32,
    #[serde(default)]
    context: Value,
}

impl Facts {
    fn append(&mut self, event: &TelegramEvent) {
        self.count = self.count.saturating_add(1);
        if event.kind == "test.finished" {
            if self.count > 1 {
                let checks = match (self.selected_check, field(event, "tier")) {
                    (false, "release") => "release checks",
                    (false, "pre-merge") => "pre-merge checks",
                    _ => "test runs",
                };
                self.event = format!("{} {checks} did not finish successfully.", self.count);
            }
            let mut run = json!({});
            for key in [
                "test",
                "run_id",
                "tier",
                "proof",
                "status",
                "client",
                "termination",
            ] {
                if let Some(value) = label(field(event, key)) {
                    run[key] = json!(value);
                }
            }
            for key in ["exit_code", "duration_seconds"] {
                if let Some(value) = event.fields.get(key).filter(|v| v.is_number()) {
                    run[key] = value.clone();
                }
            }
            if let Some(checks) = event
                .fields
                .get("remote_checks")
                .and_then(Value::as_array)
                .filter(|v| !v.is_empty())
            {
                run["remote_checks"] = json!(checks);
            }
            run["cleanup_failed"] = json!(cleanup_failed(event));
            if !event.database_incidents.is_empty() {
                run["database_incidents"] = json!(event.database_incidents);
            }
            self.runs.push(run);
        }
    }

    fn read(data: &str) -> Result<Self, DatabaseError> {
        serde_json::from_str(data)
            .map_err(|_| DatabaseError::Domain(telegram_unavailable("Invalid alert metadata.")))
    }
}

/// Create subscriber outbox rows only after the agent explicitly chose notify.
/// The audience is stored as opaque database bindings and never enters Facts or
/// the provider prompt.
fn queue_approved_notification(
    tx: &Transaction<'_>,
    id: i64,
    destination: Option<&str>,
    summary: &str,
    next_step: &str,
    now: &str,
) -> Result<u32, DatabaseError> {
    let rows = tx.query_row(
        "SELECT audience FROM agent_runtime_notifications WHERE notification_id=$1 FOR UPDATE",
        [id],
        |row| row.get::<_, Value>(0),
    )?;
    let audience = rows.as_array().cloned().unwrap_or_default();
    let mut text = format!("{}\n{}", summary.trim(), next_step.trim());
    if let Some(link) = destination.filter(|s| !s.is_empty()) {
        text.push('\n');
        text.push_str(link);
    }
    let mut count = 0u32;
    for recipient in audience {
        let Some(chat) = recipient.get("chat_id").and_then(Value::as_i64) else {
            continue;
        };
        let bindings = recipient
            .get("bindings")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let outbox = super::queue_text(tx, chat, &text, now)?;
        tx.execute(
            "UPDATE telegram_outbox SET notification_id=$1,agent_approved=true,subscriber_bindings=$2::jsonb WHERE message_id=$3",
            params![id, bindings.to_string(), outbox],
        )?;
        tx.execute("INSERT INTO telegram_codex_routes(history_id,owner_uid,thread_id)
               SELECT h.history_id,n.origin_uid,n.origin_thread FROM telegram_history h
               JOIN agent_runtime_notifications n ON n.notification_id=$1
               WHERE h.outbox_id=$2 AND h.owner_chat=h.chat_id AND n.origin_thread IS NOT NULL AND n.origin_uid IS NOT NULL",
               params![id,outbox])?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn group_tests(event: &TelegramEvent) -> bool {
    event.kind == "test.finished"
        && matches!(
            field(event, "tier"),
            "development" | "pre-merge" | "release"
        )
        && !cleanup_failed(event)
        && matches!(
            field(event, "status"),
            "failed" | "timed-out" | "superseded"
        )
        && !matches!(
            field(event, "termination"),
            "memory_pressure" | "storage_exhausted"
        )
}

fn review_enabled(tx: &Transaction<'_>, kind: &str) -> Result<bool, DatabaseError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_runtime_settings WHERE enabled AND NOT jsonb_exists(event_filters,$1))
            AND EXISTS(SELECT 1 FROM telegram_sketch_owners)",
        [kind], |r| r.get(0),
    )?)
}

fn append_batch(
    tx: &Transaction<'_>,
    key: &str,
    now: &str,
    event: &TelegramEvent,
) -> Result<bool, DatabaseError> {
    // Two terminal events from different workers can arrive at once.
    tx.query_row(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        [key],
        |_| Ok(()),
    )?;
    let batch = tx
        .query_row(
            "SELECT notification_id,body FROM agent_runtime_notifications WHERE batch_key=$1
          AND NOT claimed AND review_attempts=0 AND ready_at>$2 ORDER BY notification_id DESC LIMIT 1 FOR UPDATE",
            params![key, now],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((id, data)) = batch else {
        return Ok(false);
    };
    let mut facts = Facts::read(&data)?;
    // Keep every run and its server incidents available for review. Once a
    // group is full, enqueue the next group under the same advisory lock.
    if facts.runs.len() >= MAX_GROUP_RUNS {
        return Ok(false);
    }
    facts.append(event);
    tx.execute(
        "UPDATE agent_runtime_notifications SET body=$1 WHERE notification_id=$2",
        params![json!(facts).to_string(), id],
    )?;
    Ok(true)
}

impl TelegramService {
    pub fn enqueue_event(&self, event: &TelegramEvent) -> Result<u32, ProtocolError> {
        if !self.configured() {
            return Ok(0);
        }
        let routed = route_event(event);
        let Some(text) = routed.text else {
            return Ok(0);
        };
        self.enqueue_review(
            event,
            routed.scopes,
            text,
            self.context_for_event(event)?,
            &[],
        )
    }

    pub(super) fn enqueue_review(
        &self,
        event: &TelegramEvent,
        scopes: Vec<String>,
        text: String,
        mut context: Value,
        entries: &[crate::test_admission::installer::Entry],
    ) -> Result<u32, ProtocolError> {
        let now_value = self.inner.clock.now_utc();
        let now = timestamp(now_value)?;
        let group = group_tests(event);
        let selected_check = group
            && (field(event, "tier") == "development"
                || matches!(field(event, "proof"), "selected" | "retry"));
        let ready = now_value + Duration::seconds(if group { GROUP_SECONDS } else { 0 });
        let ready_at = timestamp(ready)?;
        let destination = release_destination(event);
        let (count, review) = self.inner.database.transaction(|tx| {
            if !installer::advance(tx, &event.kind, entries, &mut context)? {
                return Ok((0,false));
            }
            let mut statement = tx.prepare(
                "SELECT chat_id,jsonb_agg(binding ORDER BY scope)::text FROM telegram_notification_subscribers
                 WHERE jsonb_exists($1::jsonb,scope) GROUP BY chat_id ORDER BY chat_id",
            )?;
            let recipients = statement
                .query_map([json!(scopes).to_string()], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let audience = recipients
                .iter()
                .map(|(chat, bindings)| {
                    json!({"chat_id": chat, "bindings": serde_json::from_str::<Value>(bindings).unwrap_or_else(|_| json!([]))})
                })
                .collect::<Vec<_>>();
            let count = audience.len() as u32;
            let review = review_enabled(tx, &event.kind)?;
            // A disabled or unlinked agent owns no notification delivery. Do
            // not leave subscriber outbox work behind for a later fallback.
            if !review {
                return Ok((0, false));
            }
            let repo = field(event, "repository_id");
            let key = group.then(|| {
                let key = json!([repo, field(event, "worktree_id"), field(event, "tier"), selected_check, audience, context,event.reply_origin]);
                upper_hex(&Sha256::digest(key.to_string().as_bytes()))
            });
            if let Some(key) = &key && append_batch(tx, key, &now, event)? {
                return Ok((count, review));
            }
            let project = tx
                .query_row(
                    "SELECT display_name FROM repositories WHERE repository_id=$1",
                    [repo],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|s| label(&s).map(str::to_owned));
            let mut facts = Facts {
                project,
                event: text,
                count: 0,
                runs: Vec::new(),
                selected_check,
                subscriber_count:count,
                context,
            };
            facts.append(event);
            tx.query_row(
                "INSERT INTO agent_runtime_notifications(kind,body,ready_at,ask_agent,claimed,batch_key,audience,destination,origin_uid,origin_thread)
                 VALUES($1,$2,$3,true,false,$4,$5,$6,$7,$8) RETURNING notification_id",
                params![
                    event.kind,
                    json!(facts).to_string(),
                    ready_at,
                    key,
                    json!(audience),
                    destination,
                    event.reply_origin.as_ref().map(|(uid,_)|*uid),
                    event.reply_origin.as_ref().map(|(_,thread)|thread),
                ],
                |r| r.get::<_, i64>(0),
            )?;
            Ok((count, review))
        }).map_err(database_error)?;
        if review {
            self.inner.agent_wake.notify_one();
        }
        Ok(count)
    }

    pub(crate) fn next_notification(&self) -> Result<Option<(i64, String, String)>, ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        self.inner.database.read(|db| {
            db.query_row(&format!("SELECT n.notification_id,n.kind,n.body FROM agent_runtime_notifications n
                WHERE {UNREAD} AND n.ready_at<=$1
                  AND EXISTS(SELECT 1 FROM agent_runtime_session WHERE singleton=1 AND active_request_id IS NULL)
                ORDER BY n.batch_key IS NOT NULL,n.notification_id LIMIT 1"),
                [now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(DatabaseError::from)
        }).map_err(database_error)
    }

    pub(crate) fn finish_notification(
        &self,
        id: i64,
        session: Option<&str>,
        answer: Option<&str>,
    ) -> Result<(), ProtocolError> {
        let now_value = self.inner.clock.now_utc();
        let now = timestamp(now_value)?;
        let key = format!("notification-{id}");
        let decision = answer.and_then(Decision::read);
        self.inner.database.transaction(|tx| {
            let item = tx.query_row(
                "SELECT kind,body,destination FROM agent_runtime_notifications
                  WHERE notification_id=$1 AND claimed FOR UPDATE", [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
            ).optional()?;
            // A revocation or a new filter during the turn supersedes a
            // previously authorized choice. Never send a stale decision.
            let eligible=match &item {Some((kind,_,_))=>review_enabled(tx,kind)?, None=>false};
            let decision=if eligible {decision}else{Some(Decision::Quiet{})};
            let active = tx.execute("UPDATE agent_runtime_session SET provider_session_id=COALESCE($1,provider_session_id),
                status=$2,active_request_id=NULL,last_error=$3,updated_at=$4
                WHERE singleton=1 AND active_request_id=$5",
                params![session, if decision.is_some() {"waiting"} else {"failed"},
                    decision.is_none().then_some("Telegram agent review was interrupted; it will be retried."), now, key])?;
            let Some((_, body, destination)) = item.filter(|_| active == 1) else {return Ok(())};
            if let Some(decision) = decision {
                resolve_diagnostic(tx, &now, id, destination.as_deref(), decision)?;
            } else {
                let attempts: i64 = tx.query_row(
                    "SELECT review_attempts FROM agent_runtime_notifications WHERE notification_id=$1", [id], |r| r.get(0))?;
                let next_attempts = attempts.saturating_add(1);
                // Retry a review with its prior attempt marked. A failed
                // review cannot authorize a send or absorb a new test batch.
                let delay = match next_attempts { 1 => 60, 2 => 300, _ => 1800 };
                let mut retry_body: Value = serde_json::from_str(&body)
                    .map_err(|_| DatabaseError::Domain(telegram_unavailable("Invalid alert metadata.")))?;
                retry_body["retry_review"] = json!(true);
                retry_body["review_attempts"] = json!(next_attempts);
                tx.execute(
                    "UPDATE agent_runtime_notifications SET claimed=false,review_attempts=$1,ready_at=$2,ask_agent=true,body=$3
                     WHERE notification_id=$4",
                    params![next_attempts, timestamp(now_value + Duration::seconds(delay))?, retry_body.to_string(), id],
                )?;
            }
            Ok(())
        }).map_err(database_error)?;
        self.inner.agent_wake.notify_one();
        self.inner.delivery_wake.notify_one();
        Ok(())
    }

    pub(super) fn claim_notification_delivery(
        &self,
        id: i64,
        timeout: StdDuration,
    ) -> Result<bool, ProtocolError> {
        let now = self.inner.clock.now_utc();
        let lease = timestamp(now + Duration::seconds(timeout.as_secs() as i64 + 5))?;
        let now = timestamp(now)?;
        self.inner.database.transaction(|tx| {
            let revoked = tx.execute(
                "DELETE FROM telegram_outbox o WHERE o.message_id=$1 AND o.subscriber_bindings IS NOT NULL
                  AND NOT EXISTS (SELECT 1 FROM telegram_notification_subscribers s
                   WHERE s.chat_id=o.chat_id AND o.subscriber_bindings @> jsonb_build_array(s.binding))", [id])?;
            if revoked > 0 {return Ok(false);}
            Ok(tx.execute("UPDATE telegram_outbox SET next_attempt_at=$1
                WHERE message_id=$2 AND next_attempt_at<=$3 AND notification_id IS NULL AND agent_approved",
                params![lease, id, now])? == 1)
        }).map_err(database_error)
    }
}

// Both paths apply current authorization and filters, even if they changed
// after enqueue. An individual subscriber does not authorize the agent.
const UNREAD: &str = "n.ask_agent AND NOT n.claimed
    AND EXISTS(SELECT 1 FROM agent_runtime_settings s WHERE s.singleton=1 AND s.enabled
               AND NOT jsonb_exists(s.event_filters,n.kind))
    AND EXISTS(SELECT 1 FROM telegram_sketch_owners)";

#[derive(Debug)]
pub(super) struct Diagnostic {
    pub(super) id: i64,
    pub(super) kind: String,
    pub(super) body: String,
}

// An active turn can inspect an open group immediately. Idle delivery
// waits for ready_at so that repeated tests trigger just one turn.
pub(super) fn pending_diagnostics(
    tx: &Transaction<'_>,
    now: &str,
    after: i64,
    limit: u32,
) -> Result<Vec<Diagnostic>, DatabaseError> {
    let mut statement = tx.prepare(&format!(
        "SELECT n.notification_id,n.kind,n.body FROM agent_runtime_notifications n
           WHERE {UNREAD} AND (n.ready_at<=$1 OR n.batch_key IS NOT NULL)
             AND n.notification_id>$2 ORDER BY n.notification_id LIMIT $3"
    ))?;
    Ok(statement
        .query_map(params![now, after, limit.min(101)], |row| {
            Ok(Diagnostic {
                id: row.get(0)?,
                kind: row.get(1)?,
                body: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?)
}

// The caller authenticates and locks the active turn. Lock the exact
// revision seen by the agent, so an appended test is never marked read.
pub(super) fn read_diagnostic(
    tx: &Transaction<'_>,
    now: &str,
    id: i64,
    expected_body: &str,
    answer: Option<&str>,
) -> Result<bool, DatabaseError> {
    let decision = match answer {
        Some(raw) => Decision::read(raw).ok_or_else(|| {
            DatabaseError::Domain(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "Provide a quiet decision or a notification with a short summary and next step.",
            ))
        })?,
        None => Decision::Quiet {},
    };
    let row = tx
        .query_row(
            &format!(
                "SELECT n.destination FROM agent_runtime_notifications n
                WHERE {UNREAD} AND (n.ready_at<=$1 OR n.batch_key IS NOT NULL)
                    AND n.notification_id=$2 AND n.body=$3 FOR UPDATE OF n"
            ),
            params![now, id, expected_body],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(destination) = row else {
        return Ok(false);
    };
    resolve_diagnostic(tx, now, id, destination.as_deref(), decision)?;
    tx.execute(
        "UPDATE agent_runtime_session SET event_cursor=GREATEST(event_cursor,$1),updated_at=$2
          WHERE singleton=1",
        params![id, now],
    )?;
    Ok(true)
}

fn resolve_diagnostic(
    tx: &Transaction<'_>,
    now: &str,
    id: i64,
    destination: Option<&str>,
    decision: Decision,
) -> Result<(), DatabaseError> {
    match decision {
        Decision::Quiet {} => {
            tx.execute("DELETE FROM telegram_outbox WHERE notification_id=$1", [id])?;
        }
        Decision::Notify { summary, next_step } => {
            queue_approved_notification(tx, id, destination, &summary, &next_step, now)?;
        }
    }
    // ON DELETE SET NULL releases explicitly approved copies to the delivery
    // loop. Each send rechecks the original recipient bindings.
    tx.execute(
        "DELETE FROM agent_runtime_notifications WHERE notification_id=$1",
        [id],
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
enum Decision {
    Quiet {},
    Notify { summary: String, next_step: String },
}

impl Decision {
    fn read(value: &str) -> Option<Self> {
        // A provider can explicitly end a turn without speaking.
        if value.trim() == "NO_REPLY" {
            return Some(Self::Quiet {});
        }
        let decision: Self = serde_json::from_str(value).ok()?;
        if let Self::Notify { summary, next_step } = &decision {
            for sentence in [summary, next_step] {
                if sentence.trim().is_empty()
                    || sentence.len() > 640
                    || sentence
                        .chars()
                        .any(|c| c.is_control() || "/\\@<>={}[]".contains(c))
                {
                    return None;
                }
            }
        }
        Some(decision)
    }
}
