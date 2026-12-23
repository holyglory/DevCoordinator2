//! Telegram notifications with durable, bounded delivery state.
//!
//! The authenticated HTTP adapter owns the bot token, so domain callers and
//! test transports never construct or receive token-bearing URLs. Database
//! rows include authorized inbound messages and bounded delivery state. Errors and
//! lifecycle status are deliberately content-free.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use crate::database::OptionalExtension;
use devcoordinator2_api::params::TelegramSubscription as TelegramSubscriptionParams;
use devcoordinator2_api::results::{
    TelegramChat, TelegramLinked, TelegramList, TelegramSubscription as TelegramSubscriptionResult,
};
use devcoordinator2_api::{ErrorCode, ProtocolError};
use reqwest::header::CONTENT_LENGTH;
use rustix::fs::{Mode, OFlags, fstat, open};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::FormatItem, macros::format_description};
use tokio::sync::Notify;

use crate::config::Config;
use crate::database::{Database, DatabaseError, Row, Transaction};
use crate::platform::{Clock, HostClock, HostRandom, RandomSource};

pub(crate) mod context;
mod files;
pub use files::TelegramFile;
mod history;
pub(crate) mod inbox;
mod installer;
mod notifications;
mod replies;
pub use notifications::route_event;
mod recipients;
mod sketch_replies;
mod sketches;
pub(crate) use sketches::queue_sketch_set;

pub const OUTBOX_MAX_ROWS: u32 = 1_000;
pub const OUTBOX_MAX_ATTEMPTS: u32 = 10;
pub const OUTBOX_MAX_AGE_SECONDS: i64 = 24 * 60 * 60;
pub const LINK_CODE_TTL_SECONDS: i64 = 15 * 60;
pub const SCOPE_SERVER: &str = "server";
pub const AGENT_INBOX_MAX_ROWS: u32 = 10_000;
pub const AGENT_MEDIA_MAX_BYTES: u64 = 64 * 1024 * 1024;
const AGENT_RAW_MESSAGE_MAX_BYTES: usize = 256 * 1024;

const OUTBOX_BATCH: u32 = 20;
const MESSAGE_MAX_CHARS: usize = 4_000;
const LABEL_MAX_CHARS: usize = 64;
const TOKEN_MAX_BYTES: u64 = 4_096;
const TOKEN_MAX_CHARS: usize = 512;
const HTTP_RESPONSE_MAX_BYTES: usize = 1024 * 1024;
const POLL_TIMEOUT: StdDuration = StdDuration::from_secs(35);
const SEND_TIMEOUT: StdDuration = StdDuration::from_secs(15);
const FILE_TIMEOUT: StdDuration = StdDuration::from_secs(30);
const ISO_FORMAT: &[FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");

pub type TelegramHttpFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Value, TelegramHttpError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelegramMethod {
    GetMe,
    GetUpdates,
    SendMessage,
    GetFile,
}

impl TelegramMethod {
    const fn as_str(self) -> &'static str {
        match self {
            Self::GetMe => "getMe",
            Self::GetUpdates => "getUpdates",
            Self::SendMessage => "sendMessage",
            Self::GetFile => "getFile",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelegramHttpError {
    Unavailable,
    Rejected,
    InvalidResponse,
}

impl std::fmt::Display for TelegramHttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "telegram request unavailable",
            Self::Rejected => "telegram request rejected",
            Self::InvalidResponse => "telegram response invalid",
        })
    }
}

impl std::error::Error for TelegramHttpError {}

/// One already-authenticated Telegram transport.
///
/// Implementations receive only the method and bounded payload. The
/// production implementation privately owns its token-bearing endpoint.
pub trait TelegramHttp: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        method: TelegramMethod,
        payload: Value,
        timeout: StdDuration,
    ) -> TelegramHttpFuture<'a>;

    fn send_media_group(
        &self,
        _chat_id: i64,
        _items: Vec<TelegramSketch>,
        _timeout: StdDuration,
    ) -> TelegramHttpFuture<'_> {
        Box::pin(async { Err(TelegramHttpError::Unavailable) })
    }

    fn send_file(&self, _file: TelegramFile, _timeout: StdDuration) -> TelegramHttpFuture<'_> {
        Box::pin(async { Err(TelegramHttpError::Unavailable) })
    }

    fn download<'a>(
        &'a self,
        _file_path: &'a str,
        _timeout: StdDuration,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramHttpError>> + Send + 'a>> {
        Box::pin(async { Err(TelegramHttpError::Unavailable) })
    }
}

pub struct TelegramSketch {
    pub caption: String,
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

struct ReqwestTelegramHttp {
    client: reqwest::Client,
    authenticated_base: String,
    file_base: String,
}

impl ReqwestTelegramHttp {
    fn new(api_base: &str, token: String) -> Result<Self, TelegramHttpError> {
        if api_base.is_empty()
            || api_base.chars().any(char::is_control)
            || token.is_empty()
            || token.chars().any(char::is_control)
        {
            return Err(TelegramHttpError::Unavailable);
        }
        let api_base = api_base.trim_end_matches('/');
        let authenticated_base = format!("{api_base}/bot{token}");
        let file_base = format!("{api_base}/file/bot{token}");
        reqwest::Url::parse(&authenticated_base).map_err(|_| TelegramHttpError::Unavailable)?;
        reqwest::Url::parse(&file_base).map_err(|_| TelegramHttpError::Unavailable)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| TelegramHttpError::Unavailable)?;
        Ok(Self {
            client,
            authenticated_base,
            file_base,
        })
    }
}

#[derive(Deserialize)]
struct TelegramApiEnvelope {
    ok: bool,
    #[serde(default)]
    result: Value,
}

impl ReqwestTelegramHttp {
    async fn request(request: reqwest::RequestBuilder) -> Result<Value, TelegramHttpError> {
        let mut response = request
            .send()
            .await
            .map_err(|_| TelegramHttpError::Unavailable)?;
        if response.status().is_server_error() {
            return Err(TelegramHttpError::Unavailable);
        }
        if !response.status().is_success() {
            return Err(TelegramHttpError::Rejected);
        }
        if response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|length| length > HTTP_RESPONSE_MAX_BYTES)
        {
            return Err(TelegramHttpError::InvalidResponse);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| TelegramHttpError::Unavailable)?
        {
            if body.len().saturating_add(chunk.len()) > HTTP_RESPONSE_MAX_BYTES {
                return Err(TelegramHttpError::InvalidResponse);
            }
            body.extend_from_slice(&chunk);
        }
        let envelope: TelegramApiEnvelope =
            serde_json::from_slice(&body).map_err(|_| TelegramHttpError::InvalidResponse)?;
        if !envelope.ok {
            return Err(TelegramHttpError::Rejected);
        }
        Ok(envelope.result)
    }
}

impl TelegramHttp for ReqwestTelegramHttp {
    fn send_file(&self, file: TelegramFile, timeout: StdDuration) -> TelegramHttpFuture<'_> {
        Box::pin(async move {
            let (method, form) = file.form()?;
            let endpoint = format!("{}/{method}", self.authenticated_base);
            Self::request(self.client.post(endpoint).timeout(timeout).multipart(form)).await
        })
    }
    fn call<'a>(
        &'a self,
        method: TelegramMethod,
        payload: Value,
        timeout: StdDuration,
    ) -> TelegramHttpFuture<'a> {
        let endpoint = format!("{}/{}", self.authenticated_base, method.as_str());
        Box::pin(Self::request(
            self.client.post(endpoint).timeout(timeout).json(&payload),
        ))
    }

    fn send_media_group(
        &self,
        chat_id: i64,
        items: Vec<TelegramSketch>,
        timeout: StdDuration,
    ) -> TelegramHttpFuture<'_> {
        Box::pin(async move {
            let endpoint = format!("{}/sendMediaGroup", self.authenticated_base);
            Self::request(
                self.client
                    .post(endpoint)
                    .timeout(timeout)
                    .multipart(sketches::album_form(chat_id, items)?),
            )
            .await
        })
    }

    fn download<'a>(
        &'a self,
        file_path: &'a str,
        timeout: StdDuration,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramHttpError>> + Send + 'a>> {
        Box::pin(async move {
            if file_path.is_empty()
                || file_path.len() > 1024
                || file_path.chars().any(|value| value.is_control())
                || file_path.starts_with('/')
                || file_path
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
            {
                return Err(TelegramHttpError::InvalidResponse);
            }
            let endpoint = format!("{}/{}", self.file_base, file_path);
            let mut response = self
                .client
                .get(endpoint)
                .timeout(timeout)
                .send()
                .await
                .map_err(|_| TelegramHttpError::Unavailable)?;
            if !response.status().is_success() {
                return Err(TelegramHttpError::Rejected);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| TelegramHttpError::Unavailable)?
            {
                if body.len().saturating_add(chunk.len()) > AGENT_MEDIA_MAX_BYTES as usize {
                    return Err(TelegramHttpError::InvalidResponse);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(body)
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TelegramScope {
    Server,
    Deployment(String),
    Repository(String),
}

impl TelegramScope {
    pub fn as_text(&self) -> String {
        match self {
            Self::Server => SCOPE_SERVER.into(),
            Self::Deployment(identifier) => format!("deployment:{identifier}"),
            Self::Repository(identifier) => format!("repository:{identifier}"),
        }
    }
}

pub fn parse_scope(scope: &str) -> Result<TelegramScope, ProtocolError> {
    if scope == SCOPE_SERVER {
        return Ok(TelegramScope::Server);
    }
    if let Some(identifier) = scope.strip_prefix("deployment:")
        && !identifier.is_empty()
    {
        return Ok(TelegramScope::Deployment(identifier.into()));
    }
    if let Some(identifier) = scope.strip_prefix("repository:")
        && !identifier.is_empty()
    {
        return Ok(TelegramScope::Repository(identifier.into()));
    }
    Err(ProtocolError::new(
        ErrorCode::ParamsInvalid,
        "scope must be server, deployment:<id>, or repository:<id>",
    ))
}

/// Runtime-neutral event envelope consumed by notification routing.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramEvent {
    #[serde(skip)]
    pub(crate) reply_origin: Option<(u32, String)>,
    // Only the local lifecycle can supply measured database observations.
    #[serde(skip)]
    pub(crate) database_incidents: Vec<crate::test_databases::DatabaseIncident>,
    pub kind: String,
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
}

impl TelegramEvent {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            reply_origin: None,
            database_incidents: Vec::new(),
            fields: BTreeMap::new(),
        }
    }

    pub fn with(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.fields.insert(name.into(), value.into());
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoutedTelegramEvent {
    pub scopes: Vec<String>,
    pub text: Option<String>,
}

/// A Telegram message retained for the installation-owned agent.  The body is
/// deliberately separate from the existing notification outbox so inbound
/// messages survive restarts and can be acknowledged only after the selected
/// CLI has completed its turn.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramAgentMessage {
    pub inbox_id: i64,
    pub update_id: i64,
    pub chat_id: i64,
    pub message_id: i64,
    pub sender_id: Option<i64>,
    pub chat_type: String,
    pub chat_label: Option<String>,
    pub sender_label: Option<String>,
    pub text: Option<String>,
    pub caption: Option<String>,
    /// Original Telegram message object for structured updates without text,
    /// such as locations, contacts, polls, and dice.
    pub raw: Value,
    pub media: Vec<TelegramAgentMedia>,
    pub reply_to_message_id: Option<i64>,
    // Set only from the private inbox column. Telegram metadata cannot
    // supply a design binding or a destination for an agent reply.
    #[serde(skip)]
    pub(crate) sketch_context: Option<sketch_replies::Binding>,
    pub created_at: String,
    pub attempts: u32,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramAgentMedia {
    pub kind: String,
    pub file_id: String,
    pub file_unique_id: Option<String>,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
    pub file_size: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TelegramAgentMediaFile {
    pub kind: String,
    pub content_type: Option<String>,
    pub path: PathBuf,
    pub byte_size: u64,
}

impl TelegramAgentMessage {
    /// Only sender content and the local paths prepared by our downloader.
    /// Quoted text, sender labels, IDs and file names are not instructions.
    pub(crate) fn reply_content(&self, files: &[TelegramAgentMediaFile]) -> Value {
        let files = files
            .iter()
            .map(|file| {
                json!({
                    "kind": file.kind, "path": file.path, "bytes": file.byte_size,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "text": self.text,
            "caption": self.caption,
            "attachments": files,
            "forwarded": self.forwarded(),
        })
    }

    fn forwarded(&self) -> bool {
        ["forward_origin", "forward_date", "forward_from", "via_bot"]
            .iter()
            .any(|key| self.raw.get(*key).is_some())
    }
}

pub struct AgentMedia {
    pub files: Vec<TelegramAgentMediaFile>,
    _directory: Option<tempfile::TempDir>,
}

/// Serialize only the short outbox admission step. A concurrent file and
/// text producer must observe each other's use of the shared row budget.
fn lock_outbox_admission(tx: &Transaction<'_>) -> Result<(), DatabaseError> {
    tx.query_row(
        "SELECT pg_advisory_xact_lock(29162844963183799)",
        [],
        |_| Ok(()),
    )?;
    Ok(())
}

fn queue_text(
    tx: &Transaction<'_>,
    chat_id: i64,
    text: &str,
    now: &str,
) -> Result<i64, DatabaseError> {
    let bounded = text.chars().take(MESSAGE_MAX_CHARS).collect::<String>();
    lock_outbox_admission(tx)?;
    let id = tx.query_row(
        "INSERT INTO telegram_outbox(chat_id,text,created_at,attempts,next_attempt_at) VALUES($1,$2,$3,0,$3) RETURNING message_id",
        crate::database::params![chat_id, bounded, now], |row| row.get(0))?;
    history::queued(tx, id, chat_id, &bounded, now)?;
    tx.execute("DELETE FROM telegram_outbox WHERE message_id IN (SELECT message_id FROM telegram_outbox ORDER BY message_id DESC OFFSET $1)", [OUTBOX_MAX_ROWS])?;
    Ok(id)
}

struct RuntimeStatus {
    last_poll_at: Option<String>,
    last_error: Option<String>,
}

struct TelegramInner {
    database: Database,
    http: Option<Arc<dyn TelegramHttp>>,
    clock: Arc<dyn Clock>,
    random: Arc<dyn RandomSource>,
    update_offset: AtomicI64,
    status: Mutex<RuntimeStatus>,
    delivery_wake: Arc<Notify>,
    sketch_wake: Arc<Notify>,
    sketch_receipts: tokio::sync::broadcast::Sender<i64>,
    agent_wake: Arc<Notify>,
}

#[derive(Clone)]
pub struct TelegramService {
    inner: Arc<TelegramInner>,
    sketch_events: Option<crate::events::EventService>,
    installer: Option<Arc<installer::Source>>,
}

impl TelegramService {
    pub fn from_config(config: &Config, database: Database) -> Self {
        let http = config
            .telegram_token_file
            .as_deref()
            .and_then(read_private_token)
            .and_then(|token| ReqwestTelegramHttp::new(&config.telegram_api, token).ok())
            .map(|http| Arc::new(http) as Arc<dyn TelegramHttp>);
        let mut service =
            Self::with_dependencies(database, http, Arc::new(HostClock), Arc::new(HostRandom));
        service.installer = config
            .socket_path
            .parent()
            .map(|dir| Arc::new(installer::Source::new(dir, 0)));
        service
    }

    pub fn with_dependencies(
        database: Database,
        http: Option<Arc<dyn TelegramHttp>>,
        clock: Arc<dyn Clock>,
        random: Arc<dyn RandomSource>,
    ) -> Self {
        let initial_offset = database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT telegram_update_offset FROM agent_runtime_session WHERE singleton=1",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(DatabaseError::from)
            })
            .ok()
            .flatten()
            .unwrap_or(0);
        Self {
            sketch_events: None,
            installer: None,
            inner: Arc::new(TelegramInner {
                database,
                http,
                clock,
                random,
                update_offset: AtomicI64::new(initial_offset.max(0)),
                status: Mutex::new(RuntimeStatus {
                    last_poll_at: None,
                    last_error: None,
                }),
                delivery_wake: Arc::new(Notify::new()),
                sketch_wake: Arc::new(Notify::new()),
                sketch_receipts: tokio::sync::broadcast::channel(16).0,
                agent_wake: Arc::new(Notify::new()),
            }),
        }
    }

    pub fn configured(&self) -> bool {
        self.inner.http.is_some()
    }

    pub(crate) fn with_sketch_events(mut self, events: crate::events::EventService) -> Self {
        self.sketch_events = Some(events);
        self
    }

    pub fn enqueue(&self, chat_id: i64, text: &str) -> Result<(), ProtocolError> {
        self.enqueue_from(chat_id, text, None)
    }

    pub(crate) fn enqueue_from(
        &self,
        chat_id: i64,
        text: &str,
        caller: Option<&crate::access::Caller>,
    ) -> Result<(), ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        self.inner
            .database
            .transaction(|tx| {
                let outbox=queue_text(tx, chat_id, text, &now)?;
                if let Some((uid,thread))=caller.and_then(crate::sketch_wake::address){
                    tx.execute("INSERT INTO telegram_codex_routes(history_id,owner_uid,thread_id)
                         SELECT history_id,$2,$3 FROM telegram_history WHERE outbox_id=$1 AND chat_id=owner_chat",
                         crate::database::params![outbox,uid,thread])?;
                }
                Ok(())
            })
            .map_err(database_error)?;
        self.inner.delivery_wake.notify_one();
        Ok(())
    }

    pub fn issue_link_code(&self, chat_id: i64, label: &str) -> Result<String, ProtocolError> {
        let mut random = [0u8; 3];
        self.inner.random.fill(&mut random).map_err(|_| {
            ProtocolError::new(
                ErrorCode::InternalError,
                "Telegram link code generation failed.",
            )
        })?;
        let code = upper_hex(&random);
        let now_value = self.inner.clock.now_utc();
        let now = timestamp(now_value)?;
        let expires = timestamp(now_value + Duration::seconds(LINK_CODE_TTL_SECONDS))?;
        let label = label.chars().take(LABEL_MAX_CHARS).collect::<String>();
        let stored_code = code.clone();
        self.inner
            .database
            .transaction(move |transaction| {
                transaction.execute(
                    "DELETE FROM telegram_links WHERE chat_id=$1 OR expires_at<$2",
                    crate::database::params![chat_id, now],
                )?;
                transaction.execute(
                    "INSERT INTO telegram_links(code,chat_id,label,created_at,expires_at) \
                     VALUES($1,$2,$3,$4,$5)",
                    crate::database::params![stored_code, chat_id, label, now, expires],
                )?;
                Ok(())
            })
            .map_err(database_error)?;
        Ok(code)
    }

    pub fn link(&self, code: &str, email: &str) -> Result<TelegramLinked, ProtocolError> {
        if email.is_empty()
            || email.len() > 320
            || !email.contains('@')
            || email.chars().any(char::is_control)
        {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "'email' is required",
            ));
        }
        let code = code.to_uppercase();
        let email = email.to_lowercase();
        let now = timestamp(self.inner.clock.now_utc())?;
        let transaction_email = email.clone();
        let row = self
            .inner
            .database
            .transaction(move |transaction| {
                let link = transaction
                    .query_row(
                        "SELECT chat_id,label FROM telegram_links \
                         WHERE code=$1 AND expires_at>=$2",
                        crate::database::params![code, now],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?;
                let Some((chat_id, label)) = link else {
                    return Err(DatabaseError::Domain(ProtocolError::new(
                        ErrorCode::ParamsInvalid,
                        "unknown or expired link code",
                    )));
                };
                let consumed =
                    transaction.execute("DELETE FROM telegram_links WHERE code=$1", [&code])?;
                if consumed != 1 {
                    return Err(DatabaseError::Domain(ProtocolError::new(
                        ErrorCode::ParamsInvalid,
                        "unknown or expired link code",
                    )));
                }
                history::forget(transaction, chat_id)?;
                transaction.execute(
                    "INSERT INTO telegram_chats(chat_id,email,label,linked_at) \
                     VALUES($1,$2,$3,$4) ON CONFLICT(chat_id) DO UPDATE SET email=excluded.email,label=excluded.label,linked_at=excluded.linked_at",
                    crate::database::params![chat_id, transaction_email, label, now],
                )?;
                Ok(chat_id)
            })
            .map_err(database_error)?;
        self.enqueue(row, &format!("DevCoordinator2: linked to {email}."))?;
        Ok(TelegramLinked {
            chat_id: row,
            email,
        })
    }

    pub fn subscribe(
        &self,
        params: TelegramSubscriptionParams,
    ) -> Result<TelegramSubscriptionResult, ProtocolError> {
        let scope = parse_scope(&params.scope)?.as_text();
        let chat_id = params.chat_id;
        let exists = self
            .inner
            .database
            .read(move |connection| {
                connection
                    .query_row(
                        "SELECT 1 FROM telegram_chats WHERE chat_id=$1",
                        [chat_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map(|value| value.is_some())
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?;
        if !exists {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "chat is not linked",
            ));
        }
        let now = timestamp(self.inner.clock.now_utc())?;
        let stored_scope = scope.clone();
        self.inner
            .database
            .transaction(move |transaction| {
                transaction.execute(
                    "INSERT INTO telegram_subscriptions(chat_id,scope,created_at) \
                     VALUES($1,$2,$3) ON CONFLICT(chat_id,scope) DO NOTHING",
                    crate::database::params![chat_id, stored_scope, now],
                )?;
                Ok(())
            })
            .map_err(database_error)?;
        Ok(TelegramSubscriptionResult {
            chat_id,
            scope,
            removed: None,
        })
    }

    pub fn unsubscribe(
        &self,
        params: TelegramSubscriptionParams,
    ) -> Result<TelegramSubscriptionResult, ProtocolError> {
        let chat_id = params.chat_id;
        let scope = params.scope;
        let transaction_scope = scope.clone();
        let removed = self
            .inner
            .database
            .transaction(move |transaction| {
                Ok(transaction.execute(
                    "DELETE FROM telegram_subscriptions WHERE chat_id=$1 AND scope=$2",
                    crate::database::params![chat_id, transaction_scope],
                )? > 0)
            })
            .map_err(database_error)?;
        Ok(TelegramSubscriptionResult {
            chat_id,
            scope,
            removed: Some(removed),
        })
    }

    pub fn list(&self, email: Option<&str>) -> Result<TelegramList, ProtocolError> {
        let email = email.map(str::to_owned);
        let (mut chats, subscriptions, outbox_pending) = self
            .inner
            .database
            .read(move |connection| {
                let chats = {
                    let mut statement = if email.is_some() {
                        connection.prepare(
                            "SELECT chat_id,email,label,linked_at FROM telegram_chats \
                             WHERE email=$1 ORDER BY email,chat_id",
                        )?
                    } else {
                        connection.prepare(
                            "SELECT chat_id,email,label,linked_at FROM telegram_chats \
                             ORDER BY email,chat_id",
                        )?
                    };
                    let rows = if let Some(email) = email.as_deref() {
                        statement.query_map([email], telegram_chat_row)?
                    } else {
                        statement.query_map([], telegram_chat_row)?
                    };
                    rows.collect::<Result<Vec<_>, _>>()?
                };
                let subscriptions = {
                    let mut statement = connection.prepare(
                        "SELECT chat_id,scope FROM telegram_subscriptions ORDER BY scope",
                    )?;
                    statement
                        .query_map([], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .collect::<Result<Vec<_>, _>>()?
                };
                let outbox =
                    connection.query_row("SELECT count(*) FROM telegram_outbox", [], |row| {
                        row.get::<_, u32>(0)
                    })?;
                Ok((chats, subscriptions, outbox))
            })
            .map_err(database_error)?;
        for chat in &mut chats {
            chat.subscriptions = subscriptions
                .iter()
                .filter(|(chat_id, _)| *chat_id == chat.chat_id)
                .map(|(_, scope)| scope.clone())
                .collect();
        }
        let status = self
            .inner
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(TelegramList {
            configured: self.configured(),
            chats,
            outbox_pending,
            last_poll_at: status.last_poll_at.clone(),
            last_error: status.last_error.clone(),
        })
    }

    pub fn chat_email(&self, chat_id: i64) -> Result<Option<String>, ProtocolError> {
        self.inner
            .database
            .read(move |connection| {
                connection
                    .query_row(
                        "SELECT email FROM telegram_chats WHERE chat_id=$1",
                        [chat_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)
    }

    pub fn agent_wake(&self) -> Arc<Notify> {
        self.inner.agent_wake.clone()
    }

    pub fn sketch_receipts(&self) -> tokio::sync::broadcast::Sender<i64> {
        self.inner.sketch_receipts.clone()
    }

    pub fn sketch_signal(&self) -> Arc<Notify> {
        self.inner.sketch_wake.clone()
    }

    pub fn agent_messages(&self, limit: u16) -> Result<Vec<TelegramAgentMessage>, ProtocolError> {
        self.read_agent_messages(limit, None)
    }

    pub(crate) fn interrupted_message(
        &self,
        key: &str,
    ) -> Result<Option<TelegramAgentMessage>, ProtocolError> {
        Ok(self.read_agent_messages(1, Some(key))?.pop())
    }

    fn read_agent_messages(
        &self,
        limit: u16,
        active: Option<&str>,
    ) -> Result<Vec<TelegramAgentMessage>, ProtocolError> {
        let limit = i64::from(limit.clamp(1, 100));
        self.inner
            .database
            .read(move |connection| {
                let mut statement = connection.prepare(
                    "SELECT inbox_id,update_id,chat_id,message_id,sender_id,chat_type,chat_label,
                            sender_label,text,caption,raw_json,media_json,reply_to_message_id,created_at,
                            attempts,last_error,sketch_context::text
                     FROM telegram_agent_inbox
                     WHERE ($2::text IS NULL AND processed_at IS NULL)
                        OR 'telegram-' || inbox_id::text = $2
                     ORDER BY inbox_id
                     LIMIT $1",
                )?;
                let rows = statement.query_map(crate::database::params![limit,active], agent_message_row)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)
    }

    // Only linked administrator accounts can instruct the agent.
    // The optional allowlist narrows private access and opts groups in separately.
    pub fn agent_chat_ids(&self, allowlist: &[i64]) -> Result<Vec<i64>, ProtocolError> {
        self.inner
            .database
            .read(|connection| {
                let mut statement = connection.prepare(
                    "SELECT c.chat_id FROM telegram_chats c JOIN users u ON u.email=c.email
                 WHERE c.chat_id>0 AND u.administrator=1 ORDER BY c.chat_id",
                )?;
                let owners = statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(owners
                    .into_iter()
                    .filter(|id| allowlist.is_empty() || allowlist.contains(id))
                    .collect())
            })
            .map_err(database_error)
    }

    pub fn authorized_message(
        &self,
        message: &TelegramAgentMessage,
        allowlist: &[i64],
    ) -> Result<bool, ProtocolError> {
        Ok(recipients::link_command(message).is_none()
            && self.authorized_sender(message, allowlist)?)
    }

    fn authorized_sender(
        &self,
        message: &TelegramAgentMessage,
        allowlist: &[i64],
    ) -> Result<bool, ProtocolError> {
        let Some(sender) = message.sender_id else {
            return Ok(false);
        };
        if message.raw.get("sender_chat").is_some()
            || message.raw.pointer("/from/is_bot").and_then(Value::as_bool) == Some(true)
        {
            return Ok(false);
        }
        let allowed = match message.chat_type.as_str() {
            "private" => sender == message.chat_id,
            "group" | "supergroup" => message.chat_id < 0 && allowlist.contains(&message.chat_id),
            _ => false,
        };
        Ok(allowed && self.agent_chat_ids(allowlist)?.contains(&sender))
    }

    pub fn agent_route(
        &self,
        chat_id: i64,
        reply_id: i64,
    ) -> Result<Option<String>, ProtocolError> {
        self.inner.database.read(|db| {
            db.query_row("SELECT room_id FROM telegram_agent_routes WHERE chat_id=$1 AND telegram_message_id=$2",
             crate::database::params![chat_id,reply_id],|row| row.get(0)).optional().map_err(DatabaseError::from)
        }).map_err(database_error)
    }

    fn enqueue_hub_relay(
        &self,
        relay_id: &str,
        delivery: &devcoordinator2_api::agent_hub::Delivery,
        chats: &[i64],
        summary: Option<&str>,
        authorize: impl FnOnce(&Transaction<'_>) -> Result<(), DatabaseError> + Send,
    ) -> Result<usize, ProtocolError> {
        let sender = &delivery.message.sender;
        let text = format!(
            "[Agent {} | project {} | room {}]\n{}",
            sender.display_name,
            sender.repository_label.as_deref().unwrap_or("unassigned"),
            delivery.message.room_id,
            summary.unwrap_or(&delivery.message.body)
        );
        let now = timestamp(self.inner.clock.now_utc())?;
        let queued=self.inner.database.transaction(|tx|{
            authorize(tx)?;
            let changed=tx.execute("UPDATE agent_hub_deliveries SET acknowledged_at=$1 WHERE delivery_id=$2 AND recipient_agent_id=$3 AND acknowledged_at IS NULL
                AND EXISTS (SELECT 1 FROM agent_hub_room_members rm JOIN agent_hub_rooms r ON rm.room_id=r.room_id WHERE rm.agent_id=$3 AND r.room_id=$4 AND r.space='private' AND r.archived_at IS NULL)",
                crate::database::params![now,delivery.delivery_id,relay_id,delivery.message.room_id])?;
            if changed==0 {return Err(inbox::changed().into())}
            let mut count=0;
            for chat in chats {
                if tx.query_row("SELECT 1 FROM telegram_sketch_owners WHERE chat_id=$1 FOR SHARE",[chat],|_|Ok(())).optional()?.is_none(){continue;}
                count+=1;
                let id = queue_text(tx,*chat,&text,&now)?;
                tx.execute("INSERT INTO telegram_agent_routes(outbox_id,chat_id,room_id,hub_message)
                       VALUES($1,$2,$3,(SELECT message_id FROM telegram_hub_origins WHERE message_id=$4))",
                    crate::database::params![id, *chat, delivery.message.room_id,delivery.message.message_id])?;
                tx.execute("INSERT INTO telegram_codex_routes(history_id,owner_uid,thread_id,hub_message)
                      SELECT h.history_id,o.owner_uid,o.thread_id,o.message_id FROM telegram_history h
                      JOIN telegram_agent_routes a USING(outbox_id) JOIN telegram_hub_origins o ON o.message_id=a.hub_message
                      WHERE h.outbox_id=$1 AND h.chat_id=h.owner_chat",[id])?;
            }
            tx.execute("DELETE FROM telegram_agent_routes WHERE outbox_id IN (SELECT outbox_id FROM telegram_agent_routes ORDER BY outbox_id DESC OFFSET $1)",[AGENT_INBOX_MAX_ROWS])?;
            if count==0 && !chats.is_empty(){return Err(inbox::changed().into())}
            Ok(count)
        }).map_err(database_error)?;
        self.inner.delivery_wake.notify_one();
        Ok(queued)
    }

    pub(crate) fn claim_hub(&self, revision: u32, key: &str) -> Result<bool, ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        self.inner.database.transaction(|tx|{
            Ok(tx.execute("UPDATE agent_runtime_session SET status='running',active_request_id=$1,last_error=NULL,updated_at=$2
                WHERE singleton=1 AND active_request_id IS NULL AND EXISTS (SELECT 1 FROM agent_runtime_settings WHERE enabled AND revision=$3)",
                crate::database::params![key,now,revision])?==1)
        }).map_err(database_error)
    }

    // Claim a turn before starting a provider. Interrupted instructions may
    // have had side effects and must never be automatically run a second time.
    pub fn claim_turn(
        &self,
        revision: u32,
        inbox: Option<i64>,
        notification: Option<i64>,
    ) -> Result<bool, ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        let key = match (inbox, notification) {
            (Some(id), None) => format!("telegram-{id}"),
            (None, Some(id)) => format!("notification-{id}"),
            _ => return Err(telegram_unavailable("Invalid request identity.")),
        };
        self.inner.database.transaction(|tx|{
            let valid=tx.query_row("SELECT revision FROM agent_runtime_settings WHERE singleton=1 AND enabled FOR UPDATE",[],|row|row.get::<_,u32>(0)).optional()?;
            if valid!=Some(revision){return Ok(false)}
            let pending = if let Some(id)=inbox {
                tx.execute("UPDATE telegram_agent_inbox SET attempts=attempts+1,processed_at=$1 WHERE inbox_id=$2 AND processed_at IS NULL",crate::database::params![now,id])?
            }else{
                tx.execute("UPDATE agent_runtime_notifications SET claimed=true
                    WHERE notification_id=$1 AND ask_agent AND NOT claimed AND ready_at<=$2",
                    crate::database::params![notification, now])?
            };
            if pending==0 {return Ok(false)}
            if tx.execute("UPDATE agent_runtime_session SET status='running',active_request_id=$1,event_cursor=GREATEST(event_cursor,COALESCE($2,event_cursor)),last_error=NULL,updated_at=$3 WHERE singleton=1 AND active_request_id IS NULL",crate::database::params![key,notification,now])?==0 {
                return Err(DatabaseError::Domain(telegram_unavailable("Another turn is active.")))
            }
            Ok(true)
        }).map_err(database_error)
    }

    pub(crate) fn finish_turn(
        &self,
        session_id: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        let status = if error.is_some() { "failed" } else { "waiting" };
        self.inner.database.transaction(|tx|{
            let active=tx.query_row("SELECT active_request_id FROM agent_runtime_session WHERE singleton=1 FOR UPDATE",[],
                |r|r.get::<_,Option<String>>(0))?;
            if let Some(id)=active.as_deref().and_then(|k|k.strip_prefix("repository-")).and_then(|id|id.parse::<i64>().ok()){
                if error.is_none(){
                    tx.execute("DELETE FROM telegram_repository_inbox WHERE seq=$1",[id])?;
                }else{
                    tx.execute("UPDATE telegram_repository_inbox SET interrupted=true WHERE seq=$1",[id])?;
                }
            }
            tx.execute("UPDATE agent_runtime_session SET provider_session_id=COALESCE($1,provider_session_id),status=$2,active_request_id=NULL,last_error=$3,updated_at=$4 WHERE singleton=1 AND active_request_id IS NOT NULL",crate::database::params![session_id,status,error,now])?;
            Ok(())
        }).map_err(database_error)
    }

    pub fn mark_agent_message_processed(&self, inbox_id: i64) -> Result<(), ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        self.inner
            .database
            .call(move |connection| {
                connection.execute(
                    "UPDATE telegram_agent_inbox
                     SET processed_at=$1,last_error=NULL
                     WHERE inbox_id=$2",
                    crate::database::params![now, inbox_id],
                )?;
                Ok(())
            })
            .map_err(database_error)
    }

    pub async fn download_agent_media(
        &self,
        message: &TelegramAgentMessage,
        owner_uid: u32,
    ) -> Result<AgentMedia, ProtocolError> {
        if message.media.is_empty() {
            return Ok(AgentMedia {
                files: Vec::new(),
                _directory: None,
            });
        }
        let http = self
            .inner
            .http
            .as_ref()
            .ok_or_else(|| telegram_unavailable("Telegram bot unavailable."))?;
        let directory = tempfile::Builder::new()
            .prefix("devcoordinator2-telegram-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .map_err(|_| telegram_unavailable("Telegram media storage is unavailable."))?;
        let media_dir = directory.path();
        let mut files = Vec::new();
        for (index, media) in message.media.iter().enumerate() {
            let file = http
                .call(
                    TelegramMethod::GetFile,
                    json!({"file_id": media.file_id}),
                    FILE_TIMEOUT,
                )
                .await
                .map_err(|_| telegram_unavailable("Telegram media metadata is unavailable."))?;
            let file_path = file
                .get("file_path")
                .and_then(Value::as_str)
                .ok_or_else(|| telegram_unavailable("Telegram media metadata is invalid."))?;
            let bytes = http
                .download(file_path, FILE_TIMEOUT)
                .await
                .map_err(|_| telegram_unavailable("Telegram media download is unavailable."))?;
            if bytes.len() as u64 > AGENT_MEDIA_MAX_BYTES {
                return Err(telegram_unavailable(
                    "Telegram media exceeds the configured bound.",
                ));
            }
            let extension = Path::new(file_path)
                .extension()
                .and_then(|value| value.to_str())
                .filter(|value| {
                    value.len() <= 16 && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
                .unwrap_or("bin");
            let path = media_dir.join(format!("{}-{index}.{extension}", message.inbox_id));
            let mut output = std::fs::OpenOptions::new()
                .create_new(true)
                .mode(0o600)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
                .map_err(|_| telegram_unavailable("Telegram media storage is unavailable."))?;
            use std::io::Write;
            output
                .write_all(&bytes)
                .map_err(|_| telegram_unavailable("Telegram media storage is unavailable."))?;
            ensure_private_owner(&path, owner_uid)?;
            files.push(TelegramAgentMediaFile {
                kind: media.kind.clone(),
                content_type: media.content_type.clone(),
                path,
                byte_size: bytes.len() as u64,
            });
        }
        ensure_private_owner(media_dir, owner_uid)?;
        Ok(AgentMedia {
            files,
            _directory: Some(directory),
        })
    }

    fn ingest_agent_message(&self, message: &TelegramAgentMessage) -> Result<(), ProtocolError> {
        let media = serde_json::to_string(&message.media)
            .map_err(|_| telegram_unavailable("Telegram message is invalid."))?;
        let raw = serde_json::to_string(&message.raw)
            .map_err(|_| telegram_unavailable("Telegram message is invalid."))?;
        if raw.len() > AGENT_RAW_MESSAGE_MAX_BYTES {
            return Err(telegram_unavailable("Telegram message is too large."));
        }
        let created_at = message.created_at.clone();
        let message = message.clone();
        self.inner
            .database
            .transaction(move |transaction| {
                let context = match sketch_replies::bind(transaction, &message)? {
                    sketch_replies::Route::Skip => return Ok(()),
                    sketch_replies::Route::Ordinary => None,
                    sketch_replies::Route::Sketch(binding) => Some(binding),
                };
                let inserted=transaction.execute(
                    "INSERT INTO telegram_agent_inbox(
                       update_id,chat_id,message_id,sender_id,chat_type,chat_label,sender_label,
                       text,caption,raw_json,media_json,reply_to_message_id,created_at,attempts,last_error,sketch_context)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,0,NULL,$14::jsonb)
                     ON CONFLICT(update_id) DO NOTHING",
                    crate::database::params![
                        message.update_id,
                        message.chat_id,
                        message.message_id,
                        message.sender_id,
                        message.chat_type,
                        message.chat_label,
                        message.sender_label,
                        message.text,
                        message.caption,
                        raw,
                        media,
                        message.reply_to_message_id,
                        created_at,
                        context,
                    ],
                )?;
                if inserted==1{ history::received(transaction, &message)?; }
                transaction.execute(
                    "DELETE FROM telegram_agent_inbox
                     WHERE inbox_id IN (
                       SELECT inbox_id FROM telegram_agent_inbox
                       WHERE processed_at IS NOT NULL
                         AND NOT EXISTS (SELECT 1 FROM agent_runtime_session
                            WHERE active_request_id='telegram-' || inbox_id::text)
                       ORDER BY inbox_id
                       LIMIT GREATEST((SELECT count(*) FROM telegram_agent_inbox)-$1,0)
                     )",
                    [i64::from(AGENT_INBOX_MAX_ROWS)],
                )?;
                Ok(())
            })
            .map_err(database_error)?;
        self.inner.agent_wake.notify_one();
        self.inner.delivery_wake.notify_one();
        Ok(())
    }

    pub async fn poll_once(&self) -> Result<u32, ProtocolError> {
        self.poll_batch(25, POLL_TIMEOUT, false).await
    }

    async fn poll_batch(
        &self,
        wait_seconds: u64,
        timeout: StdDuration,
        direct: bool,
    ) -> Result<u32, ProtocolError> {
        let Some(http) = self.inner.http.as_ref() else {
            return Ok(0);
        };
        let offset = self.inner.update_offset.load(Ordering::Acquire);
        let updates = http
            .call(
                TelegramMethod::GetUpdates,
                json!({
                    "timeout": wait_seconds,
                    "limit": 8,
                    "offset": offset,
                    "allowed_updates": ["message"],
                }),
                timeout,
            )
            .await
            .map_err(|_| telegram_unavailable("Telegram polling is unavailable."))?;
        let polled_at = timestamp(self.inner.clock.now_utc())?;
        self.inner
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_poll_at = Some(polled_at);
        let updates = updates
            .as_array()
            .ok_or_else(|| telegram_unavailable("Telegram polling returned an invalid result."))?;
        let mut handled = 0u32;
        let mut bot = None;
        for update in updates.iter().take(8) {
            let Some(update_id) = update
                .get("update_id")
                .and_then(Value::as_i64)
                .filter(|id| *id >= 0)
            else {
                continue;
            };
            // Edits can still be returned when the previous allowed_updates
            // filter was broader. Never replay a command or a choice on edit.
            if let Some(message) = update.get("message").and_then(Value::as_object)
                && let Some(chat) = message.get("chat").and_then(Value::as_object)
            {
                let chat_id = chat.get("id").and_then(Value::as_i64).unwrap_or_default();
                let text = message.get("text").and_then(Value::as_str);
                let caption = message.get("caption").and_then(Value::as_str);
                if chat_id != 0 {
                    let label = ["title", "first_name", "username"]
                        .iter()
                        .filter_map(|key| chat.get(*key).and_then(Value::as_str))
                        .filter(|value| !value.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let sender = message.get("from").and_then(Value::as_object);
                    let sender_label = sender
                        .map(|from| {
                            ["first_name", "last_name", "username"]
                                .iter()
                                .filter_map(|key| from.get(*key).and_then(Value::as_str))
                                .filter(|value| !value.is_empty())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .filter(|value| !value.is_empty());
                    let media = parse_agent_media(message);
                    let agent_label = label.clone();
                    let agent_message = TelegramAgentMessage {
                        inbox_id: 0,
                        update_id,
                        chat_id,
                        message_id: message
                            .get("message_id")
                            .and_then(Value::as_i64)
                            .unwrap_or(update_id),
                        sender_id: sender.and_then(|from| from.get("id").and_then(Value::as_i64)),
                        chat_type: chat
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_owned(),
                        chat_label: (!agent_label.is_empty()).then_some(agent_label),
                        sender_label,
                        text: text.map(str::to_owned),
                        caption: caption.map(str::to_owned),
                        raw: Value::Object(message.clone()),
                        media,
                        sketch_context: None,
                        reply_to_message_id: message
                            .get("reply_to_message")
                            .and_then(Value::as_object)
                            .and_then(|reply| reply.get("message_id").and_then(Value::as_i64)),
                        created_at: timestamp(self.inner.clock.now_utc())?,
                        attempts: 0,
                        last_error: None,
                    };
                    self.route_message(agent_message, &mut bot, direct).await?;
                    handled = handled.saturating_add(1);
                }
            }
            // Do not acknowledge a received update before its local effects succeed.
            self.inner
                .update_offset
                .fetch_max(update_id.saturating_add(1), Ordering::AcqRel);
            self.persist_update_cursor(update_id.saturating_add(1))?;
        }
        Ok(handled)
    }

    fn handle_message(&self, chat_id: i64, text: &str, label: &str) -> Result<(), ProtocolError> {
        if text == "/start" {
            let code = self.issue_link_code(chat_id, label)?;
            self.enqueue(
                chat_id,
                &format!(
                    "DevCoordinator2: link code {code} (valid 15 minutes). An administrator links it to your account."
                ),
            )
        } else if text == "/stop" {
            self.inner
                .database
                .transaction(move |transaction| {
                    transaction.execute(
                        "DELETE FROM telegram_agent_routes WHERE chat_id=$1",
                        [chat_id],
                    )?;
                    history::forget(transaction, chat_id)?;
                    transaction.execute(
                        "DELETE FROM telegram_agent_inbox WHERE chat_id=$1 OR sender_id=$1",
                        [chat_id],
                    )?;
                    transaction
                        .execute("DELETE FROM telegram_outbox WHERE chat_id=$1", [chat_id])?;
                    transaction.execute(
                        "DELETE FROM telegram_sketch_albums WHERE chat_id=$1",
                        [chat_id],
                    )?;
                    transaction.execute(
                        "DELETE FROM telegram_subscriptions WHERE chat_id=$1",
                        [chat_id],
                    )?;
                    transaction
                        .execute("DELETE FROM telegram_chats WHERE chat_id=$1", [chat_id])?;
                    Ok(())
                })
                .map_err(database_error)?;
            self.enqueue(chat_id, "DevCoordinator2: unlinked; no more notifications.")
        } else {
            Ok(())
        }
    }

    pub async fn deliver_once(&self) -> Result<u32, ProtocolError> {
        self.deliver_batch(OUTBOX_BATCH, SEND_TIMEOUT, false).await
    }

    async fn deliver_batch(
        &self,
        limit: u32,
        timeout: StdDuration,
        direct: bool,
    ) -> Result<u32, ProtocolError> {
        let now_value = self.inner.clock.now_utc();
        let now = timestamp(now_value)?;
        let cutoff = timestamp(now_value - Duration::seconds(OUTBOX_MAX_AGE_SECONDS))?;
        let rows = self
            .blocking(direct, move |service| {
                service
                    .inner
                    .database
                    .transaction(|transaction| {
                        files::expire(transaction, &now, &cutoff)?;
                        transaction.execute(
                            "DELETE FROM telegram_outbox WHERE created_at<$1 OR attempts>=$2",
                            crate::database::params![cutoff, OUTBOX_MAX_ATTEMPTS],
                        )?;
                        transaction.execute(
                            "DELETE FROM telegram_sketch_reply_routes r
                             WHERE telegram_message_id IS NULL AND NOT EXISTS
                              (SELECT 1 FROM telegram_outbox o WHERE o.message_id=r.outbox_id)",
                            [],
                        )?;
                        Ok(())
                    })
                    .map_err(database_error)?;
                let rows = service
                    .inner
                    .database
                    .read(move |connection| {
                        let mut statement = connection.prepare(
                    "SELECT o.message_id,o.chat_id,o.text,o.attempts,a.pending_outbox_id IS NOT NULL,
                         EXISTS (SELECT 1 FROM telegram_sketch_reply_routes r WHERE r.outbox_id=o.message_id),
                         o.subscriber_bindings IS NOT NULL, o.file_transfer_id
                     FROM telegram_outbox o LEFT JOIN telegram_sketch_albums a ON a.pending_outbox_id=o.message_id
                     WHERE o.notification_id IS NULL AND (o.subscriber_bindings IS NULL OR o.agent_approved)
                     AND o.next_attempt_at<=$1 ORDER BY o.message_id LIMIT $2",
                        )?;
                        Ok(statement
                            .query_map(crate::database::params![now, limit], |row| {
                                Ok(OutboxRow {
                                    message_id: row.get(0)?,
                                    chat_id: row.get(1)?,
                                    text: row.get(2)?,
                                    attempts: row.get(3)?,
                                    sketch_album: row.get(4)?,
                                    sketch_reply: row.get(5)?,
                                    subscriber: row.get(6)?,
                                    file_transfer: row.get(7)?,
                                })
                            })?
                            .collect::<Result<Vec<_>, _>>()?)
                    })
                    .map_err(database_error)?;
                Ok(rows)
            })
            .await?;
        let Some(http) = self.inner.http.as_ref() else {
            return Ok(0);
        };
        let mut delivered = 0u32;
        for row in rows {
            if let Some(id) = row.file_transfer {
                if self
                    .deliver_file(id, &row, http.as_ref(), timeout, direct)
                    .await?
                {
                    delivered = delivered.saturating_add(1);
                }
                continue;
            }
            let result = if row.sketch_album {
                let Some(result) = self
                    .send_sketch_album(&row, http.as_ref(), timeout, direct)
                    .await?
                else {
                    continue;
                };
                result
            } else {
                if row.subscriber
                    && !self
                        .blocking(direct, move |service| {
                            service.claim_notification_delivery(row.message_id, timeout)
                        })
                        .await?
                {
                    continue;
                }
                if row.sketch_reply
                    && !self
                        .blocking(direct, move |service| {
                            service.claim_design_delivery(row.message_id, row.chat_id, timeout)
                        })
                        .await?
                {
                    continue;
                }
                http.call(
                    TelegramMethod::SendMessage,
                    json!({"chat_id": row.chat_id, "text": row.text}),
                    if direct {
                        timeout.min(StdDuration::from_secs(3))
                    } else {
                        timeout
                    },
                )
                .await
                .and_then(|sent| {
                    if row.sketch_reply
                        && (sent["message_id"].as_i64().is_none_or(|id| id <= 0)
                            || sent.get("chat").is_some_and(|chat| {
                                chat["id"] != row.chat_id || chat["type"] != "private"
                            }))
                    {
                        return Err(TelegramHttpError::InvalidResponse);
                    }
                    Ok(sent)
                })
            };
            if let Ok(sent) = result {
                let telegram_id = sent.get("message_id").and_then(Value::as_i64);
                let message_id = row.message_id;
                self.blocking(direct, move |service| {
                    service
                        .inner
                        .database
                        .transaction(move |transaction| {
                            history::sent(transaction, message_id, row.chat_id, &sent)?;
                            if row.sketch_album {
                                transaction.execute(
                                    "UPDATE telegram_sketch_albums SET pending_outbox_id=NULL, message_ids=$1::jsonb
                                     WHERE pending_outbox_id=$2",
                                    crate::database::params![sent.to_string(),message_id])?;
                            } else if let Some(sent_id)=telegram_id {
                                if row.sketch_reply {
                                    transaction.execute("UPDATE telegram_sketch_reply_routes SET telegram_message_id=$1 WHERE outbox_id=$2",crate::database::params![sent_id,message_id])?;
                                } else {
                                    transaction.execute("UPDATE telegram_agent_routes SET telegram_message_id=$1 WHERE outbox_id=$2",crate::database::params![sent_id,message_id])?;
                                }
                            }
                            transaction.execute(
                                "DELETE FROM telegram_outbox WHERE message_id=$1",
                                [message_id],
                            )?;
                            Ok(())
                        })
                        .map_err(database_error)
                })
                .await?;
                delivered = delivered.saturating_add(1);
            } else {
                let attempts = row.attempts.saturating_add(1);
                let shift = attempts.min(31);
                let delay = (1i64 << shift).min(300);
                let retry_at = timestamp(now_value + Duration::seconds(delay))?;
                let message_id = row.message_id;
                self.blocking(direct, move |service| {
                    service
                        .inner
                        .database
                        .transaction(move |transaction| {
                            transaction.execute(
                                "UPDATE telegram_outbox SET attempts=$1,next_attempt_at=$2,\
                             last_error='telegram request failed' WHERE message_id=$3",
                                crate::database::params![attempts, retry_at, message_id],
                            )?;
                            Ok(())
                        })
                        .map_err(database_error)
                })
                .await?;
            }
        }
        Ok(delivered)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        direct: bool,
        work: impl FnOnce(Self) -> Result<T, ProtocolError> + Send + 'static,
    ) -> Result<T, ProtocolError> {
        let service = self.clone();
        if direct {
            return work(service);
        }
        tokio::task::spawn_blocking(move || crate::database::maintenance_context(|| work(service)))
            .await
            .map_err(|_| telegram_unavailable("Telegram persistence is unavailable."))?
    }

    pub fn update_cursor(&self) -> String {
        self.inner.update_offset.load(Ordering::Acquire).to_string()
    }

    fn persist_update_cursor(&self, offset: i64) -> Result<(), ProtocolError> {
        self.inner
            .database
            .call(move |connection| {
                connection.execute(
                    "UPDATE agent_runtime_session
                     SET telegram_update_offset=GREATEST(telegram_update_offset,$1)
                     WHERE singleton=1",
                    [offset],
                )?;
                Ok(())
            })
            .map_err(database_error)
    }
    pub fn resume_updates(&self, cursor: Option<&str>) -> Result<(), ProtocolError> {
        if let Some(cursor) = cursor {
            let offset = cursor
                .parse::<i64>()
                .ok()
                .filter(|value| *value >= 0)
                .ok_or_else(|| telegram_unavailable("Telegram update cursor is invalid."))?;
            self.inner.update_offset.fetch_max(offset, Ordering::AcqRel);
        }
        Ok(())
    }

    /// Runs on a dedicated maintenance worker. Network I/O and its native
    /// persistence handoffs never use the request runtime's blocking pool.
    pub fn maintenance_step(&self, poll: bool, budget: StdDuration) -> Result<u32, ProtocolError> {
        if !self.configured() {
            return Ok(0);
        }
        let started = std::time::Instant::now();
        if !poll
            && let Some(source) = &self.installer
            && let Err(error) = source.import(self)
        {
            tracing::warn!(code=%error.code, "installation diagnostic review will retry");
        }
        let budget = budget.saturating_sub(started.elapsed());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .map_err(|_| telegram_unavailable("Telegram worker unavailable."))?;
        let result = runtime.block_on(async {
            let work = async {
                if poll {
                    // Telegram can hold a rapid repeat at the same offset for
                    // three seconds even with timeout=0. Allow the remainder
                    // of the four-second step for the HTTP round trip.
                    self.poll_batch(3, budget, true).await
                } else {
                    self.deliver_batch(
                        1,
                        budget.saturating_sub(StdDuration::from_millis(250)),
                        true,
                    )
                    .await
                }
            };
            tokio::time::timeout(budget, work)
                .await
                .map_err(|_| telegram_unavailable("Telegram step timed out."))?
        });
        let message = if poll {
            "telegram polling unavailable"
        } else {
            "telegram delivery unavailable"
        };
        let mut status = self
            .inner
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if result.is_err() {
            status.last_error = Some(message.into());
        } else if status.last_error.as_deref() == Some(message) {
            status.last_error = None;
        }
        result
    }

    pub fn delivery_signal(&self) -> Arc<Notify> {
        self.inner.delivery_wake.clone()
    }
}

struct OutboxRow {
    message_id: i64,
    chat_id: i64,
    text: String,
    attempts: u32,
    sketch_album: bool,
    sketch_reply: bool,
    subscriber: bool,
    file_transfer: Option<i64>,
}

fn read_private_token(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .ok()?;
    let before = fstat(&descriptor).ok()?;
    let effective_uid = rustix::process::geteuid().as_raw();
    if before.st_mode & libc::S_IFMT != libc::S_IFREG
        || before.st_size <= 0
        || before.st_size as u64 > TOKEN_MAX_BYTES
        || before.st_nlink != 1
        || before.st_mode & 0o777 != 0o600
        || (before.st_uid != 0 && before.st_uid != effective_uid)
    {
        return None;
    }
    let mut file = std::fs::File::from(descriptor);
    let mut bytes = Vec::with_capacity(before.st_size as usize);
    (&mut file)
        .take(TOKEN_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let after = file.metadata().ok()?;
    // rustix uses the native dev_t/nanosecond types; MetadataExt normalizes them.
    let before_device: u64 = before.st_dev as _;
    let before_modified_nanoseconds: u64 = before.st_mtime_nsec as _;
    let before_changed_nanoseconds: u64 = before.st_ctime_nsec as _;
    if after.dev() != before_device
        || after.ino() != before.st_ino
        || after.size() != before.st_size as u64
        || after.mtime() != before.st_mtime
        || u64::try_from(after.mtime_nsec()).ok() != Some(before_modified_nanoseconds)
        || after.ctime() != before.st_ctime
        || u64::try_from(after.ctime_nsec()).ok() != Some(before_changed_nanoseconds)
        || bytes.len() as u64 != before.st_size as u64
    {
        return None;
    }
    let token = std::str::from_utf8(&bytes).ok()?.trim();
    if token.is_empty()
        || token.chars().count() > TOKEN_MAX_CHARS
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
    {
        return None;
    }
    Some(token.into())
}

fn ensure_private_owner(path: &Path, owner_uid: u32) -> Result<(), ProtocolError> {
    if owner_uid == 0 || !path.is_absolute() {
        return Err(telegram_unavailable(
            "Telegram media storage is unavailable.",
        ));
    }
    if std::fs::symlink_metadata(path)
        .map(|metadata| metadata.uid() == owner_uid)
        .unwrap_or(false)
    {
        return Ok(());
    }
    if rustix::process::geteuid().as_raw() != 0 {
        return Err(telegram_unavailable(
            "Telegram media storage is unavailable.",
        ));
    }
    std::os::unix::fs::chown(path, Some(owner_uid), None)
        .map_err(|_| telegram_unavailable("Telegram media storage is unavailable."))?;
    Ok(())
}

fn telegram_chat_row(row: &crate::database::Row<'_>) -> crate::database::Result<TelegramChat> {
    Ok(TelegramChat {
        chat_id: row.get(0)?,
        email: row.get(1)?,
        label: row.get(2)?,
        linked_at: row.get(3)?,
        subscriptions: Vec::new(),
    })
}

fn parse_agent_media(message: &serde_json::Map<String, Value>) -> Vec<TelegramAgentMedia> {
    let mut media = Vec::new();
    if let Some(photo) = message.get("photo").and_then(Value::as_array)
        && let Some(item) = photo.last().and_then(Value::as_object)
        && let Some(value) = media_item("photo", item)
    {
        media.push(value);
    }
    for kind in [
        "audio",
        "video",
        "voice",
        "document",
        "animation",
        "sticker",
        "video_note",
    ] {
        if let Some(item) = message.get(kind).and_then(Value::as_object)
            && let Some(value) = media_item(kind, item)
            && !media.iter().any(|file| file.file_id == value.file_id)
        {
            media.push(value);
        }
    }
    media
}

fn media_item(kind: &str, item: &serde_json::Map<String, Value>) -> Option<TelegramAgentMedia> {
    let file_id = item.get("file_id").and_then(Value::as_str)?.trim();
    if file_id.is_empty() || file_id.len() > 512 || file_id.chars().any(char::is_control) {
        return None;
    }
    let u32_value = |key: &str| {
        item.get(key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    Some(TelegramAgentMedia {
        kind: kind.to_owned(),
        file_id: file_id.to_owned(),
        file_unique_id: item
            .get("file_unique_id")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
            })
            .map(str::to_owned),
        file_name: item
            .get("file_name")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty() && value.len() <= 255 && !value.chars().any(char::is_control)
            })
            .map(str::to_owned),
        content_type: item
            .get("mime_type")
            .and_then(Value::as_str)
            .filter(|value| {
                !value.is_empty() && value.len() <= 160 && !value.chars().any(char::is_control)
            })
            .map(str::to_owned),
        file_size: item.get("file_size").and_then(Value::as_u64),
        width: u32_value("width"),
        height: u32_value("height"),
        duration: u32_value("duration"),
    })
}

fn agent_message_row(row: &Row<'_>) -> crate::database::Result<TelegramAgentMessage> {
    let raw_json: String = row.get(10)?;
    let raw = serde_json::from_str(&raw_json)
        .map_err(|error| crate::database::Error::decode(10, error.to_string()))?;
    let media_json: String = row.get(11)?;
    let media = serde_json::from_str(&media_json)
        .map_err(|error| crate::database::Error::decode(11, error.to_string()))?;
    Ok(TelegramAgentMessage {
        inbox_id: row.get(0)?,
        update_id: row.get(1)?,
        chat_id: row.get(2)?,
        message_id: row.get(3)?,
        sender_id: row.get(4)?,
        chat_type: row.get(5)?,
        chat_label: row.get(6)?,
        sender_label: row.get(7)?,
        text: row.get(8)?,
        caption: row.get(9)?,
        raw,
        media,
        reply_to_message_id: row.get(12)?,
        sketch_context: row
            .get::<_, Option<String>>(16)?
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|error| crate::database::Error::decode(16, error.to_string()))?,
        created_at: row.get(13)?,
        attempts: row.get(14)?,
        last_error: row.get(15)?,
    })
}

fn timestamp(value: OffsetDateTime) -> Result<String, ProtocolError> {
    value.format(ISO_FORMAT).map_err(|_| {
        ProtocolError::new(
            ErrorCode::InternalError,
            "Telegram timestamp generation failed.",
        )
    })
}

fn upper_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(char::from(DIGITS[usize::from(byte >> 4)]));
        result.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    result
}

fn telegram_unavailable(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::InternalError, message)
}

fn database_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        _ => ProtocolError::new(ErrorCode::InternalError, "Telegram state is unavailable."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::TempDir;
    use time::macros::datetime;

    mod alerts;
    mod context;
    mod design;
    mod history;
    mod wake;

    // The test provider invokes the real inbox client in a child process.
    // No ambient daemon, credentials or Telegram connection is used.
    fn attach_inbox_client(home: &Path) {
        symlink(std::env::current_exe().unwrap(), home.join("inbox-cli")).unwrap();
    }
    #[test]
    fn provider_inbox_request() {
        if std::env::var_os("DEVCOORDINATOR2_TEST_INBOX_CHILD").is_none() {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let request = |v: Value| rt.block_on(crate::agent_runtime::channel::request(v));
        let input = fs::read_to_string(home.join("prompt")).unwrap();
        let mut results = vec![];
        if input.contains("A private Agent hub room sent a message") {
            let item: Value = serde_json::from_str(input.lines().last().unwrap()).unwrap();
            for field in ["room_name", "room_id", "message_id", "handle", "agent_id"] {
                assert!(
                    item[field].as_str().is_some_and(|s| !s.is_empty()),
                    "missing {field}"
                );
            }
            if item["message"] == "second" {
                // Leave this one for the provider's final text to relay.
                return;
            }
            let receipt = request(json!({"op":"hub","id":item["id"],"forward":true})).unwrap();
            assert_eq!(receipt["queued"], 1);
        } else if home.join("relay").is_file() {
            let receipt = request(json!({"op":"act","action":{"forward":true}})).unwrap();
            assert_eq!(receipt["delivery"]["state"], "posted");
        } else if home.join("busy").is_file() {
            let list = request(json!({})).unwrap();
            assert_eq!(list["messages"].as_array().unwrap().len(), 2);
            let id = &list["messages"][0]["id"];
            let opened = request(json!({"op":"open","id":id})).unwrap();
            assert_eq!(opened["user"]["caption"], "Read now");
            let path = opened["user"]["attachments"][0]["path"].as_str().unwrap();
            assert!(Path::new(path).is_file());
            fs::write(home.join("media-path"), path).unwrap();
            let read = request(
                json!({"op":"act","id":id,"action":{"mark_read":true,"reply":"Caught up."}}),
            )
            .unwrap();
            assert_eq!(read["read"], true);
            assert!(request(json!({"op":"act","id":id,"action":{"mark_read":true}})).is_err());
            let item = &list["diagnostics"][0];
            assert_eq!(item["kind"], "alert.opened");
            let read =
                request(json!({"op":"diagnostic","id":item["id"],"version":item["version"]}))
                    .unwrap();
            assert_eq!(read["read"], true);
            let remaining = request(json!({})).unwrap();
            assert_eq!(remaining["messages"].as_array().unwrap().len(), 1);
            assert_eq!(remaining["diagnostics"], json!([]));
            fs::write(home.join("caught-up"), "ok").unwrap();
        } else if let Ok(data) = fs::read(home.join("actions")) {
            for action in serde_json::from_slice::<Vec<Value>>(&data).unwrap() {
                let result = request(action);
                results.push(result.unwrap_or_else(|_| json!({"error":true})));
            }
        }
        fs::write(home.join("results"), json!(results).to_string()).unwrap();
    }

    #[derive(Default)]
    struct FakeHttpState {
        updates: Vec<Value>,
        sent: Vec<Value>,
        fail_sends: u32,
        fail_polls: u32,
        poll_offsets: Vec<i64>,
        poll_timeouts: Vec<(u64, StdDuration)>,
        albums: Vec<(i64, Vec<TelegramSketch>)>,
    }

    #[derive(Default)]
    struct FakeHttp {
        state: Mutex<FakeHttpState>,
    }

    impl FakeHttp {
        fn push_update(&self, update: Value) {
            self.state
                .lock()
                .expect("fake HTTP state")
                .updates
                .push(update);
        }

        fn fail_sends(&self, count: u32) {
            self.state.lock().expect("fake HTTP state").fail_sends = count;
        }

        fn sent(&self) -> Vec<Value> {
            self.state.lock().expect("fake HTTP state").sent.clone()
        }
    }

    impl TelegramHttp for FakeHttp {
        fn send_media_group(
            &self,
            chat_id: i64,
            items: Vec<TelegramSketch>,
            _timeout: StdDuration,
        ) -> TelegramHttpFuture<'_> {
            Box::pin(async move {
                let mut state = self.state.lock().unwrap();
                if state.fail_sends > 0 {
                    state.fail_sends -= 1;
                    return Err(TelegramHttpError::Rejected);
                }
                state.albums.push((chat_id, items));
                let offset = state.albums.len() * 100;
                Ok(Value::Array(
                    (1..=3)
                        .map(|pos| {
                            json!({
                                "message_id":offset+pos,"chat":{"type":"private","id":chat_id}
                            })
                        })
                        .collect(),
                ))
            })
        }
        fn download<'a>(
            &'a self,
            path: &'a str,
            _timeout: StdDuration,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramHttpError>> + Send + 'a>> {
            assert_eq!(path, "agent/test.bin");
            Box::pin(async { Ok(b"media".to_vec()) })
        }

        fn call<'a>(
            &'a self,
            method: TelegramMethod,
            payload: Value,
            timeout: StdDuration,
        ) -> TelegramHttpFuture<'a> {
            Box::pin(async move {
                let mut state = self.state.lock().expect("fake HTTP state");
                match method {
                    TelegramMethod::GetMe => {
                        Ok(json!({"id":451,"username":"AlphaBot","is_bot":true}))
                    }
                    TelegramMethod::GetUpdates => {
                        if state.fail_polls > 0 {
                            state.fail_polls -= 1;
                            return Err(TelegramHttpError::Unavailable);
                        }
                        let offset = payload
                            .get("offset")
                            .and_then(Value::as_i64)
                            .unwrap_or_default();
                        state.poll_offsets.push(offset);
                        state
                            .poll_timeouts
                            .push((payload["timeout"].as_u64().unwrap(), timeout));
                        Ok(Value::Array(
                            state
                                .updates
                                .iter()
                                .filter(|update| {
                                    update
                                        .get("update_id")
                                        .and_then(Value::as_i64)
                                        .is_some_and(|id| id >= offset)
                                })
                                .cloned()
                                .collect(),
                        ))
                    }
                    TelegramMethod::SendMessage => {
                        if state.fail_sends > 0 {
                            state.fail_sends -= 1;
                            Err(TelegramHttpError::Rejected)
                        } else {
                            state.sent.push(payload);
                            Ok(json!({"message_id": state.sent.len()}))
                        }
                    }
                    TelegramMethod::GetFile => Ok(json!({"file_path": "agent/test.bin"})),
                }
            })
        }
    }

    struct TestClock(Mutex<OffsetDateTime>);

    impl TestClock {
        fn new() -> Self {
            Self(Mutex::new(datetime!(2026-09-03 12:00 UTC)))
        }

        fn advance(&self, seconds: i64) {
            let mut now = self.0.lock().expect("test clock");
            *now += Duration::seconds(seconds);
        }
    }

    impl Clock for TestClock {
        fn now_utc(&self) -> OffsetDateTime {
            *self.0.lock().expect("test clock")
        }
    }

    struct TestRandom;

    impl RandomSource for TestRandom {
        fn fill(&self, destination: &mut [u8]) -> Result<(), getrandom::Error> {
            for (target, value) in destination.iter_mut().zip([0xab, 0xcd, 0xef].into_iter()) {
                *target = value;
            }
            Ok(())
        }
    }

    struct World {
        _temporary: TempDir,
        database: Database,
        clock: Arc<TestClock>,
        http: Arc<FakeHttp>,
        service: TelegramService,
    }

    impl World {
        fn new() -> Self {
            let temporary = tempfile::tempdir().expect("temporary directory");
            let database =
                Database::open(temporary.path().join("authority.sqlite3")).expect("database");
            let clock = Arc::new(TestClock::new());
            let http = Arc::new(FakeHttp::default());
            let service = TelegramService::with_dependencies(
                database.clone(),
                Some(http.clone()),
                clock.clone(),
                Arc::new(TestRandom),
            );
            Self {
                _temporary: temporary,
                database,
                clock,
                http,
                service,
            }
        }

        fn link_admin(&self, chat_id: i64) {
            self.database.call(|db|{
                db.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES ('owner','owner@example.test',1,'2026-01-01T00:00:00Z','fixture')",[])?;
                Ok(())
            }).unwrap();
            let code = self.service.issue_link_code(chat_id, "Owner").unwrap();
            self.service.link(&code, "owner@example.test").unwrap();
        }

        fn subscription(chat_id: i64, scope: &str) -> TelegramSubscriptionParams {
            TelegramSubscriptionParams {
                chat_id,
                scope: scope.into(),
            }
        }

        fn outbox_count(&self) -> u32 {
            self.database
                .read(|connection| {
                    Ok(connection
                        .query_row("SELECT count(*) FROM telegram_outbox", [], |row| row.get(0))?)
                })
                .expect("outbox count")
        }
    }

    #[test]
    fn private_token_requires_exact_regular_owner_and_mode() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let token = temporary.path().join("telegram.token");
        fs::write(&token, "123:SECRET-TOKEN\n").expect("token");
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).expect("token mode");
        assert_eq!(
            read_private_token(&token).as_deref(),
            Some("123:SECRET-TOKEN")
        );

        fs::set_permissions(&token, fs::Permissions::from_mode(0o640)).expect("unsafe mode");
        assert_eq!(read_private_token(&token), None);
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).expect("restore mode");
        let alias = temporary.path().join("telegram-link.token");
        symlink(&token, &alias).expect("token symlink");
        assert_eq!(read_private_token(&alias), None);

        fs::write(&token, "123:bad/token\n").expect("unsafe token bytes");
        assert_eq!(read_private_token(&token), None);
    }

    #[test]
    fn poll_link_subscribe_route_and_delivery_preserve_offset_and_dedup() {
        let world = World::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        world.http.push_update(json!({
            "update_id": 7,
            "message": {
                "chat": {"id": 4242, "type":"private", "first_name": "Dev"},
                "from": {"id": 4242},
                "text": "/start"
            }
        }));
        assert_eq!(
            runtime.block_on(world.service.poll_once()).expect("poll"),
            1
        );
        assert_eq!(
            runtime
                .block_on(world.service.poll_once())
                .expect("repeat poll"),
            0
        );
        assert_eq!(
            runtime
                .block_on(world.service.deliver_once())
                .expect("deliver"),
            1
        );
        let sent = world.http.sent();
        let start_text = sent[0]["text"].as_str().expect("start response");
        assert!(start_text.contains("link code ABCDEF"));

        let linked = world
            .service
            .link("abcdef", "Dev@Example.Test")
            .expect("link");
        assert_eq!(linked.chat_id, 4242);
        assert_eq!(linked.email, "dev@example.test");
        let reused = world
            .service
            .link("ABCDEF", "dev@example.test")
            .expect_err("single use code");
        assert_eq!(reused.code, ErrorCode::ParamsInvalid);
        world
            .database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO users(user_id,email,administrator,created_at,created_by)
                VALUES('viewer','dev@example.test',0,'t','fixture')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by)
                VALUES('viewer','d1','viewer','t','fixture')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        world
            .service
            .subscribe(World::subscription(4242, "deployment:d1"))
            .expect("subscribe");
        let routed = world
            .service
            .enqueue_event(
                &TelegramEvent::new("deployment.failed")
                    .with("deployment_id", "d1")
                    .with("name", "web")
                    .with("source", "worktree")
                    .with("message", "boom"),
            )
            .expect("event");
        // A subscriber without a configured agent gets no automatic alert.
        assert_eq!(routed, 0);
        assert_eq!(
            world
                .service
                .enqueue_event(
                    &TelegramEvent::new("deployment.failed")
                        .with("deployment_id", "d2")
                        .with("name", "other")
                        .with("source", "worktree")
                        .with("message", "boom"),
                )
                .expect("unrelated event"),
            0
        );
        assert_eq!(
            world
                .service
                .enqueue_event(
                    &TelegramEvent::new("test.finished")
                        .with("status", "passed")
                        .with("repository_id", "r1")
                        .with("test", "unit"),
                )
                .expect("passing test"),
            0
        );
        assert_eq!(
            runtime
                .block_on(world.service.deliver_once())
                .expect("deliver"),
            1
        );
        let texts = world
            .http
            .sent()
            .into_iter()
            .filter_map(|message| message["text"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(
            texts
                .iter()
                .any(|text| text.contains("linked to dev@example.test"))
        );
        assert!(
            !texts
                .iter()
                .any(|text| text.contains("Could not deploy web."))
        );
        assert!(!texts.iter().any(|text| text.contains("boom")));
        assert!(!texts.iter().any(|text| text.contains("other")));
        assert!(!texts.iter().any(|text| text.contains("passed")));
        assert_eq!(
            world.http.state.lock().expect("HTTP state").poll_offsets,
            vec![0, 8]
        );
    }

    #[test]
    fn inbound_media_is_retained_once_with_chat_and_sender_labels() {
        let world = World::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state =
            crate::persistent_agent::PersistentAgentService::new(world.database.clone()).unwrap();
        assert!(world.service.agent_chat_ids(&[]).unwrap().is_empty());
        world.http.push_update(json!({"update_id":18, "message":{"chat":{"id":77,"type":"private"},"from":{"id":77},"text":"unlinked"}}));
        assert_eq!(runtime.block_on(world.service.poll_once()).unwrap(), 1);
        assert!(world.service.agent_messages(10).unwrap().is_empty());
        world.link_admin(77);
        let mut settings = state.settings().unwrap();
        settings.chat_allowlist = vec![77, -4242];
        state.save_settings(settings, "admin").unwrap();
        world.http.push_update(json!({"update_id":19, "message":{"chat":{"id":-4242,"type":"group"},"from":{"id":88},"text":"stranger"}}));
        world.http.push_update(json!({"update_id":20, "message":{"chat":{"id":-4321,"type":"group"},"from":{"id":77},"text":"other group"}}));
        world.http.push_update(json!({
            "update_id": 21,
            "message": {
                "message_id": 99,
                "chat": {"id": -4242, "type": "supergroup", "title": "Ops"},
                "from": {"id": 77, "first_name": "Ada", "username": "ada"},
                "caption": "@AlphaBot inspect this",
                "photo": [
                    {"file_id": "small", "file_unique_id": "u1", "width": 32, "height": 32},
                    {"file_id": "large", "file_unique_id": "u2", "width": 640, "height": 480, "file_size": 1200}
                ],
                "audio": {"file_id": "audio", "duration": 3, "mime_type": "audio/ogg", "file_size": 44}
            }
        }));
        assert_eq!(runtime.block_on(world.service.poll_once()).unwrap(), 3);
        let messages = world.service.agent_messages(10).unwrap();
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert_eq!(message.chat_label.as_deref(), Some("Ops"));
        assert_eq!(message.sender_label.as_deref(), Some("Ada ada"));
        assert_eq!(message.caption.as_deref(), Some("@AlphaBot inspect this"));
        assert_eq!(message.media.len(), 2);
        assert_eq!(message.media[0].file_id, "large");
        assert_eq!(message.media[1].kind, "audio");
        assert!(message.raw.get("audio").is_some());
        assert_eq!(world.service.agent_chat_ids(&[]).unwrap(), vec![77]);
        let media = runtime
            .block_on(
                world
                    .service
                    .download_agent_media(message, rustix::process::geteuid().as_raw().max(1)),
            )
            .unwrap();
        let paths = media
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), 2);
        for path in &paths {
            assert_eq!(std::fs::read(path).unwrap(), b"media");
        }
        drop(media);
        assert!(paths.iter().all(|path| !path.exists()));
        world.http.push_update(json!({"update_id":22,"message":{"chat":{"id":77,"type":"private"},"from":{"id":77},"text":"/stop"}}));
        runtime.block_on(world.service.poll_once()).unwrap();
        assert!(world.service.agent_chat_ids(&[]).unwrap().is_empty());
        assert!(world.service.agent_messages(10).unwrap().is_empty());
    }

    #[test]
    fn shared_groups_act_only_on_authorized_unambiguous_commands_and_replies() {
        let world = World::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state =
            crate::persistent_agent::PersistentAgentService::new(world.database.clone()).unwrap();
        world.link_admin(77);
        let mut settings = state.settings().unwrap();
        settings.chat_allowlist = vec![77, -200];
        state.save_settings(settings, "admin").unwrap();
        let group = world.service.issue_link_code(-200, "Shared").unwrap();
        world.service.link(&group, "owner@example.test").unwrap();
        let deliver = || rt.block_on(world.service.deliver_once()).unwrap();
        assert_eq!(deliver(), 2);
        let update = |id: i64, sender: i64, text: &str, reply: Option<i64>| {
            let mut message = json!({
                "message_id":id, "chat":{"id":-200,"type":"group"},
                "from":{"id":sender},"text":text
            });
            if let Some(bot) = reply {
                message["reply_to_message"] =
                    json!({"message_id":29,"from":{"id":bot,"is_bot":true}});
            }
            world
                .http
                .push_update(json!({"update_id":id,"message":message}));
        };
        update(1, 77, "/stop@BetaBot", None);
        update(2, 77, "/stop", Some(452));
        update(3, 77, "/stop", None);
        update(4, 77, "/stop@AlphaBot", Some(452));
        update(5, 77, "@AlphaBot and @BetaBot restart the server", None);
        update(6, 77, "restart the server", None);
        update(7, 88, "/stop@AlphaBot", None);
        update(8, 77, "/start@BetaBot", None);
        assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 8);
        assert!(world.service.chat_email(-200).unwrap().is_some());
        assert!(world.service.agent_messages(10).unwrap().is_empty());
        assert_eq!(deliver(), 4);
        assert!(
            world.http.sent()[2..]
                .iter()
                .all(|m| m["text"].as_str().unwrap().contains("Which bot"))
        );
        update(9, 77, "@alphabot check status", None);
        update(10, 77, "check status", Some(451));
        update(11, 77, "ask @BetaBot", Some(451));
        update(12, 77, "@AlphaBot", None);
        update(13, 77, "/help@AlphaBot", None);
        update(14, 77, "/help@BetaBot", None);
        world.http.push_update(json!({"update_id":15,"message":{
            "message_id":15,"chat":{"type":"supergroup","id":-200},"from":{"id":77},
            "text":"🔍 @AlphaBot status", "entities":[{"type":"mention","offset":3,"length":9}]
        }}));
        world
            .http
            .push_update(json!({"update_id":16,"edited_message":{
                "chat":{"type":"supergroup","id":-200},"from":{"id":77},"text":"/stop@AlphaBot"
            }}));
        assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 7);
        assert!(world.service.chat_email(-200).unwrap().is_some());
        assert_eq!(
            world
                .service
                .agent_messages(10)
                .unwrap()
                .iter()
                .map(|m| m.update_id)
                .collect::<Vec<_>>(),
            vec![9, 10, 13, 15]
        );
        assert_eq!(deliver(), 2);
        for (index, command) in ["/start@BetaBot", "/stop@BetaBot"].into_iter().enumerate() {
            world.http.push_update(json!({
                "update_id":17+index,
                "message":{"chat":{"type":"private","id":77},"from":{"id":77},
                "text":command,"entities":[{"type":"bot_command","offset":0,"length":command.len()}]}
            }));
        }
        assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 2);
        assert_eq!(world.outbox_count(), 0);
        assert!(world.service.chat_email(77).unwrap().is_some());
        update(19, 77, "/stop@AlphaBot", None);
        assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 1);
        assert!(world.service.chat_email(-200).unwrap().is_none());
        assert_eq!(deliver(), 1);
    }

    #[test]
    fn privileged_turns_resume_across_restart_and_only_explicit_replies_reach_the_invited_room() {
        use crate::agent_hub::AgentHubService;
        use crate::agent_runtime::AgentRuntime;
        use crate::persistent_agent::PersistentAgentService;
        use devcoordinator2_api::agent_hub as hub;
        use devcoordinator2_api::persistent_agent::{Provider, ProviderSource};
        let world = World::new();
        let db = world.database.clone();
        let account = rustix::process::geteuid().as_raw();
        if account == 0 {
            return;
        } // Direct provider fixtures require an unprivileged test process.
        let script = world._temporary.path().join("provider");
        attach_inbox_client(world._temporary.path());
        fs::write(&script,r#"#!/bin/sh
set -eu
umask 077
test "$DEVCOORDINATOR2_SOCKET" = /tmp/fake-coordinator.sock
test "$PWD" = "$DEVCOORDINATOR2_AGENT_WORKSPACE"
test "$PWD" = "$HOME/.devcoordinator2/telegram-agent"
cat > "$HOME/prompt"
cat "$HOME/prompt" >> "$HOME/input"
if test -f "$HOME/ran"; then
    grep -q 'brief answers' MEMORY.md
else
    echo 'brief answers' > MEMORY.md
fi
DEVCOORDINATOR2_TEST_INBOX_CHILD=1 "$HOME/inbox-cli" --exact telegram::tests::provider_inbox_request --nocapture > "$HOME/tool-log" 2>&1
if test -f "$HOME/ran"; then
  case " $* " in *" resume thread-1 "*) ;; *) exit 8 ;; esac
fi
echo run >> "$HOME/ran"
echo '{"type":"thread.started","thread_id":"thread-1"}'
echo '{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"private"}}'
if test -f "$HOME/relay"; then
    printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"Posted your reply to the Agent hub room."}}'
elif test -f "$HOME/notice"; then
    cat "$HOME/notice"
else
    echo '{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"confirmed"}}'
fi
echo '{"type":"turn.completed"}'
"#).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let new_state = || {
            let mut state = PersistentAgentService::new(db.clone()).unwrap();
            state.test_source = Some(ProviderSource {
                provider: Provider::Codex,
                uid: account,
                executable: script.display().to_string(),
                home: world._temporary.path().display().to_string(),
                codex_home: None,
            });
            state
        };
        let state = new_state();
        let mut settings = state.settings().unwrap();
        settings.execution_uid = account;
        settings.chat_allowlist = vec![77, -200];
        state.save_settings(settings, "admin").unwrap();
        world.link_admin(77);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_tx, shutdown) = tokio::sync::watch::channel(false);
        let hub = AgentHubService::new(db.clone()).unwrap();
        let agent = |state| {
            AgentRuntime::new(
                state,
                world.service.clone(),
                hub.clone(),
                Path::new("/tmp/fake-coordinator.sock"),
            )
        };
        let step = |service: &AgentRuntime| rt.block_on(service.step(shutdown.clone())).unwrap();
        let inbound = |id: i64, text: &str, reply: Option<i64>| {
            world.http.push_update(json!({"update_id":id,"message":{"message_id":id,"from":{"id":77},"chat":{"id":77,"type":"private"},"text":text,"reply_to_message":{"message_id":reply}}}));
            assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 1);
        };
        let deliver = || rt.block_on(world.service.deliver_once()).unwrap();
        assert_eq!(deliver(), 1); // Account link confirmation.
        inbound(1, "remember my request", None);
        assert!(step(&agent(state.clone())));
        assert_eq!(deliver(), 1);
        assert_eq!(world.http.sent()[1]["text"], "confirmed");
        assert_eq!(
            state.session().unwrap().provider_session_id.as_deref(),
            Some("thread-1")
        );
        let runtime = agent(new_state());
        let caller = crate::access::Caller {
            via_edge: false,
            pid: 1,
            uid: account,
            gid: account,
            client_kind: devcoordinator2_api::ClientKind::Other,
            model: None,
            effort: None,
            client_session: None,
            work: None,
            identity: None,
        };
        let sender = hub
            .register(
                hub::Register {
                    space: hub::Space::Private,
                    display_name: "Release chat".into(),
                    repository_label: Some("Project".into()),
                    domain_label: None,
                    current_subject: None,
                    capabilities: vec![],
                    callback_url: None,
                },
                &caller,
            )
            .unwrap();
        let auth = hub::AgentAuth {
            agent_id: sender.agent.agent_id,
            token: sender.token, // public-artifact-guard: allow text-secret (ephemeral fixture token returned by register)
        };
        let relay = hub.local_runtime_agent().unwrap();
        let send = |name: &str, members: Vec<String>| {
            let room = hub
                .room_create(
                    hub::RoomCreate {
                        auth: auth.clone(),
                        space: hub::Space::Private,
                        name: name.into(),
                        members,
                    },
                    &caller,
                )
                .unwrap();
            hub.send(
                hub::Send {
                    auth: auth.clone(),
                    room_id: room.room_id.clone(),
                    body: name.into(),
                    attachments: vec![],
                    client_message_id: None,
                },
                &caller,
            )
            .unwrap();
            room.room_id
        };
        send("no relay", vec![]);
        assert!(!step(&runtime));
        let first = send("first", vec![relay.agent_id.clone()]);
        assert!(step(&runtime));
        send("second", vec![relay.agent_id.clone()]);
        assert!(step(&runtime));
        assert_eq!(deliver(), 2);
        let sent = world.http.sent();
        assert!(
            sent[2]["text"]
                .as_str()
                .unwrap()
                .contains("Release chat | project Project")
        );
        assert!(sent[2]["text"].as_str().unwrap().ends_with("\nfirst"));
        assert!(sent[3]["text"].as_str().unwrap().ends_with("\nconfirmed"));
        inbound(2, "reply to first", Some(3));
        fs::write(world._temporary.path().join("relay"), "").unwrap();
        // Old inbox entries may have been stored before group routing was
        // enforced. Neither the relay nor the CLI may consume another bot's
        // instruction after a restart, even from an authorized group owner.
        let mut old = world.service.agent_messages(1).unwrap().remove(0);
        old.update_id = 100;
        old.chat_id = -200;
        old.chat_type = "supergroup".into();
        old.raw = json!({"text":"@BetaBot send to room","from":{"id":77}});
        old.text = Some("@BetaBot send to room".into());
        db.call(|db| {
            db.execute("INSERT INTO telegram_agent_routes(outbox_id,chat_id,telegram_message_id,room_id) VALUES(9999,-200,3,$1)",[&first])?;
            Ok(())
        }).unwrap();
        world.service.ingest_agent_message(&old).unwrap();
        old.update_id = 101;
        old.reply_to_message_id = None;
        world.service.ingest_agent_message(&old).unwrap();
        assert!(step(&runtime));
        fs::remove_file(world._temporary.path().join("relay")).unwrap();
        let transcript = fs::read_to_string(world._temporary.path().join("input")).unwrap();
        assert!(transcript.contains("hub_room"));
        assert!(transcript.contains("reply to first"));
        assert!(step(&runtime));
        assert!(step(&runtime));
        inbound(3, "private instruction", None);
        assert!(step(&runtime));
        let replies = hub
            .receive(
                hub::Receive {
                    auth,
                    room_id: None,
                    after: None,
                    limit: 10,
                },
                &caller,
            )
            .unwrap();
        assert_eq!(replies.deliveries.len(), 1);
        assert_eq!(replies.deliveries[0].message.room_id, first);
        assert!(
            replies.deliveries[0]
                .message
                .body
                .ends_with("reply to first")
        );
        let transcript = fs::read_to_string(world._temporary.path().join("input")).unwrap();
        assert!(transcript.contains(r#""state":"posted""#));
        assert!(transcript.contains(r#""room":"first""#));
        assert!(!transcript.contains(r#""room":"second""#));
        assert_eq!(deliver(), 2);
        assert_eq!(
            world.http.sent()[4]["text"],
            "Posted your reply to the Agent hub room."
        );
        assert_eq!(world.http.sent()[5]["text"], "confirmed");
        let invocations = || {
            fs::read_to_string(world._temporary.path().join("ran"))
                .unwrap()
                .lines()
                .count()
        };
        assert_eq!(invocations(), 2 + 3);
        world
            .service
            .subscribe(World::subscription(77, "server"))
            .unwrap();
        let alert = TelegramEvent::new("alert.opened")
            .with("alert_kind", "host_disk")
            .with("message", "space low");
        let notice = world._temporary.path().join("notice");
        let respond = |answer: Value| {
            let event = json!({"type":"item.completed","item":{
                "type":"agent_message","phase":"final_answer","text":answer.to_string()
            }});
            fs::write(&notice, format!("{event}\n")).unwrap();
        };
        respond(
            json!({"decision":"notify","summary":"Disk space is limited.","next_step":"Review storage usage."}),
        );
        assert_eq!(world.service.enqueue_event(&alert).unwrap(), 1);
        assert_eq!(deliver(), 0);
        assert!(step(&runtime));
        assert_eq!(invocations(), 2 + 4);
        assert_eq!(deliver(), 1);
        let shown = world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(shown.contains("Disk space is limited."));
        assert!(shown.contains("Review storage usage."));
        assert!(!shown.contains("space low"));
        assert!(state.session().unwrap().event_cursor > 0);
        alerts::subscribe_project(&world);
        for (index, test) in ["v1-events-discovery-browser", "types", "types"]
            .iter()
            .enumerate()
        {
            let event = alerts::development(test, index);
            assert_eq!(world.service.enqueue_event(&event).unwrap(), 1);
        }
        assert_eq!(world.outbox_count(), 0);
        assert_eq!(deliver(), 0);
        assert!(!step(&runtime));
        respond(json!({"decision":"quiet"}));
        world.clock.advance(46);
        assert!(step(&agent(new_state())));
        assert_eq!(invocations(), 2 + 5);
        assert_eq!(deliver(), 0);
        assert_eq!(world.outbox_count(), 0);
        let input = fs::read_to_string(world._temporary.path().join("input")).unwrap();
        for fact in [
            "Test controls",
            "v1-events-discovery-browser",
            "types",
            "run-2",
            "\"count\":3",
            "development",
            "selected",
        ] {
            assert!(input.contains(fact), "missing {fact}");
        }
        assert!(!input.contains("never-forward"));
        let release = alerts::development("types", 3)
            .with("tier", "release")
            .with("proof", "complete");
        assert_eq!(world.service.enqueue_event(&release).unwrap(), 1);
        assert_eq!(
            world
                .service
                .enqueue_event(&release.with("run_id", "run-4"))
                .unwrap(),
            1
        );
        assert_eq!(world.outbox_count(), 0);
        world.clock.advance(46);
        respond(
            json!({"decision":"notify","summary":"The release check still needs attention.","next_step":"Review the failed type check before publishing."}),
        );
        assert!(step(&runtime));
        assert_eq!(invocations(), 2 + 6);
        assert_eq!(deliver(), 1);
        let sent = world.http.sent().pop().unwrap();
        assert_eq!(sent["chat_id"], 77);
        let text = sent["text"].as_str().unwrap();
        assert!(text.contains("The release check still needs attention."));
        assert!(!text.contains("Test controls"));
        assert!(text.contains("Review the failed type check before publishing."));
        assert!(!text.contains("Open Tests"));
        assert!(!text.contains("exit 1"));
        assert_eq!(deliver(), 0);
        let mut updated = state.settings().unwrap();
        updated.event_filters.push("alert.opened".into());
        state.save_settings(updated, "admin").unwrap();
        assert_eq!(world.service.enqueue_event(&alert).unwrap(), 0);
        assert!(!step(&runtime));
        assert_eq!(deliver(), 0);
        // While the single provider is busy, inspect two later messages
        // and a diagnostic. Only the unread message gets another turn.
        fs::remove_file(&notice).unwrap();
        let mut settings = state.settings().unwrap();
        settings.event_filters.clear();
        let saved = state.save_settings(settings, "admin").unwrap();
        let home = world._temporary.path();
        fs::write(home.join("busy"), "").unwrap();
        inbound(4, "handle pending", None);
        world.http.push_update(json!({"update_id":5,"message":{
            "message_id":5,"chat":{"type":"private","id":77},"from":{"id":77},
            "caption":"Read now","photo":[{"file_id":"attachment-5"}]
        }}));
        assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 1);
        inbound(6, "handle later", None);
        world.service.enqueue_event(&alert).unwrap();
        assert!(step(&runtime));
        assert!(
            home.join("caught-up").is_file(),
            "{}",
            fs::read_to_string(home.join("tool-log")).unwrap()
        );
        fs::remove_file(home.join("busy")).unwrap();
        assert!(!Path::new(&fs::read_to_string(home.join("media-path")).unwrap()).exists());
        assert_eq!(world.service.agent_messages(10).unwrap().len(), 1);
        assert!(step(&agent(new_state())));
        assert!(
            fs::read_to_string(home.join("prompt"))
                .unwrap()
                .contains("handle later")
        );
        assert!(!step(&runtime));
        assert_eq!(invocations(), 10);
        assert_eq!(deliver(), 3); // Two final replies and the agent's explicit response.
        assert_eq!(
            world
                .http
                .sent()
                .iter()
                .filter(|v| v["text"] == "Caught up.")
                .count(),
            1
        );
        inbound(7, "interrupted command", None);
        let pending = world.service.agent_messages(1).unwrap().remove(0);
        assert!(
            world
                .service
                .claim_turn(saved.revision, Some(pending.inbox_id), None)
                .unwrap()
        );
        assert!(step(&agent(new_state())));
        assert!(!step(&runtime));
        assert_eq!(invocations(), 10);
        assert_eq!(
            state.session().unwrap().provider_session_id.as_deref(),
            Some("thread-1")
        );
        world.http.state.lock().unwrap().fail_polls = 1;
        assert!(
            world
                .service
                .maintenance_step(true, StdDuration::from_secs(2))
                .is_err()
        );
        assert!(world.service.list(None).unwrap().last_error.is_some());
        world
            .service
            .maintenance_step(true, StdDuration::from_secs(2))
            .unwrap();
        assert!(world.service.list(None).unwrap().last_error.is_none());

        // On repeated offsets Telegram can hold the poll for three seconds.
        // Leave time for the response inside each real maintenance budget.
        let budget = StdDuration::from_secs(4);
        for _ in 0..2 {
            assert_eq!(world.service.maintenance_step(true, budget).unwrap(), 0);
        }
        let http = world.http.state.lock().unwrap();
        let count = http.poll_offsets.len();
        assert_eq!(http.poll_offsets[count - 1], http.poll_offsets[count - 2]);
        for &(wait_seconds, deadline) in &http.poll_timeouts[count - 2..] {
            assert_eq!(wait_seconds, 3);
            assert!(deadline > StdDuration::from_secs(wait_seconds));
            assert!(deadline <= budget);
        }
    }

    #[test]
    fn outbox_retries_expires_and_drops_oldest_rows_with_safe_errors() {
        let world = World::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        world.http.fail_sends(1);
        world.service.enqueue(4242, "retry me").expect("enqueue");
        assert_eq!(
            runtime
                .block_on(world.service.deliver_once())
                .expect("attempt"),
            0
        );
        let row = world
            .database
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT attempts,next_attempt_at,last_error FROM telegram_outbox",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, u32>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )?)
            })
            .expect("outbox row");
        assert_eq!(row.0, 1);
        assert_eq!(row.2, "telegram request failed");
        assert!(!row.2.contains("retry me"));
        world.clock.advance(2);
        assert_eq!(
            runtime
                .block_on(world.service.deliver_once())
                .expect("retry"),
            1
        );

        for index in 0..(OUTBOX_MAX_ROWS + 5) {
            world
                .service
                .enqueue(1, &format!("message-{index}"))
                .expect("bounded enqueue");
        }
        assert_eq!(world.outbox_count(), OUTBOX_MAX_ROWS);
        world
            .database
            .transaction(|transaction| {
                transaction.execute(
                    "UPDATE telegram_outbox SET attempts=$1",
                    [OUTBOX_MAX_ATTEMPTS],
                )?;
                Ok(())
            })
            .expect("exhaust attempts");
        assert_eq!(
            runtime
                .block_on(world.service.deliver_once())
                .expect("cleanup"),
            0
        );
        assert_eq!(world.outbox_count(), 0);

        world.service.enqueue(1, "old").expect("old enqueue");
        world
            .database
            .transaction(|transaction| {
                transaction.execute(
                    "UPDATE telegram_outbox SET created_at='2020-01-01T00:00:00Z'",
                    [],
                )?;
                Ok(())
            })
            .expect("age row");
        runtime
            .block_on(world.service.deliver_once())
            .expect("age cleanup");
        assert_eq!(world.outbox_count(), 0);
    }

    #[test]
    fn expiring_codes_subscriptions_listing_and_chat_identity_are_typed() {
        let world = World::new();
        let code = world
            .service
            .issue_link_code(7, "A label that is retained")
            .expect("code");
        world.clock.advance(LINK_CODE_TTL_SECONDS + 1);
        assert_eq!(
            world
                .service
                .link(&code, "person@example.test")
                .expect_err("expired code")
                .code,
            ErrorCode::ParamsInvalid
        );

        let code = world
            .service
            .issue_link_code(7, "Person")
            .expect("new code");
        world
            .service
            .link(&code, "person@example.test")
            .expect("link");
        assert_eq!(
            world.service.chat_email(7).expect("chat email").as_deref(),
            Some("person@example.test")
        );
        assert!(
            world
                .service
                .subscribe(World::subscription(7, "repository:r1"))
                .is_ok()
        );
        assert_eq!(
            world
                .service
                .subscribe(World::subscription(99, SCOPE_SERVER))
                .expect_err("unlinked chat")
                .code,
            ErrorCode::ParamsInvalid
        );
        assert_eq!(
            world
                .service
                .subscribe(World::subscription(7, "weird"))
                .expect_err("invalid scope")
                .code,
            ErrorCode::ParamsInvalid
        );
        let listing = world
            .service
            .list(Some("person@example.test"))
            .expect("listing");
        assert!(listing.configured);
        assert_eq!(listing.chats.len(), 1);
        assert_eq!(listing.chats[0].subscriptions, vec!["repository:r1"]);
        assert!(
            !serde_json::to_string(&listing)
                .expect("listing JSON")
                .contains("SECRET")
        );
        assert_eq!(
            world
                .service
                .unsubscribe(World::subscription(7, "repository:r1"))
                .expect("unsubscribe")
                .removed,
            Some(true)
        );
        assert_eq!(
            world
                .service
                .unsubscribe(World::subscription(7, "repository:r1"))
                .expect("idempotent unsubscribe")
                .removed,
            Some(false)
        );
    }

    #[test]
    fn route_table_covers_all_established_event_classes() {
        let cases = [
            TelegramEvent::new("deployment.applied")
                .with("deployment_id", "d1")
                .with("name", "web")
                .with("source", "worktree")
                .with("generation", 3),
            TelegramEvent::new("deployment.rolled_back")
                .with("deployment_id", "d1")
                .with("generation", 2),
            TelegramEvent::new("component.failed")
                .with("deployment_id", "d1")
                .with("component", "api")
                .with("message", "boom"),
            TelegramEvent::new("preview.expired")
                .with("deployment_id", "d1")
                .with("name", "p"),
            TelegramEvent::new("release.requested").with("repository_name", "repo"),
            TelegramEvent::new("release.delivered")
                .with("name", "preview")
                .with("port", 20000),
            TelegramEvent::new("test.finished")
                .with("status", "timed-out")
                .with("repository_id", "r1")
                .with("test", "unit"),
            TelegramEvent::new("test.cleanup_failed")
                .with("repository_id", "r1")
                .with("message", "cleanup"),
            TelegramEvent::new("alert.opened")
                .with("subject_kind", "component")
                .with("subject_id", "d1/api")
                .with("alert_kind", "x")
                .with("message", "m"),
            TelegramEvent::new("alert.recovered")
                .with("subject_kind", "host")
                .with("alert_kind", "host_cpu"),
            TelegramEvent::new("container.unmanaged_seen")
                .with("name", "n")
                .with("image", "i"),
            TelegramEvent::new("coordinator.started"),
            TelegramEvent::new("bug.opened")
                .with("component", "c")
                .with("summary", "s"),
            TelegramEvent::new("user.invited").with("email", "u@example.test"),
        ];
        for event in cases {
            let routed = route_event(&event);
            assert!(!routed.scopes.is_empty(), "{}", event.kind);
            assert!(routed.text.is_some(), "{}", event.kind);
        }
        assert_eq!(
            route_event(
                &TelegramEvent::new("alert.opened")
                    .with("subject_kind", "component")
                    .with("subject_id", "d1/api")
            )
            .scopes,
            vec!["deployment:d1"]
        );
        assert_eq!(
            route_event(&TelegramEvent::new("test.finished").with("status", "passed")),
            RoutedTelegramEvent {
                scopes: Vec::new(),
                text: None,
            }
        );
        assert_eq!(
            parse_scope("deployment:d1").expect("deployment scope"),
            TelegramScope::Deployment("d1".into())
        );
    }

    #[test]
    fn asynchronous_lifecycle_delivers_and_shuts_down_cleanly() {
        use crate::maintenance::{Budget, Job, JobResult, JobStatus, PeriodicJob, Scheduler};
        struct Step {
            service: TelegramService,
            poll: bool,
        }
        impl Job for Step {
            fn name(&self) -> &'static str {
                if self.poll {
                    "telegram-poll"
                } else {
                    "telegram-deliver"
                }
            }
            fn trigger(&self) -> Option<Arc<Notify>> {
                (!self.poll).then(|| self.service.delivery_signal())
            }
            fn checkpoint(&self) -> Option<String> {
                self.poll.then(|| self.service.update_cursor())
            }
            fn run(&self, budget: &mut Budget, cursor: Option<String>) -> JobResult {
                let result = if self.poll {
                    self.service.resume_updates(cursor.as_deref())
                } else {
                    Ok(())
                }
                .and_then(|()| self.service.maintenance_step(self.poll, budget.remaining()));
                match result {
                    Ok(rows) => JobResult {
                        status: JobStatus::Complete,
                        rows: u64::from(rows),
                        bytes: 0,
                    },
                    Err(_) => JobResult {
                        status: JobStatus::Retry {
                            reason: "telegram_step_failed".into(),
                        },
                        rows: 0,
                        bytes: 0,
                    },
                }
            }
        }
        let world = World::new();
        let scheduler = Scheduler::new(world.database.clone(), 2, 8).unwrap();
        let jobs = [true, false]
            .into_iter()
            .map(|poll| PeriodicJob {
                run_on_start: false,
                job: Arc::new(Step {
                    service: world.service.clone(),
                    poll,
                }),
                interval: StdDuration::from_secs(3600),
                budget: StdDuration::from_secs(4),
                max_rows: 20,
                max_bytes: 65536,
            })
            .collect();
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        executor.block_on(async {
            let (stop,receiver)=tokio::sync::watch::channel(false);
            let serving=scheduler.clone();
            let task=tokio::spawn(async move {serving.serve(jobs,receiver).await});
            tokio::time::timeout(StdDuration::from_secs(10),async {
                loop {
                    let ready=world.database.read(|c|Ok(c.query_row("SELECT count(*) FROM coordinator_maintenance WHERE job_key IN ('telegram-poll','telegram-deliver') AND last_status='complete'",[],|row|row.get::<_,u64>(0))?)).unwrap();
                    if ready==2 {break;}
                    tokio::time::sleep(StdDuration::from_millis(25)).await;
                }
            }).await.expect("initial polling and delivery complete");
            world.service.enqueue(88,"lifecycle").expect("enqueue");
            tokio::time::timeout(StdDuration::from_secs(10),async {
                while !world.http.sent().iter().any(|message|message["text"]=="lifecycle") {
                    tokio::time::sleep(StdDuration::from_millis(25)).await;
                }
            }).await.expect("delivery signal must bypass the one-hour periodic deadline");
            stop.send(true).unwrap();
            tokio::time::timeout(StdDuration::from_secs(2),task).await.expect("clean shared shutdown").unwrap();
        });
        scheduler.shutdown_and_join();
        assert!(
            world
                .service
                .list(None)
                .expect("status")
                .last_poll_at
                .is_some()
        );
    }
}
