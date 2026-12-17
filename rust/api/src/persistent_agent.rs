//! Durable configuration and state for the installation-owned Telegram agent.
//!
//! The protocol deliberately stores only opaque session and message identities.
//! Provider credentials, command output, and media bytes remain outside these
//! projections in the daemon's private state and provider-owned stores.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
    Antigravity,
}

impl Default for Provider {
    fn default() -> Self {
        Self::Codex
    }
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Stopped,
    Starting,
    Running,
    Waiting,
    Failed,
}

impl Default for AgentStatus {
    fn default() -> Self {
        Self::Stopped
    }
}

/// The installation-wide settings. There is exactly one row per authority.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub revision: u32,
    pub enabled: bool,
    pub provider: Provider,
    pub execution_uid: u32,
    pub working_directory: String,
    #[serde(default)]
    pub chat_allowlist: Vec<i64>,
    #[serde(default)]
    pub event_filters: Vec<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSave {
    pub expected_revision: u32,
    pub enabled: bool,
    pub provider: Provider,
    pub execution_uid: u32,
    pub working_directory: String,
    #[serde(default)]
    pub chat_allowlist: Vec<i64>,
    #[serde(default)]
    pub event_filters: Vec<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramSend {
    pub chat_id: i64,
    #[schemars(length(min = 1, max = 4000))]
    pub text: String,
}

/// Durable process/session state used to resume the same conversation after a
/// daemon restart. Cursor values are monotonic and are never inferred from
/// transient process output.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub provider: Provider,
    pub provider_session_id: Option<String>,
    pub telegram_update_offset: i64,
    pub event_cursor: u64,
    pub active_request_id: Option<String>,
    pub status: AgentStatus,
    pub last_error: Option<String>,
    pub updated_at: String,
}

/// A provider source is installation-private configuration. It is returned by
/// config readers only to the root daemon and never through ordinary protocol
/// results.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderSource {
    pub provider: Provider,
    pub uid: u32,
    pub executable: String,
    pub home: String,
    pub codex_home: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub message_id: String,
    pub chat_id: i64,
    pub telegram_message_id: Option<i64>,
    pub direction: Direction,
    pub body: String,
    #[serde(default)]
    pub media: Vec<MediaReference>,
    pub correlation_id: Option<String>,
    pub status: MessageStatus,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Inbound,
    Outbound,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Pending,
    Processing,
    Delivered,
    Failed,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaReference {
    pub kind: String,
    pub file_id: String,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
    pub byte_size: Option<u64>,
}
