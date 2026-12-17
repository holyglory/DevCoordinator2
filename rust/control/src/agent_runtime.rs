//! One serialized installation-owned agent conversation.
//!
//! The daemon owns the durable inbox and cursors. A provider CLI is launched
//! for one turn at a time under the configured same-owner account.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use devcoordinator2_api::ProtocolError;
use devcoordinator2_api::agent_hub;
use devcoordinator2_api::params::EventWait;
use devcoordinator2_api::persistent_agent::AgentStatus;
use devcoordinator2_api::results::EventWaitResult;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::watch;

use crate::agent_hub::AgentHubService;
use crate::events::{EventService, EventVisibility};
use crate::persistent_agent::{LaunchSpec, PersistentAgentService, SessionUpdate};
use crate::telegram::{TelegramAgentMessage, TelegramService};

const TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_PROVIDER_OUTPUT: usize = 8 * 1024 * 1024;
const MAX_REPLY_CHARS: usize = 4_000;
const MAX_PROMPT_CHARS: usize = 64_000;
const RETRY_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct AgentRuntime {
    state: PersistentAgentService,
    telegram: TelegramService,
    hub: AgentHubService,
    events: EventService,
    wake: Arc<Notify>,
}

impl AgentRuntime {
    pub fn new(
        state: PersistentAgentService,
        telegram: TelegramService,
        hub: AgentHubService,
        events: EventService,
    ) -> Self {
        let wake = telegram.agent_wake();
        Self {
            state,
            telegram,
            hub,
            events,
            wake,
        }
    }

    /// Run until the daemon task is dropped. One loop serializes all turns.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        if let Err(error) = self.hub.local_runtime_agent() {
            tracing::warn!(code=%error.code, "Telegram agent hub identity is unavailable");
        }
        loop {
            if *shutdown.borrow() {
                return;
            }
            match self.step().await {
                Ok(true) => continue,
                Ok(false) => {
                    tokio::select! {
                        _ = self.wake.notified() => {},
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                        changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { return; } },
                    }
                }
                Err(error) => {
                    let _ = self.state.update_session(SessionUpdate {
                        status: Some(AgentStatus::Failed),
                        last_error: Some(Some(bounded_error(&error.to_string()))),
                        ..SessionUpdate::default()
                    });
                    tracing::warn!(code=%error.code, "Telegram agent turn will retry");
                    tokio::select! {
                        _ = tokio::time::sleep(RETRY_DELAY) => {},
                        changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { return; } },
                    }
                }
            }
        }
    }

    async fn step(&self) -> Result<bool, ProtocolError> {
        let settings = self.state.settings()?;
        if !settings.enabled {
            let _ = self.state.update_session(SessionUpdate {
                status: Some(AgentStatus::Stopped),
                ..SessionUpdate::default()
            });
            return Ok(false);
        }
        let session = self.state.session()?;
        if let Some(message) = self.telegram.agent_messages(1)?.into_iter().next() {
            self.process_telegram_message(&settings, &session, message)
                .await?;
            return Ok(true);
        }
        let relay = self.hub.local_runtime_agent()?;
        let hub = self
            .hub
            .local_runtime_receive(&relay.agent_id, None, None, 1)?;
        if let Some(delivery) = hub.deliveries.into_iter().next() {
            return self.forward_hub_delivery(&settings, &relay.agent_id, delivery);
        }
        let subscription = self.events.subscribe(
            EventWait {
                cursor: (session.event_cursor != 0).then_some(session.event_cursor),
                filters: event_filters(&settings.event_filters),
                limit: 100,
            },
            EventVisibility::unrestricted(),
        )?;
        let notified = self.wake.notified();
        tokio::pin!(notified);
        tokio::select! {
            result = subscription.receive() => {
                self.process_events(&session, result?).await?;
                Ok(true)
            }
            _ = &mut notified => Ok(false),
            _ = tokio::time::sleep(Duration::from_secs(1)) => Ok(false),
        }
    }

    async fn process_telegram_message(
        &self,
        settings: &devcoordinator2_api::persistent_agent::Settings,
        session: &devcoordinator2_api::persistent_agent::Session,
        message: TelegramAgentMessage,
    ) -> Result<(), ProtocolError> {
        // Linking commands are handled by Telegram's existing subscription
        // flow. Keep them out of the provider conversation so a restart or a
        // retry cannot turn a control command into user content.
        if message
            .text
            .as_deref()
            .is_some_and(|text| text.starts_with("/start") || text.starts_with("/stop"))
        {
            self.telegram
                .mark_agent_message_processed(message.inbox_id)?;
            return Ok(());
        }
        if !settings.chat_allowlist.is_empty()
            && !settings.chat_allowlist.contains(&message.chat_id)
        {
            self.telegram
                .mark_agent_message_processed(message.inbox_id)?;
            return Ok(());
        }
        if let Some(route) = self.telegram.agent_route(message.chat_id)? {
            let relay = self.hub.local_runtime_agent()?;
            let body = format!(
                "Telegram message from {}: {}",
                message
                    .sender_label
                    .as_deref()
                    .or(message.chat_label.as_deref())
                    .unwrap_or("user"),
                message_text(&message),
            );
            self.hub.local_runtime_send(
                &relay.agent_id,
                &route.room_id,
                &body,
                Some(&format!("telegram:{}", message.update_id)),
            )?;
        }
        let files = self
            .telegram
            .download_agent_media(&message, settings.execution_uid)
            .await?;
        let prompt = telegram_prompt(&message, &files);
        match self.run_turn(settings, session, prompt).await {
            Ok(turn) => {
                if !turn.reply.is_empty() {
                    self.telegram.enqueue(message.chat_id, &turn.reply)?;
                }
                self.state.update_session(SessionUpdate {
                    provider: Some(settings.provider),
                    provider_session_id: turn.session_id.map(Some),
                    status: Some(AgentStatus::Waiting),
                    last_error: Some(None),
                    ..SessionUpdate::default()
                })?;
                self.telegram.mark_agent_message_processed(message.inbox_id)
            }
            Err(error) => {
                let _ = self
                    .telegram
                    .mark_agent_message_attempt(message.inbox_id, Some(&error.to_string()));
                Err(error)
            }
        }
    }

    async fn process_events(
        &self,
        session: &devcoordinator2_api::persistent_agent::Session,
        result: EventWaitResult,
    ) -> Result<(), ProtocolError> {
        let mut current_session = session.clone();
        for delivery in &result.events {
            let settings = self.state.settings()?;
            let turn = self
                .run_turn(&settings, &current_session, event_prompt(&delivery.event))
                .await?;
            if !turn.reply.is_empty() {
                for chat_id in self.telegram.agent_chat_ids(&settings.chat_allowlist)? {
                    self.telegram.enqueue(chat_id, &turn.reply)?;
                }
            }
            self.state.update_session(SessionUpdate {
                provider: Some(settings.provider),
                provider_session_id: turn.session_id.clone().map(Some),
                event_cursor: Some(delivery.event.cursor),
                status: Some(AgentStatus::Waiting),
                last_error: Some(None),
                ..SessionUpdate::default()
            })?;
            if let Some(session_id) = turn.session_id {
                current_session.provider = settings.provider;
                current_session.provider_session_id = Some(session_id);
            }
        }
        if result.events.is_empty() {
            self.state.update_session(SessionUpdate {
                event_cursor: Some(result.cursor),
                ..SessionUpdate::default()
            })?;
        }
        Ok(())
    }

    fn forward_hub_delivery(
        &self,
        settings: &devcoordinator2_api::persistent_agent::Settings,
        relay_id: &str,
        delivery: agent_hub::Delivery,
    ) -> Result<bool, ProtocolError> {
        let chats = self.telegram.agent_chat_ids(&settings.chat_allowlist)?;
        if chats.is_empty() {
            return Ok(false);
        }
        let sender = &delivery.message.sender;
        let project = sender.repository_label.as_deref().unwrap_or("unassigned");
        let text = format!(
            "[Agent {} | project {} | room {}]\n{}",
            sender.display_name, project, delivery.message.room_id, delivery.message.body
        );
        for chat_id in chats {
            self.telegram.enqueue(chat_id, &text)?;
            self.telegram.set_agent_route(
                chat_id,
                &delivery.message.room_id,
                &sender.agent_id,
                &sender.display_name,
                sender.repository_label.as_deref(),
            )?;
        }
        self.hub
            .local_runtime_ack(relay_id, &[delivery.delivery_id])?;
        Ok(true)
    }

    async fn run_turn(
        &self,
        settings: &devcoordinator2_api::persistent_agent::Settings,
        session: &devcoordinator2_api::persistent_agent::Session,
        prompt: String,
    ) -> Result<ProviderTurn, ProtocolError> {
        if prompt.is_empty() {
            return Err(invalid("agent prompt is empty"));
        }
        let prompt = prompt.chars().take(MAX_PROMPT_CHARS).collect::<String>();
        let spec = self.state.launch_spec(
            settings.provider,
            settings.execution_uid,
            &settings.working_directory,
            (session.provider == settings.provider)
                .then_some(session.provider_session_id.as_deref())
                .flatten(),
        )?;
        self.state.update_session(SessionUpdate {
            provider: Some(settings.provider),
            status: Some(AgentStatus::Running),
            last_error: Some(None),
            ..SessionUpdate::default()
        })?;
        tokio::task::spawn_blocking(move || run_provider(spec, prompt))
            .await
            .map_err(|_| invalid("agent provider worker stopped"))?
    }
}

#[derive(Debug)]
struct ProviderTurn {
    reply: String,
    session_id: Option<String>,
}

fn run_provider(spec: LaunchSpec, prompt: String) -> Result<ProviderTurn, ProtocolError> {
    let mut command = command_for(&spec)?;
    command.arg(prompt);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|_| invalid("selected agent provider could not be started"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| invalid("agent provider stdout is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| invalid("agent provider stderr is unavailable"))?;
    let stdout_reader = std::thread::spawn(move || read_bounded(stdout));
    let stderr_reader = std::thread::spawn(move || read_bounded(stderr));
    let deadline = std::time::Instant::now() + TURN_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| invalid("agent provider status is unavailable"))?
        {
            let (stdout, stdout_truncated) = stdout_reader
                .join()
                .map_err(|_| invalid("agent provider output reader stopped"))?;
            let (stderr, _) = stderr_reader
                .join()
                .map_err(|_| invalid("agent provider error reader stopped"))?;
            if stdout_truncated {
                return Err(invalid("agent provider output exceeded its bound"));
            }
            if !status.success() && stdout.is_empty() {
                let _ = stderr;
                return Err(invalid("agent provider turn failed"));
            }
            return parse_provider_output(&stdout);
        }
        if std::time::Instant::now() >= deadline {
            let pid = rustix::process::Pid::from_raw(child.id() as i32);
            if let Some(pid) = pid {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
                std::thread::sleep(Duration::from_millis(100));
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            } else {
                let _ = child.kill();
            }
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(invalid("agent provider turn timed out"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn command_for(spec: &LaunchSpec) -> Result<Command, ProtocolError> {
    if !spec.executable.is_absolute() || !spec.working_directory.is_absolute() {
        return Err(invalid("agent provider paths must be absolute"));
    }
    let mut command = if rustix::process::geteuid().as_raw() == 0 && spec.uid != 0 {
        let gid =
            passwd_gid(spec.uid).ok_or_else(|| invalid("agent provider account is unavailable"))?;
        let setpriv = ["/usr/bin/setpriv", "/bin/setpriv"]
            .into_iter()
            .map(Path::new)
            .find(|path| path.is_file())
            .ok_or_else(|| invalid("setpriv is unavailable"))?;
        let mut command = Command::new(setpriv);
        command
            .arg(format!("--reuid={}", spec.uid))
            .arg(format!("--regid={gid}"))
            .arg("--init-groups")
            .arg("--")
            .arg(&spec.executable);
        command
    } else {
        Command::new(&spec.executable)
    };
    command
        .env_clear()
        .current_dir(&spec.working_directory)
        .env("DEVCOORDINATOR2_AGENT_RUNTIME", "1");
    for (key, value) in &spec.environment {
        command.env(key, value);
    }
    command.args(&spec.arguments);
    Ok(command)
}

fn read_bounded<R: Read>(mut reader: R) -> (Vec<u8>, bool) {
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => {
                if output.len() + size > MAX_PROVIDER_OUTPUT {
                    let remaining = MAX_PROVIDER_OUTPUT.saturating_sub(output.len());
                    output.extend_from_slice(&buffer[..remaining]);
                    truncated = true;
                    break;
                }
                output.extend_from_slice(&buffer[..size]);
            }
            Err(_) => break,
        }
    }
    (output, truncated)
}

fn parse_provider_output(bytes: &[u8]) -> Result<ProviderTurn, ProtocolError> {
    let text = String::from_utf8_lossy(bytes);
    let mut session_id = None;
    let mut reply = String::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        find_session_id(&value, &mut session_id);
        if let Some(candidate) = result_text(&value) {
            reply = candidate;
        }
    }
    if reply.is_empty() {
        reply = text.trim().to_owned();
    }
    let reply = reply.chars().take(MAX_REPLY_CHARS).collect::<String>();
    if reply.is_empty() {
        return Err(invalid("agent provider returned no reply"));
    }
    Ok(ProviderTurn { reply, session_id })
}

fn find_session_id(value: &Value, found: &mut Option<String>) {
    if found.is_some() {
        return;
    }
    if let Some(object) = value.as_object() {
        for key in ["thread_id", "session_id", "conversation_id"] {
            if let Some(candidate) = object.get(key).and_then(Value::as_str).filter(|value| {
                !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
            }) {
                *found = Some(candidate.to_owned());
                return;
            }
        }
        for child in object.values() {
            find_session_id(child, found);
        }
    } else if let Some(array) = value.as_array() {
        for child in array {
            find_session_id(child, found);
        }
    }
}

fn result_text(value: &Value) -> Option<String> {
    if let Some(object) = value.as_object() {
        for key in ["result", "response", "output_text", "text", "content"] {
            if let Some(text) = object
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
            {
                return Some(text.to_owned());
            }
        }
        for child in object.values() {
            if let Some(text) = result_text(child) {
                return Some(text);
            }
        }
    } else if let Some(array) = value.as_array() {
        for child in array.iter().rev() {
            if let Some(text) = result_text(child) {
                return Some(text);
            }
        }
    }
    None
}

fn telegram_prompt(
    message: &TelegramAgentMessage,
    files: &[crate::telegram::TelegramAgentMediaFile],
) -> String {
    let mut prompt = String::from(
        "You are the persistent DevCoordinator2 Telegram agent. Follow the user's established requirements and act autonomously when they have authorized that behavior. You have the configured server account's full host access, including sudo. Do not expose credentials or internal logs. To send a message to another Telegram chat, use the local operation agent.runtime.telegram.send.\n\n",
    );
    prompt.push_str("Telegram message\n");
    prompt.push_str(&format!("chat_id: {}\n", message.chat_id));
    if let Some(label) = &message.chat_label {
        prompt.push_str(&format!("chat: {label}\n"));
    }
    if let Some(label) = &message.sender_label {
        prompt.push_str(&format!("sender: {label}\n"));
    }
    if let Some(text) = &message.text {
        prompt.push_str("text:\n");
        prompt.push_str(text);
        prompt.push('\n');
    }
    if let Some(caption) = &message.caption {
        prompt.push_str("caption:\n");
        prompt.push_str(caption);
        prompt.push('\n');
    }
    if !files.is_empty() {
        prompt.push_str("media files available on the server:\n");
        for file in files {
            prompt.push_str(&format!(
                "- {} {} ({} bytes)\n",
                file.kind,
                file.path.display(),
                file.byte_size
            ));
        }
    }
    if files.is_empty() && message.text.is_none() && message.caption.is_none() {
        prompt.push_str("structured Telegram message JSON:\n");
        prompt.push_str(&serde_json::to_string(&message.raw).unwrap_or_else(|_| "{}".into()));
        prompt.push('\n');
    }
    prompt
}

fn message_text(message: &TelegramAgentMessage) -> String {
    message
        .text
        .as_deref()
        .or(message.caption.as_deref())
        .unwrap_or("[media message]")
        .chars()
        .take(MAX_REPLY_CHARS)
        .collect()
}

fn event_prompt(event: &devcoordinator2_api::results::OwnedEventRecord) -> String {
    let value = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_owned());
    format!(
        "A new owned DevCoordinator2 event requires your attention. Review it against the user's standing requirements, act when appropriate, and report a concise result. Event JSON:\n{value}"
    )
}

fn event_filters(filters: &[String]) -> Vec<devcoordinator2_api::params::EventFilter> {
    let values = if filters.is_empty() {
        vec!["*".to_owned()]
    } else {
        filters.to_vec()
    };
    values
        .iter()
        .enumerate()
        .map(|(index, kind)| devcoordinator2_api::params::EventFilter {
            filter_id: format!("runtime-{index}"),
            categories: Vec::new(),
            kinds: if kind == "*" {
                Vec::new()
            } else {
                vec![kind.clone()]
            },
            repository_ids: Vec::new(),
            deployment_ids: Vec::new(),
            deadline_at: None,
        })
        .collect()
}

fn passwd_gid(uid: u32) -> Option<u32> {
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0_u8; 16 * 1024];
    // SAFETY: libc fills caller-owned storage for this lookup.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            record.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    (status == 0 && !result.is_null()).then(|| unsafe { record.assume_init().pw_gid })
}

fn bounded_error(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(4096)
        .collect()
}

fn invalid(message: &'static str) -> ProtocolError {
    ProtocolError::new(devcoordinator2_api::ErrorCode::ParamsInvalid, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_output_extracts_session_and_result() {
        let output = br#"{"type":"thread.started","thread_id":"thread-1"}
{"type":"result","result":"done"}"#;
        let turn = parse_provider_output(output).unwrap();
        assert_eq!(turn.session_id.as_deref(), Some("thread-1"));
        assert_eq!(turn.reply, "done");
    }

    #[test]
    fn event_filters_default_to_all() {
        assert!(event_filters(&[])[0].kinds.is_empty());
        assert_eq!(
            event_filters(&["alert.opened".into()])[0].kinds,
            vec!["alert.opened"]
        );
    }
}
