//! The installation agent has its own unread diagnostics. Each subscriber
//! gets a separate, time-bounded fallback in the outbox.
use super::*;
use crate::database::params;
use sha2::{Digest, Sha256};

const GROUP_SECONDS: i64 = 45;
const REVIEW_SECONDS: i64 = 120;

impl From<crate::test_lifecycle::TestLifecycleEvent> for TelegramEvent {
    fn from(event: crate::test_lifecycle::TestLifecycleEvent) -> Self {
        Self::new(event.kind)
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
    can_quiet: bool,
}

impl Facts {
    fn append(&mut self, event: &TelegramEvent) {
        self.count = self.count.saturating_add(1);
        if event.kind == "test.finished" {
            if self.count > 1 {
                let checks = match (self.can_quiet, field(event, "tier")) {
                    (false, "release") => "release checks",
                    (false, "pre-merge") => "pre-merge checks",
                    _ => "test runs",
                };
                self.event = format!("{} {checks} did not finish successfully.", self.count);
            }
            if self.runs.len() == 12 {
                self.runs.remove(0);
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
            run["cleanup_failed"] = json!(cleanup_failed(event));
            self.runs.push(run);
        }
    }

    fn headline(&self) -> String {
        let project = self
            .project
            .as_ref()
            .map(|s| format!("{s}\n"))
            .unwrap_or_default();
        if self.count == 1 {
            return format!("{project}{}", self.event);
        }
        let mut names = Vec::new();
        for run in self.runs.iter().rev() {
            if let Some(name) = run["test"].as_str()
                && !names.contains(&name)
            {
                names.push(name);
                if names.len() == 3 {
                    break;
                }
            }
        }
        let examples = if names.is_empty() {
            String::new()
        } else {
            format!(" ({})", names.join(", "))
        };
        format!("{project}{}{examples}.", self.event.trim_end_matches('.'))
    }

    fn fallback(&self, kind: &str) -> String {
        let title = self.headline();
        let action = match kind {
            "test.cleanup_failed" => "Check for remaining resources before running again.",
            "test.finished" if self.runs.iter().any(|r| r["cleanup_failed"] == true) => {
                "Check for remaining resources before running again."
            }
            "test.finished" => "Open Tests to review the latest results.",
            "deployment.failed" | "component.failed" => "Review the deployment in the Console.",
            "alert.opened" | "container.unmanaged_seen" | "container.orphaned_seen" => {
                "Open Health to check the affected resource."
            }
            "bug.opened" | "bug.closed" => "See Bugs for details.",
            "user.invited" | "user.removed" | "grant.set" | "grant.removed" => {
                "Check Administration for details."
            }
            _ => return title,
        };
        format!("{title}\n{action}")
    }

    fn read(data: &str) -> Result<Self, DatabaseError> {
        serde_json::from_str(data)
            .map_err(|_| DatabaseError::Domain(telegram_unavailable("Invalid alert metadata.")))
    }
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
          AND NOT claimed AND ready_at>$2 ORDER BY notification_id DESC LIMIT 1 FOR UPDATE",
            params![key, now],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((id, data)) = batch else {
        return Ok(false);
    };
    let mut facts = Facts::read(&data)?;
    facts.append(event);
    tx.execute(
        "UPDATE agent_runtime_notifications SET body=$1 WHERE notification_id=$2",
        params![json!(facts).to_string(), id],
    )?;
    tx.execute(
        "UPDATE telegram_outbox SET text=$1 WHERE notification_id=$2",
        params![facts.fallback(&event.kind), id],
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
        let now_value = self.inner.clock.now_utc();
        let now = timestamp(now_value)?;
        let group = group_tests(event);
        // A selected test or retry can inherit the default release tier, but
        // neither is a complete release check. Send at least one report for
        // each group of complete release or pre-merge failures.
        let can_quiet = group
            && (field(event, "tier") == "development"
                || matches!(field(event, "proof"), "selected" | "retry"));
        let ready = now_value + Duration::seconds(if group { GROUP_SECONDS } else { 0 });
        let ready_at = timestamp(ready)?;
        let deadline = timestamp(ready + Duration::seconds(REVIEW_SECONDS))?;
        let (count, review) = self.inner.database.transaction(|tx| {
            let mut statement = tx.prepare(
                "SELECT chat_id,jsonb_agg(binding ORDER BY scope)::text FROM telegram_notification_subscribers
                 WHERE jsonb_exists($1::jsonb,scope) GROUP BY chat_id ORDER BY chat_id")?;
            let audience = statement
                .query_map([json!(routed.scopes).to_string()], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let count = audience.len() as u32;
            let review = review_enabled(tx, &event.kind)?;
            if count == 0 && !review {
                return Ok((0, false));
            }
            let repo = field(event, "repository_id");
            let key = group.then(|| {
                let key = json!([repo, field(event, "worktree_id"), field(event, "tier"), can_quiet, review, audience]);
                upper_hex(&Sha256::digest(key.to_string().as_bytes()))
            });
            if let Some(key) = &key && append_batch(tx, key, &now, event)? {
                return Ok((count, review));
            }
            let project = tx.query_row(
                "SELECT display_name FROM repositories WHERE repository_id=$1",
                [repo], |r| r.get::<_, String>(0),
            ).optional()?.and_then(|s| label(&s).map(str::to_owned));
            let mut facts = Facts {project, event: text, count: 0, runs: Vec::new(), can_quiet};
            facts.append(event);
            let mut fallback = facts.fallback(&event.kind);
            if let Some(link) = release_destination(event) {
                fallback.push('\n');
                fallback.push_str(&link);
            }
            let id = tx.query_row("INSERT INTO agent_runtime_notifications(kind,body,ready_at,ask_agent,batch_key)
                VALUES($1,$2,$3,$4,$5) RETURNING notification_id",
                params![event.kind, json!(facts).to_string(), ready_at, review, key], |r| r.get::<_, i64>(0))?;
            let due = if review { &deadline } else { &ready_at };
            for (chat, bindings) in audience {
                let outbox = queue_text(tx, chat, &fallback, &now)?;
                tx.execute("UPDATE telegram_outbox SET notification_id=$1,next_attempt_at=$2,subscriber_bindings=$3::jsonb
                    WHERE message_id=$4", params![id, due, bindings, outbox])?;
            }
            Ok((count, review))
        }).map_err(database_error)?;
        if review {
            self.inner.agent_wake.notify_one();
        }
        if count > 0 {
            self.inner.delivery_wake.notify_one();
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
        let now = timestamp(self.inner.clock.now_utc())?;
        let key = format!("notification-{id}");
        let decision = answer.and_then(Decision::read);
        self.inner.database.transaction(|tx| {
            let item = tx.query_row(
                "SELECT kind,body FROM agent_runtime_notifications
                  WHERE notification_id=$1 AND claimed FOR UPDATE", [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            ).optional()?;
            let eligible = match &item {
                Some((kind, _)) => review_enabled(tx, kind)?,
                None => false,
            };
            let failure = (eligible && decision.is_none())
                .then_some("The notification review did not finish. Used the recorded event.");
            let status = if failure.is_none() {"waiting"} else {"failed"};
            let active = tx.execute("UPDATE agent_runtime_session SET provider_session_id=COALESCE($1,provider_session_id),
                status=$2,active_request_id=NULL,last_error=$3,updated_at=$4
                WHERE singleton=1 AND active_request_id=$5",
                params![session, status, failure, now, key])?;
            // A delayed answer cannot send a second notification after timeout.
            let Some((kind, body)) = item.filter(|_| active == 1) else {return Ok(())};
            resolve_diagnostic(tx, &now, id, &kind, &body, decision.filter(|_| eligible))
        }).map_err(database_error)?;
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
                WHERE message_id=$2 AND next_attempt_at<=$3 AND notification_id IS NULL",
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
    let kind = tx
        .query_row(
            &format!(
                "SELECT n.kind FROM agent_runtime_notifications n
                WHERE {UNREAD} AND (n.ready_at<=$1 OR n.batch_key IS NOT NULL)
                    AND n.notification_id=$2 AND n.body=$3 FOR UPDATE OF n"
            ),
            params![now, id, expected_body],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(kind) = kind else { return Ok(false) };
    resolve_diagnostic(tx, now, id, &kind, expected_body, Some(decision))?;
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
    kind: &str,
    body: &str,
    decision: Option<Decision>,
) -> Result<(), DatabaseError> {
    let facts = Facts::read(body)?;
    // Only the original copies still inside their review window can be
    // edited. A late read cannot retract a due alert or create another.
    match decision {
        Some(Decision::Quiet {}) if facts.can_quiet => {
            tx.execute(
                "DELETE FROM telegram_outbox WHERE notification_id=$1 AND next_attempt_at>$2",
                params![id, now],
            )?;
        }
        Some(Decision::Notify { summary, next_step }) => {
            // Release links remain in the subscriber's copy only.
            let headline = (kind != "release.delivered").then(|| facts.headline());
            let addition = format!("\n{summary}\n{next_step}");
            tx.execute(
                "UPDATE telegram_outbox SET text=COALESCE($4,text)||$1,next_attempt_at=$2
                    WHERE notification_id=$3 AND next_attempt_at>$2",
                params![addition, now, id, headline],
            )?;
        }
        _ => {
            tx.execute(
                "UPDATE telegram_outbox SET next_attempt_at=$1 WHERE notification_id=$2 AND next_attempt_at>$1",
                params![now, id],
            )?;
        }
    }
    // The FK releases the remaining subscriber copies, still protected by
    // the original per-recipient bindings on every delivery attempt.
    tx.execute(
        "DELETE FROM agent_runtime_notifications WHERE notification_id=$1",
        [id],
    )?;
    Ok(())
}

// The deadline releases existing subscriber copies. It is not a read
// receipt from the installation agent, which may still be busy.
pub(super) fn release_fallbacks(tx: &Transaction<'_>, now: &str) -> Result<(), DatabaseError> {
    tx.execute(
        "UPDATE telegram_outbox SET notification_id=NULL
          WHERE notification_id IS NOT NULL AND next_attempt_at<=$1",
        [now],
    )?;
    tx.execute(
        "DELETE FROM agent_runtime_notifications n WHERE NOT n.ask_agent
           AND NOT EXISTS (SELECT 1 FROM telegram_outbox WHERE notification_id=n.notification_id)",
        [],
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
