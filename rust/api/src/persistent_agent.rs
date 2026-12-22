//! Durable configuration and state for the installation-owned Telegram agent.
//!
//! The protocol deliberately stores only opaque session and message identities.
//! Provider credentials, command output, and media bytes remain outside these
//! projections in the daemon's private state and provider-owned stores.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Codex,
    Claude,
    Antigravity,
}

#[derive(Clone, Copy, Debug, Default, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    #[default]
    Stopped,
    Starting,
    Running,
    Waiting,
    Failed,
}

/// The installation-wide settings. There is exactly one row per authority.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub revision: u32,
    pub enabled: bool,
    pub provider: Provider,
    /// Effective Telegram model for this provider. Null uses the CLI default.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub execution_uid: u32,
    pub working_directory: String,
    #[serde(default)]
    pub chat_allowlist: Vec<i64>,
    #[serde(default)]
    pub event_filters: Vec<String>,
}

/// Separate from work-role routing, permissions and event subscriptions.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSave {
    pub expected_revision: u32,
    pub provider: Provider,
    #[schemars(length(min = 1, max = 160))]
    pub model: Option<String>,
    #[schemars(length(min = 1, max = 80))]
    pub effort: Option<String>,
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
    /// Send text, or supply request_key to commit a complete private upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 4000))]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 96))]
    pub request_key: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TelegramSendResult {
    File(TelegramReceipt),
    Text(crate::EmptyParams),
}

/// Document preserves arbitrary bytes. Other kinds request Telegram playback.
#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramKind {
    Photo,
    Audio,
    Video,
    Voice,
    Animation,
    VideoNote,
    Sticker,
    Document,
}

pub const TELEGRAM_CHUNK_BYTES: usize = 32 * 1024;
pub const TELEGRAM_MAX_BYTES: u64 = 50 * 1024 * 1024;
pub const TELEGRAM_PHOTO_MAX_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramUpload {
    pub chat_id: i64,
    #[schemars(length(min = 1, max = 96))]
    pub request_key: String,
    pub kind: TelegramKind,
    /// Outgoing basename only. No path, URL, file ID or server-side read.
    #[schemars(length(min = 1, max = 160))]
    pub filename: String,
    #[schemars(range(min = 1, max = 52428800))]
    pub bytes: u64,
    #[schemars(length(min = 64, max = 64))]
    pub sha256: String,
    #[serde(default)]
    #[schemars(length(max = 1024))]
    pub caption: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramChunk {
    #[schemars(length(min = 1, max = 96))]
    pub request_key: String,
    pub offset: u64,
    #[schemars(length(min = 4, max = 43692))]
    pub base64: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramStatus {
    #[schemars(length(min = 1, max = 96))]
    pub request_key: String,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramState {
    Uploading,
    Queued,
    Sending,
    Accepted,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramReason {
    Rejected,
    Expired,
    AccessChanged,
    ContentMismatch,
    DeliveryUncertain,
    Capacity,
}

/// A durable per-item receipt, never the file contents, caption or private path.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramReceipt {
    pub request_key: String,
    pub received: u64,
    pub state: TelegramState,
    pub message_id: Option<i64>,
    pub reason: Option<TelegramReason>,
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
