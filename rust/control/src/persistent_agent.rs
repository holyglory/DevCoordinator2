//! Durable state and provider launch descriptions for the installation-owned
//! Telegram agent.
//!
//! The root daemon owns this state. Provider CLIs are launched separately under
//! the configured same-owner UID, so this module never executes a provider or
//! exposes its credentials to callers.
use std::ffi::OsString;
use std::path::PathBuf;

use devcoordinator2_api::persistent_agent as api;
use devcoordinator2_api::{ErrorCode, ProtocolError};
use serde::Serialize;
use time::OffsetDateTime;

use crate::config;
use crate::database::{Database, DatabaseError, OptionalExtension};

pub(crate) mod workspace;

const MAX_WORKING_DIRECTORY_BYTES: usize = 4096;
const MAX_FILTER_BYTES: usize = 160;
const MAX_FILTERS: usize = 64;
const MAX_ALLOWLIST: usize = 256;
const MAX_SESSION_ID_BYTES: usize = 512;
const MAX_ERROR_BYTES: usize = 4096;
const DEFAULT_CODEX_MODEL: &str = "gpt-6.3-astra";
const DEFAULT_CODEX_EFFORT: &str = "max";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchSpec {
    pub provider: api::Provider,
    pub uid: u32,
    pub executable: PathBuf,
    pub home: PathBuf,
    pub working_directory: PathBuf,
    pub arguments: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionUpdate {
    pub provider: Option<api::Provider>,
    pub provider_session_id: Option<Option<String>>,
    pub telegram_update_offset: Option<i64>,
    pub event_cursor: Option<u64>,
    pub active_request_id: Option<Option<String>>,
    pub status: Option<api::AgentStatus>,
    pub last_error: Option<Option<String>>,
}

#[derive(Clone)]
pub struct PersistentAgentService {
    database: Database,
    #[cfg(test)]
    pub(crate) test_source: Option<api::ProviderSource>,
}

impl PersistentAgentService {
    pub fn new(database: Database) -> Result<Self, ProtocolError> {
        let service = Self {
            database,
            #[cfg(test)]
            test_source: None,
        };
        let execution_uid = config::read_agent_runtime_sources()
            .ok()
            .and_then(|sources| {
                sources
                    .iter()
                    .find(|source| source.provider == api::Provider::Codex)
                    .or_else(|| sources.first())
                    .map(|source| i64::from(source.uid))
            })
            .unwrap_or(1);
        // Seed the installation once, preserving session IDs and cursors on restart.
        service
            .database
            .call(|connection| {
                connection.execute(
                    "INSERT INTO agent_runtime_settings(singleton,revision,enabled,provider,execution_uid,working_directory,chat_allowlist,event_filters,updated_at,updated_by) VALUES(1,0,TRUE,'codex',$1,'/','[]'::jsonb,'[]'::jsonb,'1970-01-01T00:00:00Z','bootstrap') ON CONFLICT(singleton) DO NOTHING",
                    [execution_uid],
                )?;
                connection.execute(
                    "INSERT INTO agent_runtime_session(singleton,provider,updated_at) VALUES(1,'codex','1970-01-01T00:00:00Z') ON CONFLICT(singleton) DO NOTHING",
                    [],
                )?;
                connection.execute(
                    "UPDATE agent_runtime_settings SET execution_uid=$1 WHERE singleton=1 AND revision=0 AND execution_uid=1",
                    [execution_uid],
                )?;
                Ok(())
            })
            .map_err(database_error)?;
        Ok(service)
    }

    pub fn settings(&self) -> Result<api::Settings, ProtocolError> {
        let row = self
            .database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT revision,enabled,provider,execution_uid,working_directory,chat_allowlist::text,event_filters::text,m.model,m.effort
                         FROM agent_runtime_settings LEFT JOIN agent_runtime_models m USING(provider) WHERE singleton=1",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, bool>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, String>(4)?,
                                row.get::<_, String>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, Option<String>>(7)?,
                                row.get::<_, Option<String>>(8)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?
            .ok_or_else(|| invalid("persistent agent settings are unavailable"))?;
        let (
            revision,
            enabled,
            provider,
            execution_uid,
            working_directory,
            allowlist,
            filters,
            mut model,
            mut effort,
        ) = row;
        let provider = parse_provider(&provider)?;
        if provider == api::Provider::Codex && model.is_none() {
            model = Some(DEFAULT_CODEX_MODEL.into());
            effort = Some(DEFAULT_CODEX_EFFORT.into());
        }
        Ok(api::Settings {
            revision: checked_u32(revision, "settings revision")?,
            enabled,
            provider,
            model,
            effort,
            execution_uid: checked_u32(execution_uid, "execution uid")?,
            working_directory,
            chat_allowlist: parse_json(&allowlist, "chat allowlist")?,
            event_filters: parse_json(&filters, "event filters")?,
        })
    }

    pub fn save_model(
        &self,
        input: api::ModelSave,
        actor: &str,
        now_ms: u64,
    ) -> Result<api::Settings, ProtocolError> {
        let current = self.settings()?;
        if current.revision != input.expected_revision {
            return Err(invalid("Telegram settings changed, reload before saving"));
        }
        if current.provider != input.provider {
            self.launch_spec(
                input.provider,
                current.execution_uid,
                &current.working_directory,
                None,
            )?;
        }
        let provider = provider_text(input.provider);
        let now = now_text();
        let actor = bounded_text(actor, MAX_ERROR_BYTES);
        self.database.transaction(|tx|{
            validate_model(tx, &input, now_ms)?;
            let changed=tx.execute("UPDATE agent_runtime_settings SET provider=$1,revision=revision+1,updated_at=$2,updated_by=$3 WHERE singleton=1 AND revision=$4",
                crate::database::params![provider,now,actor,input.expected_revision])?;
            if changed==0 {return Err(invalid("Telegram settings changed, reload before saving").into());}
            if current.provider != input.provider {
                let changed=tx.execute("UPDATE agent_runtime_session SET provider=$1,provider_session_id=NULL,status='stopped',last_error=NULL,updated_at=$2 WHERE singleton=1 AND active_request_id IS NULL",
                    crate::database::params![provider,now])?;
                if changed==0 {return Err(invalid("Wait for the active turn before switching provider").into());}
            }
            if let Some(model)=&input.model {
                tx.execute("INSERT INTO agent_runtime_models(provider,model,effort) VALUES($1,$2,$3)
                            ON CONFLICT(provider) DO UPDATE SET model=excluded.model,effort=excluded.effort",
                    crate::database::params![provider,model,input.effort])?;
            } else {
                tx.execute("DELETE FROM agent_runtime_models WHERE provider=$1",[provider])?;
            }
            Ok(())
        }).map_err(database_error)?;
        self.settings()
    }

    pub fn save_settings(
        &self,
        settings: api::Settings,
        actor: &str,
    ) -> Result<api::Settings, ProtocolError> {
        validate_settings(&settings)?;
        let expected = settings.revision;
        let provider = provider_text(settings.provider);
        let allowlist = json(&settings.chat_allowlist)?;
        let filters = json(&settings.event_filters)?;
        let working_directory = settings.working_directory.clone();
        let actor = bounded_text(actor, MAX_ERROR_BYTES);
        let now = now_text();
        self.database
            .transaction(move |transaction| {
                let current: i64 = transaction.query_row(
                    "SELECT revision FROM agent_runtime_settings WHERE singleton=1 FOR UPDATE",
                    [],
                    |row| row.get(0),
                )?;
                if current != i64::from(expected) {
                    return Err(DatabaseError::Domain(invalid(
                        "persistent agent settings revision conflict",
                    )));
                }
                let switching = transaction.query_row("SELECT provider<>$1 OR execution_uid<>$2 FROM agent_runtime_settings WHERE singleton=1",
                    crate::database::params![provider,i64::from(settings.execution_uid)], |row| row.get::<_,bool>(0))?;
                if switching && transaction.query_row("SELECT active_request_id IS NOT NULL FROM agent_runtime_session WHERE singleton=1 FOR UPDATE",[],|row|row.get::<_,bool>(0))? {
                    return Err(DatabaseError::Domain(invalid("wait for the active turn before changing provider or account")));
                }
                transaction.execute(
                    "UPDATE agent_runtime_settings SET revision=revision+1,enabled=$1,provider=$2,execution_uid=$3,working_directory=$4,chat_allowlist=$5::jsonb,event_filters=$6::jsonb,updated_at=$7,updated_by=$8 WHERE singleton=1",
                    crate::database::params![settings.enabled, provider, i64::from(settings.execution_uid), working_directory, allowlist, filters, now, actor],
                )?;
                if switching {
                // A provider switch starts a new provider conversation, while
                // preserving Telegram and event cursors for at-least-once
                // recovery.
                transaction.execute(
                    "UPDATE agent_runtime_session SET provider=$1,provider_session_id=NULL,active_request_id=NULL,status='stopped',last_error=NULL,updated_at=$2 WHERE singleton=1",
                    crate::database::params![provider, now],
                )?;
                }
                Ok(())
            })
            .map_err(database_error)?;
        self.settings()
    }

    pub fn session(&self) -> Result<api::Session, ProtocolError> {
        let row = self
            .database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT provider,provider_session_id,telegram_update_offset,event_cursor,active_request_id,status,last_error,updated_at FROM agent_runtime_session WHERE singleton=1",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, Option<String>>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, String>(5)?,
                                row.get::<_, Option<String>>(6)?,
                                row.get::<_, String>(7)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?
            .ok_or_else(|| invalid("persistent agent session is unavailable"))?;
        let (
            provider,
            provider_session_id,
            telegram_update_offset,
            event_cursor,
            active_request_id,
            status,
            last_error,
            updated_at,
        ) = row;
        Ok(api::Session {
            provider: parse_provider(&provider)?,
            provider_session_id,
            telegram_update_offset,
            event_cursor: checked_u64(event_cursor, "event cursor")?,
            active_request_id,
            status: parse_status(&status)?,
            last_error,
            updated_at,
        })
    }

    pub fn update_session(&self, update: SessionUpdate) -> Result<api::Session, ProtocolError> {
        if let Some(value) = update.telegram_update_offset
            && value < 0
        {
            return Err(invalid("Telegram update offset must be non-negative"));
        }
        if let Some(value) = update
            .provider_session_id
            .as_ref()
            .and_then(|value| value.as_ref())
        {
            validate_session_id(value)?;
        }
        if let Some(value) = update
            .active_request_id
            .as_ref()
            .and_then(|value| value.as_ref())
        {
            validate_session_id(value)?;
        }
        if let Some(value) = update.last_error.as_ref().and_then(|value| value.as_ref())
            && (value.len() > MAX_ERROR_BYTES || value.chars().any(char::is_control))
        {
            return Err(invalid("persistent agent error is invalid or too long"));
        }
        let provider = update.provider.map(provider_text);
        let provider_session_id = update
            .provider_session_id
            .map(|value| value.map(|value| bounded_text(&value, MAX_SESSION_ID_BYTES)));
        let active_request_id = update
            .active_request_id
            .map(|value| value.map(|value| bounded_text(&value, MAX_SESSION_ID_BYTES)));
        let last_error = update
            .last_error
            .map(|value| value.map(|value| bounded_text(&value, MAX_ERROR_BYTES)));
        let event_cursor = update
            .event_cursor
            .map(|value| {
                i64::try_from(value)
                    .map_err(|_| invalid("persistent agent event cursor is too large"))
            })
            .transpose()?;
        let status = update.status.map(status_text);
        let now = now_text();
        self.database
            .transaction(move |transaction| {
                transaction.execute(
                    "UPDATE agent_runtime_session SET provider=COALESCE($1,provider),provider_session_id=CASE WHEN $2::boolean THEN $3 ELSE provider_session_id END,telegram_update_offset=GREATEST(telegram_update_offset,COALESCE($4,telegram_update_offset)),event_cursor=GREATEST(event_cursor,COALESCE($5,event_cursor)),active_request_id=CASE WHEN $6::boolean THEN $7 ELSE active_request_id END,status=COALESCE($8,status),last_error=CASE WHEN $9::boolean THEN $10 ELSE last_error END,updated_at=$11 WHERE singleton=1",
                    crate::database::params![
                        provider,
                        provider_session_id.is_some(),
                        provider_session_id.flatten(),
                        update.telegram_update_offset,
                        event_cursor,
                        active_request_id.is_some(),
                        active_request_id.flatten(),
                        status,
                        last_error.is_some(),
                        last_error.flatten(),
                        now,
                    ],
                )?;
                Ok(())
            })
            .map_err(database_error)?;
        self.session()
    }

    pub fn source(&self, provider: api::Provider) -> Result<api::ProviderSource, ProtocolError> {
        #[cfg(test)]
        if let Some(source) = &self.test_source
            && source.provider == provider
        {
            return Ok(source.clone());
        }
        config::read_agent_runtime_sources()
            .map_err(|_| invalid("agent runtime source policy is unavailable"))?
            .into_iter()
            .find(|source| source.provider == provider)
            .ok_or_else(|| invalid("selected agent provider is not configured"))
    }

    pub fn launch_spec(
        &self,
        provider: api::Provider,
        execution_uid: u32,
        working_directory: &str,
        provider_session_id: Option<&str>,
    ) -> Result<LaunchSpec, ProtocolError> {
        let source = self.source(provider)?;
        if execution_uid == 0 || source.uid != execution_uid {
            return Err(invalid(
                "selected agent provider account does not match the configured execution account",
            ));
        }
        let executable = PathBuf::from(&source.executable);
        let home = PathBuf::from(&source.home);
        let working_directory = PathBuf::from(working_directory);
        if !executable.is_absolute()
            || !home.is_absolute()
            || !working_directory.is_absolute()
            || !executable.is_file()
        {
            return Err(invalid("agent provider paths are unavailable"));
        }
        let arguments = provider_arguments(provider, provider_session_id)?;
        let account = crate::usage::user_record(execution_uid)
            .map_err(|_| invalid("agent provider account is unavailable"))?;
        // "/" is the bootstrap value in both new and existing installations.
        // Preserve the stored setting, session and explicit custom directories.
        let working_directory = if working_directory == std::path::Path::new("/") {
            workspace::prepare(&home, execution_uid, account.gid)?
        } else {
            working_directory
        };
        let mut environment = vec![
            ("USER".into(), account.name.clone()),
            ("LOGNAME".into(), account.name),
            ("LANG".into(), "C.UTF-8".into()),
            ("DEVCOORDINATOR2_AGENT_RUNTIME".into(), "1".into()),
            (
                "DEVCOORDINATOR2_AGENT_WORKSPACE".into(),
                working_directory.as_os_str().to_owned(),
            ),
            (OsString::from("HOME"), OsString::from(&source.home)),
            (
                OsString::from("PATH"),
                OsString::from(format!(
                    "{}/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                    source.home
                )),
            ),
        ];
        if let Some(codex_home) = source.codex_home {
            environment.push((OsString::from("CODEX_HOME"), OsString::from(codex_home)));
        }
        Ok(LaunchSpec {
            provider,
            uid: source.uid,
            executable,
            home,
            working_directory,
            arguments,
            environment,
        })
    }
}

fn validate_model(
    connection: &crate::database::Connection,
    input: &api::ModelSave,
    now_ms: u64,
) -> Result<(), DatabaseError> {
    use api::Provider::*;
    use devcoordinator2_api::ClientKind;
    let (model, effort) = (input.model.as_deref(), input.effort.as_deref());
    validate_model_arguments(input.provider, model, effort)?;
    if model.is_none()
        || (input.provider == Codex
            && model == Some(DEFAULT_CODEX_MODEL)
            && effort == Some(DEFAULT_CODEX_EFFORT))
    {
        return Ok(());
    }
    let harness = match input.provider {
        Codex => ClientKind::Codex,
        Claude => ClientKind::Claude,
        Antigravity => ClientKind::Antigravity,
    };
    let catalog = crate::agent_routing::read_capability(connection, harness, now_ms)?;
    if !catalog.fresh
        || !catalog.models.iter().any(|m| Some(m.as_str()) == model)
        || effort.is_some_and(|e| {
            !catalog.efforts.iter().any(|v| v == e)
                || (!catalog.pairs.is_empty()
                    && !catalog
                        .pairs
                        .iter()
                        .any(|p| Some(p.model.as_str()) == model && p.effort == e))
        })
    {
        return Err(invalid("Choose an available Telegram model and reasoning effort from the current provider catalog").into());
    }
    Ok(())
}

fn validate_model_arguments(
    provider: api::Provider,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), ProtocolError> {
    let slug = |s: &str| {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let pair = match provider {
        api::Provider::Codex => model.is_some() && effort.is_some(),
        api::Provider::Claude => model.is_some() == effort.is_some(),
        api::Provider::Antigravity => effort.is_none(),
    };
    if !pair
        || model.is_some_and(|v| v.len() > 160 || !slug(v))
        || effort.is_some_and(|v| v.len() > 80 || !slug(v))
    {
        return Err(invalid(
            "Invalid Telegram model or reasoning effort for this provider",
        ));
    }
    Ok(())
}

impl LaunchSpec {
    pub(crate) fn apply_model(&mut self, settings: &api::Settings) -> Result<(), ProtocolError> {
        if settings.provider != self.provider {
            return Err(invalid("Telegram provider changed"));
        }
        let (model, effort) = (settings.model.as_deref(), settings.effort.as_deref());
        validate_model_arguments(self.provider, model, effort)?;
        let Some(model) = model else { return Ok(()) };
        let mut args = vec![OsString::from("--model"), OsString::from(model)];
        if let Some(effort) = effort {
            if self.provider == api::Provider::Codex {
                args.extend([
                    "-c".into(),
                    format!("model_reasoning_effort=\"{effort}\"").into(),
                ]);
            } else {
                args.extend(["--effort".into(), effort.into()]);
            }
        }
        // Codex reads its prompt from the final positional '-'.
        let index = self.arguments.len() - usize::from(self.provider == api::Provider::Codex);
        self.arguments.splice(index..index, args);
        Ok(())
    }
}

fn provider_arguments(
    provider: api::Provider,
    provider_session_id: Option<&str>,
) -> Result<Vec<OsString>, ProtocolError> {
    if let Some(session) = provider_session_id {
        validate_session_id(session)?;
        // A stored identity is always a positional value, never a CLI switch.
        if !valid_provider_session(session) {
            return Err(invalid("agent provider session identity is invalid"));
        }
    }
    let mut arguments = match provider {
        api::Provider::Codex => vec![
            "exec".into(),
            "--skip-git-repo-check".into(),
            "--json".into(),
            "--dangerously-bypass-approvals-and-sandbox".into(),
        ],
        api::Provider::Claude => vec![
            "--print".into(),
            "--output-format".into(),
            "json".into(),
            "--permission-mode".into(),
            "bypassPermissions".into(),
            "--dangerously-skip-permissions".into(),
        ],
        api::Provider::Antigravity => vec![
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--dangerously-skip-permissions".into(),
        ],
    };
    if let Some(session) = provider_session_id {
        match provider {
            api::Provider::Codex => {
                arguments.splice(1..1, [OsString::from("resume"), OsString::from(session)]);
            }
            api::Provider::Claude => {
                arguments.extend(["--resume".into(), OsString::from(session)]);
            }
            api::Provider::Antigravity => {
                arguments.extend(["--conversation".into(), OsString::from(session)]);
            }
        }
    }
    if provider == api::Provider::Codex {
        arguments.push("-".into());
    }
    Ok(arguments)
}

pub(crate) fn valid_provider_session(value: &str) -> bool {
    value.len() <= MAX_SESSION_ID_BYTES
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_settings(settings: &api::Settings) -> Result<(), ProtocolError> {
    if settings.execution_uid == 0
        || settings.working_directory.is_empty()
        || settings.working_directory.len() > MAX_WORKING_DIRECTORY_BYTES
        || !std::path::Path::new(&settings.working_directory).is_absolute()
        || settings.working_directory.chars().any(char::is_control)
        || settings.chat_allowlist.len() > MAX_ALLOWLIST
        || settings.chat_allowlist.contains(&0)
        || settings.event_filters.len() > MAX_FILTERS
        || settings.event_filters.iter().any(|filter| {
            filter.is_empty()
                || filter.len() > MAX_FILTER_BYTES
                || filter.chars().any(|c| c.is_control() || c.is_whitespace())
                || !filter.chars().enumerate().all(|(index, c)| {
                    c.is_ascii_lowercase() && index == 0
                        || (index > 0
                            && (c.is_ascii_lowercase()
                                || c.is_ascii_digit()
                                || matches!(c, '.' | '_' | '-')))
                })
        })
    {
        return Err(invalid("persistent agent settings are invalid"));
    }
    Ok(())
}

fn validate_session_id(value: &str) -> Result<(), ProtocolError> {
    if value.is_empty()
        || value.len() > MAX_SESSION_ID_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid("persistent agent session identity is invalid"));
    }
    Ok(())
}

fn parse_json<T: for<'de> serde::Deserialize<'de>>(
    value: &str,
    field: &'static str,
) -> Result<T, ProtocolError> {
    serde_json::from_str(value).map_err(|_| invalid_owned(format!("{field} is invalid")))
}

fn json<T: Serialize>(value: &T) -> Result<String, ProtocolError> {
    serde_json::to_string(value).map_err(|_| invalid("persistent agent settings cannot be encoded"))
}

fn parse_provider(value: &str) -> Result<api::Provider, ProtocolError> {
    match value {
        "codex" => Ok(api::Provider::Codex),
        "claude" => Ok(api::Provider::Claude),
        "antigravity" => Ok(api::Provider::Antigravity),
        _ => Err(invalid("persistent agent provider is invalid")),
    }
}

fn provider_text(provider: api::Provider) -> &'static str {
    match provider {
        api::Provider::Codex => "codex",
        api::Provider::Claude => "claude",
        api::Provider::Antigravity => "antigravity",
    }
}

fn parse_status(value: &str) -> Result<api::AgentStatus, ProtocolError> {
    match value {
        "stopped" => Ok(api::AgentStatus::Stopped),
        "starting" => Ok(api::AgentStatus::Starting),
        "running" => Ok(api::AgentStatus::Running),
        "waiting" => Ok(api::AgentStatus::Waiting),
        "failed" => Ok(api::AgentStatus::Failed),
        _ => Err(invalid("persistent agent status is invalid")),
    }
}

fn status_text(status: api::AgentStatus) -> &'static str {
    match status {
        api::AgentStatus::Stopped => "stopped",
        api::AgentStatus::Starting => "starting",
        api::AgentStatus::Running => "running",
        api::AgentStatus::Waiting => "waiting",
        api::AgentStatus::Failed => "failed",
    }
}

fn checked_u32(value: i64, field: &'static str) -> Result<u32, ProtocolError> {
    u32::try_from(value).map_err(|_| invalid_owned(format!("{field} is invalid")))
}

fn checked_u64(value: i64, field: &'static str) -> Result<u64, ProtocolError> {
    u64::try_from(value).map_err(|_| invalid_owned(format!("{field} is invalid")))
}

fn bounded_text(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn now_text() -> String {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

fn invalid(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}

fn invalid_owned(message: String) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}

fn database_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        _ => ProtocolError::new(
            ErrorCode::InternalError,
            "persistent agent state is unavailable",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_workspace_survives_resume_and_provider_changes_without_touching_custom_paths() {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let uid = rustix::process::geteuid().as_raw();
        if uid == 0 {
            return; // As in the Telegram turn tests, launch only as the unprivileged test user.
        }
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("account");
        fs::create_dir(&home).unwrap();
        // Model the provider home's group-writable default ACL, which
        // otherwise overrides umask on newly created notes.
        assert!(
            std::process::Command::new("/usr/bin/setfacl")
                .args(["-m", "d:u::rwx,d:g::rwx,d:o::---", "--"])
                .arg(&home)
                .status()
                .unwrap()
                .success()
        );
        let expected = home.join(".devcoordinator2/telegram-agent");
        let memory = expected.join("MEMORY.md");
        let exe = temporary.path().join("provider");
        fs::write(
            &exe,
            r#"#!/bin/sh
set -eu
test "$PWD" = "$DEVCOORDINATOR2_AGENT_WORKSPACE"
test "$PWD" = "$HOME/.devcoordinator2/telegram-agent"
if test -f MEMORY.md; then
    test "$(cat MEMORY.md)" = concise
else
    umask 077
    echo concise > MEMORY.md
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let database = Database::open(temporary.path().join("authority")).unwrap();
        let launch = |provider, directory: &str, session: Option<&str>| {
            let mut service = PersistentAgentService::new(database.clone()).unwrap();
            service.test_source = Some(api::ProviderSource {
                provider,
                uid,
                executable: exe.display().to_string(),
                home: home.display().to_string(),
                codex_home: (provider == api::Provider::Codex)
                    .then(|| home.join(".codex").display().to_string()),
            });
            service.launch_spec(provider, uid, directory, session)
        };
        let custom = temporary.path().join("custom");
        fs::create_dir(&custom).unwrap();
        let mode = custom.metadata().unwrap().mode();
        let spec = launch(api::Provider::Codex, custom.to_str().unwrap(), None).unwrap();
        assert_eq!(spec.working_directory, custom);
        assert_eq!(fs::read_dir(&custom).unwrap().count(), 0);
        assert_eq!(custom.metadata().unwrap().mode(), mode);
        assert!(!expected.exists());
        for (provider, session) in [
            (api::Provider::Codex, None),
            (api::Provider::Codex, Some("same-thread")),
            (api::Provider::Claude, None),
            (api::Provider::Antigravity, None),
        ] {
            let spec = launch(provider, "/", session).unwrap();
            assert_eq!(spec.home, home);
            assert_eq!(spec.working_directory, expected);
            assert_eq!(expected.metadata().unwrap().mode() & 0o7777, 0o700);
            assert_eq!(expected.metadata().unwrap().uid(), uid);
            assert!(
                std::process::Command::new(&spec.executable)
                    .args(&spec.arguments)
                    .current_dir(&spec.working_directory)
                    .env_clear()
                    .envs(spec.environment)
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(fs::read_to_string(&memory).unwrap(), "concise\n");
            assert_eq!(memory.metadata().unwrap().mode() & 0o777, 0o600);
        }
        let saved = temporary.path().join("saved");
        fs::rename(&expected, &saved).unwrap();
        symlink(&custom, &expected).unwrap();
        assert!(launch(api::Provider::Codex, "/", None).is_err());
        assert_eq!(fs::read_dir(&custom).unwrap().count(), 0);
        fs::remove_file(&expected).unwrap();
        fs::rename(&saved, &expected).unwrap();
        fs::rename(&memory, &saved).unwrap();
        symlink(&saved, &memory).unwrap();
        assert!(launch(api::Provider::Codex, "/", None).is_err());
        fs::remove_file(&memory).unwrap();
        fs::hard_link(&saved, &memory).unwrap();
        assert!(launch(api::Provider::Codex, "/", None).is_err());
        fs::remove_file(&memory).unwrap();
        fs::rename(&saved, &memory).unwrap();
        let parent = expected.parent().unwrap();
        fs::rename(parent, &saved).unwrap();
        symlink(&custom, parent).unwrap();
        assert!(launch(api::Provider::Codex, "/", None).is_err());
        assert_eq!(fs::read_dir(&custom).unwrap().count(), 0);
        fs::remove_file(parent).unwrap();
        fs::rename(&saved, parent).unwrap();
        fs::set_permissions(&expected, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(launch(api::Provider::Codex, "/", None).is_err());
        assert_eq!(expected.metadata().unwrap().mode() & 0o7777, 0o755);
        assert_eq!(fs::read_to_string(&memory).unwrap(), "concise\n");
    }

    #[test]
    fn provider_arguments_keep_session_identity_and_full_access_flags() {
        let source = api::ProviderSource {
            provider: api::Provider::Codex,
            uid: 1000,
            executable: "/bin/codex".into(),
            home: "/home/agent".into(),
            codex_home: Some("/home/agent/.codex".into()),
        };
        assert_eq!(provider_text(source.provider), "codex");
        assert_eq!(status_text(api::AgentStatus::Running), "running");
        assert!(validate_session_id("thread-123").is_ok());
        assert!(validate_session_id("thread 123").is_err());

        let expected_codex = vec![
            OsString::from("exec"),
            OsString::from("resume"),
            OsString::from("thread-123"),
            OsString::from("--skip-git-repo-check"),
            OsString::from("--json"),
            OsString::from("--dangerously-bypass-approvals-and-sandbox"),
            OsString::from("-"),
        ];
        assert_eq!(
            provider_arguments(api::Provider::Codex, Some("thread-123")).unwrap(),
            expected_codex
        );
        assert_eq!(
            provider_arguments(api::Provider::Claude, Some("thread-123")).unwrap(),
            [
                "--print",
                "--output-format",
                "json",
                "--permission-mode",
                "bypassPermissions",
                "--dangerously-skip-permissions",
                "--resume",
                "thread-123"
            ]
            .map(OsString::from)
        );
        assert_eq!(
            provider_arguments(api::Provider::Antigravity, Some("thread-123")).unwrap(),
            vec![
                OsString::from("--input-format"),
                OsString::from("stream-json"),
                OsString::from("--output-format"),
                OsString::from("stream-json"),
                OsString::from("--dangerously-skip-permissions"),
                OsString::from("--conversation"),
                OsString::from("thread-123"),
            ]
        );
        assert!(provider_arguments(api::Provider::Antigravity, Some("bad id")).is_err());
        assert!(provider_arguments(api::Provider::Codex, Some("--last")).is_err());
        assert!(provider_arguments(api::Provider::Claude, Some("../other")).is_err());
    }

    #[test]
    fn settings_reject_zero_chat_and_relative_working_directory() {
        let settings = api::Settings {
            revision: 0,
            enabled: true,
            provider: api::Provider::Codex,
            execution_uid: 1000,
            working_directory: "relative".into(),
            model: None,
            effort: None,
            chat_allowlist: vec![0],
            event_filters: vec![],
        };
        assert!(validate_settings(&settings).is_err());
    }

    #[test]
    fn settings_revision_and_session_cursors_survive_reopen() {
        let temporary = tempfile::tempdir().unwrap();
        let database_path = temporary.path().join("authority");
        let database = Database::open(&database_path).expect("database");
        let service = PersistentAgentService::new(database.clone()).expect("service");
        let initial = service.settings().expect("initial settings");
        assert_eq!(initial.revision, 0);
        assert_eq!(initial.provider, api::Provider::Codex);
        assert!(initial.enabled);

        let saved = service
            .save_settings(
                api::Settings {
                    revision: initial.revision,
                    enabled: true,
                    provider: api::Provider::Codex,
                    execution_uid: 1000,
                    working_directory: "/srv/devcoordinator".into(),
                    model: None,
                    effort: None,
                    chat_allowlist: vec![],
                    event_filters: vec!["storage.deficit".into()],
                },
                "test-agent",
            )
            .expect("save settings");
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.working_directory, "/srv/devcoordinator");
        let conflict = service.save_settings(
            api::Settings {
                revision: initial.revision,
                enabled: true,
                provider: api::Provider::Codex,
                execution_uid: 1000,
                working_directory: "/srv/devcoordinator".into(),
                model: None,
                effort: None,
                chat_allowlist: vec![],
                event_filters: vec![],
            },
            "test-agent",
        );
        assert!(conflict.is_err());

        let session = service
            .update_session(SessionUpdate {
                telegram_update_offset: Some(12),
                event_cursor: Some(9),
                provider_session_id: Some(Some("thread-9".into())),
                status: Some(api::AgentStatus::Waiting),
                ..SessionUpdate::default()
            })
            .expect("update session");
        assert_eq!(session.telegram_update_offset, 12);
        assert_eq!(session.event_cursor, 9);
        assert_eq!(session.provider_session_id.as_deref(), Some("thread-9"));

        // Cursor updates are monotonic, so a replay cannot move recovery back.
        let replay = service
            .update_session(SessionUpdate {
                telegram_update_offset: Some(3),
                event_cursor: Some(4),
                ..SessionUpdate::default()
            })
            .expect("replay session update");
        assert_eq!(replay.telegram_update_offset, 12);
        assert_eq!(replay.event_cursor, 9);

        drop(service);
        let reopened = Database::open(&database_path).expect("reopen database");
        let reopened_service = PersistentAgentService::new(reopened).expect("reopen service");
        let durable = reopened_service.session().expect("durable session");
        assert_eq!(durable.telegram_update_offset, 12);
        assert_eq!(durable.event_cursor, 9);
        assert_eq!(durable.status, api::AgentStatus::Waiting);
    }
}
