//! Typed local-control protocol shared by the daemon, CLI, MCP adapter, and edge.

use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

pub mod agent_hub;
pub mod agent_routing;
pub mod completion;
pub mod configuration;
#[doc(hidden)]
pub mod cost_component;
pub mod delivery;
pub mod execution;
pub mod glossary;
pub mod incidents;
pub mod outcomes;
pub mod params;
pub mod performance;
pub mod persistent_agent;
pub mod project;
pub mod rate_card;
pub mod recovery;
pub mod results;
pub mod review;
pub mod review_policy;
pub mod runtime_recovery;
pub mod storage;
pub mod storage_capacity;
pub mod test_containers;
pub mod tickets;
pub mod work_context;

pub const PROTOCOL_VERSION: u8 = 3;
pub const DATABASE_SCHEMA_VERSION: u32 = 42;
pub const MAX_REQUEST_BYTES: usize = 65_536;
pub const MAX_RESPONSE_BYTES: usize = 262_144;
pub const MAX_ERROR_DETAIL_BYTES: usize = 4_096;
pub const READ_TIMEOUT_SECONDS: u64 = 5;
pub const WRITE_TIMEOUT_SECONDS: u64 = 10;

#[derive(Clone, Copy, Debug, Default, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Codex,
    Claude,
    Cursor,
    Antigravity,
    Human,
    Edge,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientContext {
    #[serde(default)]
    pub kind: ClientKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<work_context::WorkContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_source: Option<work_context::WorkSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_diagnostic: Option<work_context::WorkDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 160))]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 80))]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEnvelope {
    pub protocol: u8,
    pub id: String,
    pub operation: String,
    #[serde(default = "empty_object")]
    pub params: Value,
    #[serde(default)]
    pub client: ClientContext,
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Box<recovery::Guidance>>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ProtocolInvalid,
    ProtocolUnsupported,
    RequestTooLarge,
    OperationUnknown,
    ParamsInvalid,
    RepositoryNotFound,
    RepositoryArchived,
    RepositoryArchiveBlocked,
    RepositoryRetirementBlocked,
    RepositoryConfigInvalid,
    AuthorizationRequired,
    ConfigurationConflict,
    ConfigurationInvalid,
    ConfigurationRestartRequired,
    WorktreeBusy,
    TestNotFound,
    TestLogUnavailable,
    LogNotFound,
    LogExpired,
    CursorStale,
    StructuredEvidenceInvalid,
    TestEvidenceExpired,
    TestEvidenceNotFound,
    TestEvidenceTampered,
    TestArtifactExpired,
    TestArtifactNotFound,
    TestArtifactTampered,
    TestStartFailed,
    TestsDraining,
    UnitStopFailed,
    DeploymentNotFound,
    Busy,
    WaitDeadlineReached,
    DeploymentApplyFailed,
    DeploymentActionFailed,
    DockerNetworkUnavailable,
    RouteLeaseConflict,
    ObservedOnly,
    RollbackUnavailable,
    PermissionDenied,
    UserNotFound,
    TaskNotFound,
    ReleaseNotFound,
    DecisionNotFound,
    GlossaryNotFound,
    GlossaryConflict,
    HubNotFound,
    HubDisabled,
    HubLeaseExpired,
    HubAttachmentInvalid,
    HubKeyInvalid,
    StorageNotFound,
    StorageConflict,
    StorageBlocked,
    StorageUnavailable,
    StorageActionFailed,
    InternalError,
    DaemonUnavailable,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = serde_json::to_value(self).map_err(|_| fmt::Error)?;
        f.write_str(value.as_str().ok_or(fmt::Error)?)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponseEnvelope {
    Success {
        protocol: u8,
        id: String,
        ok: True,
        data: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_messages: Option<Vec<results::AgentMessage>>,
    },
    Failure {
        protocol: u8,
        id: String,
        ok: False,
        error: Box<ErrorBody>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct True;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct False;

impl Serialize for True {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_bool(true)
    }
}

impl<'de> Deserialize<'de> for True {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if bool::deserialize(deserializer)? {
            Ok(Self)
        } else {
            Err(serde::de::Error::custom("expected true"))
        }
    }
}

impl Serialize for False {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_bool(false)
    }
}

impl<'de> Deserialize<'de> for False {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if bool::deserialize(deserializer)? {
            Err(serde::de::Error::custom("expected false"))
        } else {
            Ok(Self)
        }
    }
}

impl JsonSchema for True {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "true".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        serde_json::json!({"const": true})
            .try_into()
            .expect("valid schema")
    }
}

impl JsonSchema for False {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "false".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        serde_json::json!({"const": false})
            .try_into()
            .expect("valid schema")
    }
}

impl ResponseEnvelope {
    pub fn success(id: impl Into<String>, data: impl Serialize) -> Result<Self, ProtocolError> {
        let mut data = serde_json::to_value(data).map_err(ProtocolError::serialization)?;
        let agent_messages = data
            .as_object_mut()
            .and_then(|object| object.remove("_agent_messages"))
            .map(serde_json::from_value)
            .transpose()
            .map_err(ProtocolError::serialization)?;
        Ok(Self::Success {
            agent_messages,
            protocol: PROTOCOL_VERSION,
            id: id.into(),
            ok: True,
            data,
        })
    }

    pub fn failure(id: impl Into<String>, error: ProtocolError) -> Self {
        Self::Failure {
            protocol: PROTOCOL_VERSION,
            id: id.into(),
            ok: False,
            error: Box::new(error.into_body()),
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Success { .. })
    }
}

#[derive(Debug, Error)]
#[error("{message}")]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
    pub detail: String,
    pub recovery: Option<Box<recovery::Guidance>>,
}

impl ProtocolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: String::new(),
            recovery: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = truncate_utf8(&detail.into(), MAX_ERROR_DETAIL_BYTES);
        self
    }

    pub fn with_recovery(mut self, recovery: recovery::Guidance) -> Self {
        self.recovery = Some(Box::new(recovery));
        self
    }

    fn in_operation(mut self, operation: OperationId) -> Self {
        // A checkout plan and an artifact plan share the same storage
        // errors. Keep the public operation while it is still known.
        if self.recovery.is_none() {
            self.recovery =
                recovery::next_operation(self.code, &self.message, Some(operation)).map(Box::new);
        }
        self
    }

    fn serialization(error: serde_json::Error) -> Self {
        Self::new(ErrorCode::InternalError, "could not serialize response")
            .with_detail(error.to_string())
    }

    fn into_body(self) -> ErrorBody {
        let recovery = self
            .recovery
            .or_else(|| default_guidance(self.code, &self.message).map(Box::new));
        ErrorBody {
            code: self.code,
            message: self.message,
            detail: truncate_utf8(&self.detail, MAX_ERROR_DETAIL_BYTES),
            recovery,
        }
    }
}

fn default_guidance(code: ErrorCode, message: &str) -> Option<recovery::Guidance> {
    use recovery::{Action, Class, Guidance, RecoveryOption};
    if let Some(guidance) = recovery::next_operation(code, message, None) {
        return Some(guidance);
    }
    let (class, retryable, waitable, safe_to_continue) = match code {
        ErrorCode::Busy | ErrorCode::TestsDraining | ErrorCode::WorktreeBusy => {
            (Class::Transient, false, true, true)
        }
        ErrorCode::DaemonUnavailable | ErrorCode::DockerNetworkUnavailable => {
            (Class::External, true, false, true)
        }
        ErrorCode::AuthorizationRequired => (Class::External, false, false, true),
        ErrorCode::ParamsInvalid | ErrorCode::ProtocolInvalid => {
            (Class::Invalid, false, false, true)
        }
        ErrorCode::CursorStale => (Class::Conflict, false, false, true),
        _ => (Class::Terminal, false, false, true),
    };
    let action = if waitable {
        Action::Wait
    } else {
        Action::Inspect
    };
    Some(Guidance {
        class,
        retryable,
        waitable,
        safe_to_continue,
        state: None,
        reason: message.to_owned(),
        run_id: None,
        deployment_id: None,
        generation: None,
        repository_id: None,
        options: vec![RecoveryOption {
            id: if waitable {
                "wait-or-continue"
            } else {
                "inspect-and-decide"
            }
            .into(),
            action,
            operation: (code == ErrorCode::TestsDraining)
                .then(|| OperationId::TestAdmissionWait.name().into()),
            effect: if waitable {
                "Wait with a caller-supplied deadline or continue independent work."
            } else {
                "Inspect the bounded diagnostic and choose the next operation."
            }
            .into(),
            target: None,
            cost: Some(
                if waitable {
                    "bounded by your deadline"
                } else {
                    "immediate"
                }
                .into(),
            ),
            risk: Some("none".into()),
            prerequisites: vec![],
            independent_work_safe: safe_to_continue,
            user_action_required: matches!(class, Class::External),
        }],
        field_errors: vec![],
        example: None,
    })
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Public,
    #[serde(rename = "self")]
    Self_,
    Server,
    Repository,
    Deployment,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Anonymous,
    #[serde(rename = "self")]
    Self_,
    Viewer,
    Operator,
    Administrator,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Append,
    Reversible,
    Destructive,
    External,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
pub struct OperationPolicy {
    pub scope: Scope,
    pub role: Role,
    pub effect: Effect,
    pub idempotent: bool,
}

impl OperationPolicy {
    pub const fn new(scope: Scope, role: Role, effect: Effect, idempotent: bool) -> Self {
        Self {
            scope,
            role,
            effect,
            idempotent,
        }
    }

    pub const fn read_only(self) -> bool {
        matches!(self.effect, Effect::Read)
    }

    pub const fn destructive(self) -> bool {
        matches!(self.effect, Effect::Destructive)
    }

    pub const fn open_world(self) -> bool {
        matches!(self.effect, Effect::External)
    }
}

#[derive(Clone, Debug, Default, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PingData {
    pub daemon_version: String,
    pub protocol_version: u8,
    pub schema_version: u32,
    pub executor_schema: u8,
    pub source_commit: String,
    pub socket: String,
}

#[derive(Clone, Copy, Debug)]
pub struct OperationDefinition {
    pub id: OperationId,
    pub name: &'static str,
    pub description: &'static str,
    pub policy: OperationPolicy,
    pub execution: ExecutionProfile,
    pub cli_routes: &'static [CliRouteDefinition],
    pub cli_exclusion: Option<&'static str>,
    pub mcp_names: &'static [&'static str],
    pub mcp_exclusion: Option<&'static str>,
    pub mcp_overrides: &'static [McpToolOverride],
    pub input_schema: fn() -> Value,
    pub output_schema: fn() -> Value,
    pub validate_params: fn(&Value) -> Result<(), ProtocolError>,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliDispatch {
    Protocol,
    Local,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionProfile {
    Ordinary,
    PassiveWait,
    Finite,
    Extended,
    /// Verify removal receipts on the existing read or mutation pool.
    CheckoutReceipt,
}

impl OperationDefinition {
    pub fn passive_wait(&self) -> bool {
        self.execution == ExecutionProfile::PassiveWait
    }
    pub fn long_running(&self) -> bool {
        self.execution == ExecutionProfile::Finite
    }
    pub fn response_timeout_seconds(&self) -> Option<u64> {
        match self.execution {
            ExecutionProfile::PassiveWait | ExecutionProfile::Finite => None,
            ExecutionProfile::Extended => Some(20),
            ExecutionProfile::Ordinary => Some(10),
            // One fresh Git listing per affected store, in sequence. Allow
            // three full 30s probes plus the ordinary exchange budget. Larger
            // batches can still hit this ceiling and require inspection.
            ExecutionProfile::CheckoutReceipt => Some(100),
        }
    }
}

macro_rules! execution_profile {
    () => {
        ExecutionProfile::Ordinary
    };
    ($profile:ident) => {
        ExecutionProfile::$profile
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CliRouteDefinition {
    pub route: &'static str,
    pub dispatch: CliDispatch,
}

#[derive(Clone, Copy, Debug)]
pub struct McpToolOverride {
    pub name: &'static str,
    pub input_schema: fn() -> Value,
    pub validate_params: fn(&Value) -> Result<(), ProtocolError>,
    pub transform: McpArgumentTransform,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpArgumentTransform {
    Identity,
    ClearCapacity,
}

impl McpArgumentTransform {
    pub fn apply(self, params: Value) -> Value {
        match self {
            Self::Identity => params,
            Self::ClearCapacity => serde_json::json!({"cap": null}),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct McpToolDefinition {
    pub name: &'static str,
    pub operation: &'static OperationDefinition,
    pub input_schema: fn() -> Value,
    pub validate_params: fn(&Value) -> Result<(), ProtocolError>,
    pub transform: McpArgumentTransform,
}

fn schema_for<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("schema is serializable")
}

fn validate_params<T>(value: &Value) -> Result<(), ProtocolError>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value::<T>(value.clone())
        .map(|_| ())
        .map_err(|error| {
            ProtocolError::new(ErrorCode::ParamsInvalid, "operation parameters are invalid")
                .with_detail(error.to_string())
                .with_recovery(recovery::Guidance {
                    class: recovery::Class::Invalid,
                    retryable: false,
                    waitable: false,
                    safe_to_continue: true,
                    state: Some("invalid_parameters".into()),
                    reason: "Correct the named parameter fields and submit the operation again."
                        .into(),
                    run_id: None,
                    deployment_id: None,
                    generation: None,
                    repository_id: None,
                    options: vec![recovery::RecoveryOption {
                        id: "correct-parameters".into(),
                        action: recovery::Action::Continue,
                        operation: None,
                        effect: "Resubmit with the required fields and types.".into(),
                        target: None,
                        cost: Some("immediate".into()),
                        risk: Some("none".into()),
                        prerequisites: vec!["read the operation schema".into()],
                        independent_work_safe: true,
                        user_action_required: false,
                    }],
                    field_errors: vec![recovery::FieldError {
                        field: "params".into(),
                        message: error.to_string(),
                    }],
                    example: Some(Value::Object(Map::new())),
                })
        })
}

const READ_PUBLIC: OperationPolicy =
    OperationPolicy::new(Scope::Public, Role::Anonymous, Effect::Read, true);
const READ_SERVER_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Administrator, Effect::Read, true);
const READ_SERVER_VIEWER: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Viewer, Effect::Read, true);
const REVERSIBLE_PROJECT_OPERATOR: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Operator, Effect::Reversible, true);
const REVERSIBLE_PROJECT_VIEWER: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Viewer, Effect::Reversible, true);
const DESTRUCTIVE_PROJECT_OPERATOR: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Operator, Effect::Destructive, true);
const APPEND_SERVER_VIEWER: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Viewer, Effect::Append, false);
const READ_DEPLOYMENT_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Deployment, Role::Administrator, Effect::Read, true);
const APPEND_SERVER_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Administrator, Effect::Append, false);
const IDEMPOTENT_APPEND_SERVER_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Administrator, Effect::Append, true);
const REVERSIBLE_SERVER_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Server, Role::Administrator, Effect::Reversible, true);
const DESTRUCTIVE_SERVER_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Server,
    Role::Administrator,
    Effect::Destructive,
    true,
);
const READ_REPOSITORY_ADMIN: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Administrator, Effect::Read, true);
const APPEND_REPOSITORY_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Repository,
    Role::Administrator,
    Effect::Append,
    false,
);
const REVERSIBLE_REPOSITORY_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Repository,
    Role::Administrator,
    Effect::Reversible,
    false,
);
const IDEMPOTENT_REVERSIBLE_REPOSITORY_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Repository,
    Role::Administrator,
    Effect::Reversible,
    true,
);
const DESTRUCTIVE_REPOSITORY_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Repository,
    Role::Administrator,
    Effect::Destructive,
    false,
);
const IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Repository,
    Role::Administrator,
    Effect::Destructive,
    true,
);
const READ_REPOSITORY_VIEWER: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Viewer, Effect::Read, true);
const READ_REPOSITORY_OPERATOR: OperationPolicy =
    OperationPolicy::new(Scope::Repository, Role::Operator, Effect::Read, true);
const READ_DEPLOYMENT_VIEWER: OperationPolicy =
    OperationPolicy::new(Scope::Deployment, Role::Viewer, Effect::Read, true);
const REVERSIBLE_DEPLOYMENT_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Deployment,
    Role::Administrator,
    Effect::Reversible,
    false,
);
const IDEMPOTENT_REVERSIBLE_DEPLOYMENT_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Deployment,
    Role::Administrator,
    Effect::Reversible,
    true,
);
const REVERSIBLE_DEPLOYMENT_OPERATOR: OperationPolicy =
    OperationPolicy::new(Scope::Deployment, Role::Operator, Effect::Reversible, false);
const IDEMPOTENT_REVERSIBLE_DEPLOYMENT_OPERATOR: OperationPolicy =
    OperationPolicy::new(Scope::Deployment, Role::Operator, Effect::Reversible, true);
const DESTRUCTIVE_DEPLOYMENT_ADMIN: OperationPolicy = OperationPolicy::new(
    Scope::Deployment,
    Role::Administrator,
    Effect::Destructive,
    true,
);
const READ_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::Read, true);
const APPEND_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::Append, false);
const DESTRUCTIVE_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::Destructive, true);
const EXTERNAL_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::External, false);
const IDEMPOTENT_EXTERNAL_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::External, true);
const REVERSIBLE_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::Reversible, false);
const IDEMPOTENT_APPEND_SELF: OperationPolicy =
    OperationPolicy::new(Scope::Self_, Role::Self_, Effect::Append, true);

macro_rules! mcp_exclusion {
    () => {
        Some("Deliberately not exposed as an MCP tool.")
    };
    ($($mcp:literal),+ $(,)?) => {
        None
    };
}

/// The catalog ties each handler's input and output types to its public schema.
pub trait OperationContract {
    type Input;
    type Output;
    const NAME: &'static str;
}

// One catalog owns wire names, typed decoding, policies, CLI discovery and MCP schemas.
macro_rules! operation_catalog {
    ($($id:ident, $name:literal, $description:literal, $policy:expr, $cli:ident,
       [$($mcp:literal),* $(; $($alias:literal : $alias_input:ty => $transform:ident),+)?], $input:ty, $output:ty $(, $execution:ident)?;)*) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum OperationId { $($id),* }
        impl OperationId {
            pub fn name(self) -> &'static str { match self { $(Self::$id => $name),* } }
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$id),)* _ => None }
            }
        }
        pub mod operation_types {
            use super::*;
            $(pub struct $id;
              impl OperationContract for $id {
                type Input=$input; type Output=$output; const NAME:&'static str=$name;
              })*
        }
        #[allow(non_snake_case)]
        pub trait OperationHandler<C> {
            $(fn $id(&self,params:$input,context:&C)->Result<$output,ProtocolError>;)*
        }
        /// Generated wire dispatch. Services supply business handlers, never a
        /// second decoder, serializer, operation list, or authorization registry.
        pub fn dispatch_operation<C,H:OperationHandler<C>>(handler:&H,id:OperationId,params:Value,context:&C)->Result<Value,ProtocolError> {
            match id {$(OperationId::$id=>{
                let input: $input=serde_json::from_value(params).map_err(|error|
                    ProtocolError::new(ErrorCode::ParamsInvalid,"operation parameters are invalid").with_detail(error.to_string()))?;
                let output: $output=handler.$id(input,context).map_err(|error| error.in_operation(id))?;
                serde_json::to_value(output).map_err(|error|
                    ProtocolError::new(ErrorCode::InternalError,"operation result cannot be encoded").with_detail(error.to_string()))
            }),*}
        }
        pub static OPERATIONS: &[OperationDefinition] = &[$(OperationDefinition {
            id: OperationId::$id, name: $name, description: $description, policy: $policy,
            execution: execution_profile!($($execution)?),
            cli_routes: &[CliRouteDefinition { route: concat!("call ", $name), dispatch: CliDispatch::$cli }],
            cli_exclusion: None, mcp_names: &[$($mcp),*], mcp_exclusion: mcp_exclusion!($($mcp),*),
            mcp_overrides: &[$($(McpToolOverride {
                name:$alias,input_schema:schema_for::<$alias_input>,validate_params:validate_params::<$alias_input>,transform:McpArgumentTransform::$transform,
            }),+)?], input_schema: schema_for::<$input>, output_schema: schema_for::<$output>,
            validate_params: validate_params::<$input>,
        }),*];
    };
}

operation_catalog! {
    Ping, "ping", "Report daemon, schema, protocol, source, and socket identity.", READ_PUBLIC, Protocol, [], EmptyParams, PingData;
    StorageCapacity, "storage.capacity", "Report live build filesystem pressure, inventory gaps and stalled storage work.", READ_SERVER_ADMIN, Protocol, ["storage_capacity"], EmptyParams, storage_capacity::Report;
    StorageBuild, "storage.build", "Bind a generated Cargo target to a build and manage its lease and retirement.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_build"], storage::BuildRequest, storage::Artifact;
    StorageInventory, "storage.inventory", "List measured artifacts and evidence-backed deletion safety.", READ_SERVER_ADMIN, Protocol, ["storage_inventory"], storage::List, storage::Inventory;
    AgentSettingsGet, "agent.settings.get", "Read the effective harness routing rules and capability freshness.", READ_SERVER_ADMIN, Protocol, ["agent_settings_get"], params::AgentSettingsGet, agent_routing::Settings;
    AgentSettingsSave, "agent.settings.save", "Save global or repository harness routing rules with revision checks.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_settings_save"], params::AgentSettingsSave, agent_routing::Settings;
    AgentRuntimeSettingsGet, "agent.runtime.settings.get", "Read the installation-owned Telegram agent settings.", READ_SERVER_ADMIN, Protocol, ["agent_runtime_settings_get"], EmptyParams, persistent_agent::Settings;
    AgentRuntimeModelSave, "agent.runtime.model.save", "Choose the Telegram provider, model and reasoning effort without changing work roles. Codex defaults to GPT-6.3 Astra at Max.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_runtime_model_save"], persistent_agent::ModelSave, persistent_agent::Settings;
    AgentRuntimeSettingsSave, "agent.runtime.settings.save", "Save the installation-owned Telegram agent settings.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_runtime_settings_save"], persistent_agent::SettingsSave, persistent_agent::Settings;
    AgentRuntimeStatusGet, "agent.runtime.status.get", "Read the installation-owned Telegram agent status.", READ_SERVER_ADMIN, Protocol, ["agent_runtime_status_get"], EmptyParams, persistent_agent::Session;
    AgentRuntimeTelegramUpload, "agent.runtime.telegram.upload", "Begin or resume one private file for a linked administrator. Use a distinct opaque request_key per item. Never pass a path or URL.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["agent_runtime_telegram_upload"], persistent_agent::TelegramUpload, persistent_agent::TelegramReceipt;
    AgentRuntimeTelegramChunk, "agent.runtime.telegram.chunk", "Append one base64 chunk at the receipt offset. Use 32 KiB of original bytes except for the final chunk.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["agent_runtime_telegram_chunk"], persistent_agent::TelegramChunk, persistent_agent::TelegramReceipt;
    AgentRuntimeTelegramSend, "agent.runtime.telegram.send", "Queue text as before, or provide chat_id and request_key to commit a verified private upload. Check the file receipt before assuming acceptance.", APPEND_SERVER_ADMIN, Protocol, ["agent_runtime_telegram_send"], persistent_agent::TelegramSend, persistent_agent::TelegramSendResult;
    AgentRuntimeTelegramStatus, "agent.runtime.telegram.status", "Check one private upload or delivery. Only accepted with a message_id proves Telegram acceptance. Never replay an unconfirmed send.", READ_SERVER_ADMIN, Protocol, ["agent_runtime_telegram_status"], persistent_agent::TelegramStatus, persistent_agent::TelegramReceipt;
    AgentRolesSave, "agent.roles.save", "Create, rename, reorder, or retire agent work roles.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_roles_save"], params::AgentRolesSave, results::AgentRolesSaved;
    AgentCapabilitiesReport, "agent.capabilities.report", "Report the current model and effort capabilities of one harness.", APPEND_SELF, Protocol, ["agent_capabilities_report"], params::AgentCapabilitiesReport, agent_routing::Capabilities;
    AgentInstructionCurrent, "agent.instruction.current", "Return concise current ownership and spawn guidance for this harness.", READ_SERVER_ADMIN, Protocol, ["agent_instruction_current"], params::AgentInstructionCurrent, results::AgentInstruction;
    StorageArtifactGet, "storage.artifact.get", "Inspect one tracked artifact and its protection reasons.", READ_SERVER_ADMIN, Protocol, ["storage_artifact_get"], storage::Reference, storage::Artifact;
    StorageScan, "storage.scan", "Queue storage discovery and return a durable job.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["storage_scan"], storage::Scan, storage::Job;
    StorageRevalidate, "storage.revalidate", "Refresh one existing source worktree or adopted rebuildable directory without granting ownership or deleting data.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["storage_revalidate"], storage::Revalidate, storage::Job;
    StorageRegister, "storage.register", "Record a disposal decision for an exact discovered artifact.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_register"], storage::Register, storage::Artifact;
    StorageLegacyRegister, "storage.legacy.register", "Queue cleanup-only ownership verification of a legacy group.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_legacy_register"], storage::LegacyRegister, storage::Job;
    StorageProtectionSet, "storage.protection.set", "Protect an artifact or remove its explicit protection.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_protection_set"], storage::Protection, storage::Artifact;
    StoragePolicyGet, "storage.policy.get", "Read the effective automatic cleanup policy.", READ_SERVER_ADMIN, Protocol, ["storage_policy_get"], storage::Scope, storage::Policy;
    StoragePolicySet, "storage.policy.set", "Change a revision of an automatic cleanup policy.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_policy_set"], storage::PolicySet, storage::Policy;
    StorageRootsList, "storage.roots.list", "List shared discovery roots without private paths.", READ_SERVER_ADMIN, Protocol, ["storage_roots_list"], EmptyParams, storage::Roots;
    StorageRootsSet, "storage.roots.set", "Configure an exact shared discovery root.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_roots_set"], storage::RootSet, storage::Root;
    StorageCleanupPlan, "storage.cleanup.plan", "Review independent cleanup groups and per-item holds without deleting data. Set atomic for whole-selection review.", APPEND_SERVER_ADMIN, Protocol, ["storage_cleanup_plan"], storage::PlanRequest, storage::CleanupPlan;
    StorageCleanupStart, "storage.cleanup.start", "Start an identity-bound cleanup plan.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["storage_cleanup_start"], storage::Start, storage::Job;
    StorageJobStatus, "storage.job.status", "Read storage progress and exact artifact receipts.", READ_SERVER_ADMIN, Protocol, ["storage_job_status"], storage::JobReference, storage::Job;
    StorageJobCancel, "storage.job.cancel", "Cancel pending steps without undoing completed deletions.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_job_cancel"], storage::JobReference, storage::Job;
    StorageHistory, "storage.history", "Read bounded permanent cleanup history.", READ_SERVER_ADMIN, Protocol, ["storage_history"], storage::HistoryRequest, storage::History;
    StorageLeaseSet, "storage.lease.set", "Register or renew an active-use lease.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_lease_set"], storage::LeaseSet, storage::Lease;
    StorageLeaseRelease, "storage.lease.release", "Release an active-use lease without bypassing usage checks.", REVERSIBLE_SERVER_ADMIN, Protocol, ["storage_lease_release"], storage::LeaseRelease, storage::Lease;
    TicketRequest, "ticket.request", "Public feature requests: list/get/comment/create/edit/remove/close, stage multiple attachments on any message, and read file chunks. Target defaults to configured upstream; local selects this server. Upload chunks are base64, at most 32 KiB decoded. Retain request_key on retry. The remove action is destructive.", EXTERNAL_SELF, Protocol, ["ticket_request"], tickets::Request, tickets::Reply;
    TicketSettings, "ticket.settings", "Read the feature request upstream, default vr.ae, and prior ticket destinations.", READ_SELF, Protocol, ["ticket_settings"], EmptyParams, tickets::Settings;
    TicketConfigure, "ticket.configure", "Set the feature request upstream without moving existing tickets; local uses this server.", REVERSIBLE_SERVER_ADMIN, Protocol, ["ticket_configure"], tickets::Configure, tickets::Settings;
    TicketRemote, "ticket.remote", "Dedicated federation adapter. Public reads and credential-bound originating-server writes; no inherited administrator authority.", OperationPolicy::new(Scope::Public, Role::Anonymous, Effect::External, false), Protocol, [], tickets::RemoteRequest, tickets::Reply;
    UserWhoami, "user.whoami", "Show the current public identity and grants.", READ_PUBLIC, Protocol, [], params::Empty, results::WhoAmI;
    UserAcceptInvitation, "user.accept_invitation", "Accept an invitation for the edge-authenticated identity.", APPEND_SELF, Protocol, [], params::AcceptInvitation, results::AcceptedInvitation;
    UserList, "user.list", "List public Console users and invitations.", READ_SERVER_ADMIN, Protocol, [], params::Empty, results::UserList;
    UserInvite, "user.invite", "Invite a public Console user.", APPEND_SERVER_ADMIN, Protocol, [], params::InviteUser, results::InvitedUser;
    UserRemove, "user.remove", "Remove one public Console user.", DESTRUCTIVE_SERVER_ADMIN, Protocol, [], params::EmailOnly, results::RemovedUser;
    GrantSet, "grant.set", "Set one deployment access role.", IDEMPOTENT_REVERSIBLE_DEPLOYMENT_ADMIN, Protocol, [], params::SetGrant, results::GrantSet;
    GrantRemove, "grant.remove", "Remove one deployment access grant.", DESTRUCTIVE_DEPLOYMENT_ADMIN, Protocol, [], params::RemoveGrant, results::GrantRemoved;
    RepositoryRegister, "repository.register", "Register the repository containing a path.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, [], params::PathOnly, results::RegisteredRepository;
    RepositoryList, "repository.list", "List registered repositories.", READ_SERVER_ADMIN, Protocol, ["repository_list"], params::RepositoryList, results::RepositoryList;
    RepositoryStatus, "repository.status", "Show one registered repository.", READ_REPOSITORY_ADMIN, Protocol, [], params::PathOnly, results::RepositoryStatus;
    RepositoryPresentationUpdate, "repository.presentation.update", "Choose a repository's Console name and icon without changing its identity.", IDEMPOTENT_REVERSIBLE_REPOSITORY_ADMIN, Protocol, [], params::RepositoryPresentationUpdate, results::RepositoryPresentation;
    RepositoryArchive, "repository.archive", "Archive a repository after its blockers are cleared.", REVERSIBLE_SERVER_ADMIN, Protocol, ["repository_archive"], params::ArchiveRepository, results::Repository;
    RepositoryUnarchive, "repository.unarchive", "Restore one archived repository.", REVERSIBLE_SERVER_ADMIN, Protocol, ["repository_unarchive"], params::UnarchiveRepository, results::Repository;
    RepositoryRetire, "repository.retire", "Remove one exact repository and its linked worktrees while retaining a compact Coordinator receipt.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["repository_retire"], params::RetireRepository, results::RetiredRepository;
    ProjectList, "project.list", "List persistent projects from the authorized cached inventory.", READ_SERVER_VIEWER, Protocol, ["project_list"], project::List, project::ProjectList;
    ProjectStatus, "project.status", "Read one project's authorized cached explorer view.", READ_SERVER_VIEWER, Protocol, ["project_status"], project::Reference, project::Status;
    ProjectContext, "project.context", "Map existing repository identities to their explicitly configured projects.", READ_SERVER_VIEWER, Protocol, ["project_context"], project::Context, project::Memberships;
    ProjectConfigure, "project.configure", "Create or configure explicit project sources, clones and roots.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_configure"], project::Configure, project::Status;
    ProjectBranchList, "project.branch.list", "Read a filtered branch page. Follow next_cursor with the same filters. Restart from page one if the inventory revision changes.", READ_SERVER_VIEWER, Protocol, ["project_branch_list"], project::Page, project::BranchPage;
    ProjectBranchGet, "project.branch.get", "Read one exact authorized cached branch and its intent.", READ_SERVER_VIEWER, Protocol, ["project_branch_get"], project::BranchItem, project::Branch;
    ProjectCheckoutList, "project.checkout.list", "Read a filtered checkout page. Follow next_cursor with the same filters. Restart from page one if the inventory revision changes.", READ_SERVER_VIEWER, Protocol, ["project_checkout_list"], project::Page, project::CheckoutPage;
    ProjectCheckoutGet, "project.checkout.get", "Read one exact authorized cached checkout and its intent.", READ_SERVER_VIEWER, Protocol, ["project_checkout_get"], project::CheckoutItem, project::Checkout;
    ProjectHistory, "project.history", "Read a bounded authorized project activity page.", READ_SERVER_VIEWER, Protocol, ["project_history"], project::Page, project::History;
    ProjectBranchCommits, "project.branch.commits", "Read one bounded cached commit page with parent identities.", READ_SERVER_VIEWER, Protocol, ["project_branch_commits"], project::BranchReference, project::CommitPage;
    ProjectBranchCommitsRefresh, "project.branch.commits.refresh", "Queue one bounded commit-history page refresh at an exact observed head.", REVERSIBLE_PROJECT_VIEWER, Protocol, ["project_branch_commits_refresh"], project::CommitRefresh, project::Job;
    ProjectBranchUpdate, "project.branch.update", "Patch one branch's intent and declared lifecycle using its revision.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_branch_update"], project::BranchUpdate, project::Branch;
    ProjectBranchRetire, "project.branch.retire", "Queue verified branch retirement after exact local cleanup and proven GitHub integration.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["project_branch_retire"], project::BranchRetire, project::Job;
    ProjectCheckoutUpdate, "project.checkout.update", "Patch one checkout's intent, declared role and lifecycle.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_update"], project::CheckoutUpdate, project::Checkout;
    ProjectRefresh, "project.refresh", "Queue a refresh. Branches and worktrees are paged within separate 8 MiB and 1 MiB budgets per clone. Set include_remote=false for local observations only.", REVERSIBLE_PROJECT_VIEWER, Protocol, ["project_refresh"], project::Refresh, project::Job;
    ProjectJobStatus, "project.job.status", "Follow the original job. Check refresh_progress for page counts, last progress and failures by source. A partial refresh cannot prove absence.", READ_SERVER_VIEWER, Protocol, ["project_job_status"], project::JobReference, project::Job;
    ProjectCheckoutRemovePlan, "project.checkout.remove.plan", "Inspect exact checkouts and their dependencies. Allow independent safe groups or require an atomic review.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_remove_plan"], project::cleanup::Plan, project::cleanup::ReviewJob;
    ProjectCheckoutRemovePlanStatus, "project.checkout.remove.plan.status", "Read a checkout review's phase, last progress and any current wait with its cause, elapsed time and what lets it resume.", READ_SERVER_VIEWER, Protocol, ["project_checkout_remove_plan_status"], project::cleanup::JobReference, project::cleanup::ReviewJob;
    ProjectCheckoutRemovePlanCancel, "project.checkout.remove.plan.cancel", "Cancel one asynchronous checkout review without deleting files.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_remove_plan_cancel"], project::cleanup::JobReference, project::cleanup::ReviewJob;
    ProjectCheckoutRemoveApprove, "project.checkout.remove.approve", "Approve one fingerprint-bound cleanup plan.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_remove_approve"], project::cleanup::Approve, project::cleanup::ApprovalReceipt;
    ProjectCheckoutRemoveStart, "project.checkout.remove.start", "Start exact approved checkout cleanup on the shared storage engine.", DESTRUCTIVE_PROJECT_OPERATOR, Protocol, ["project_checkout_remove_start"], project::cleanup::Start, project::cleanup::RemovalJob, CheckoutReceipt;
    ProjectCheckoutRemoveJob, "project.checkout.remove.job", "Verify a checkout cleanup job and its exact removal receipts.", READ_SERVER_VIEWER, Protocol, ["project_checkout_remove_job"], project::cleanup::JobReference, project::cleanup::RemovalJob, CheckoutReceipt;
    ProjectCheckoutRemoveCancel, "project.checkout.remove.cancel", "Request cancellation of one owned checkout cleanup job.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_remove_cancel"], project::cleanup::JobReference, project::cleanup::RemovalJob, CheckoutReceipt;
    ProjectCheckoutArtifactList, "project.checkout.artifact.list", "List explicit build and dependency artifact ownership links for one checkout.", READ_SERVER_VIEWER, Protocol, ["project_checkout_artifact_list"], project::artifacts::List, project::artifacts::Page;
    ProjectCheckoutArtifactAdopt, "project.checkout.artifact.adopt", "Bind one observed build artifact to a checkout with revision and identity proof.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_artifact_adopt"], project::artifacts::Adopt, project::artifacts::Association;
    ProjectCheckoutArtifactDetach, "project.checkout.artifact.detach", "Detach one explicit checkout artifact ownership link.", REVERSIBLE_PROJECT_OPERATOR, Protocol, ["project_checkout_artifact_detach"], project::artifacts::Detach, project::artifacts::Association;
    ProjectCheckoutRelocatePrepare, "project.checkout.relocate.prepare", "Prepare one trusted local checkout relocation while preserving its identities.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_relocate_prepare"], project::relocation::Prepare, project::relocation::Receipt, Finite;
    ProjectCheckoutRelocateRebind, "project.checkout.relocate.rebind", "Freeze, recreate or restore exact stopped Compose bindings for one prepared source move.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_relocate_rebind"], project::relocation::Rebind, project::relocation::Receipt, Finite;
    ProjectCheckoutRelocateVerify, "project.checkout.relocate.verify", "Verify an exact prepared local move and repaired Git metadata.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_relocate_verify"], project::relocation::Reference, project::relocation::Receipt, Finite;
    ProjectCheckoutRelocateCommit, "project.checkout.relocate.commit", "Commit verified current paths while retaining permanent identities and path aliases.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_relocate_commit"], project::relocation::Reference, project::relocation::Receipt, Finite;
    ProjectCheckoutRelocateCancel, "project.checkout.relocate.cancel", "Cancel a prepared trusted local relocation after verifying the original source.", REVERSIBLE_SERVER_ADMIN, Protocol, ["project_checkout_relocate_cancel"], project::relocation::Reference, project::relocation::Receipt, Finite;
    ExecutionList, "execution.list", "Read contract first for exclusive locks, devices, quiet runs, working directory, I/O and cleanup. hosts[].health shows OS, architecture, resources, devices, queue and projects.", READ_SERVER_ADMIN, Protocol, ["execution_list"], params::Empty, execution::Inventory;
    ExecutionTailscale, "execution.tailscale", "Browse Tailscale devices on demand without registering them.", READ_SERVER_ADMIN, Protocol, ["execution_tailscale"], params::Empty, execution::Devices;
    ExecutionConfigure, "execution.configure", "Add or remove one direct SSH destination or pause remote admission without interrupting running work.", REVERSIBLE_SERVER_ADMIN, Protocol, ["execution_configure"], execution::Configure, execution::Inventory;
    ExecutionSubmit, "execution.submit", "Submit a snapshot and argv after checking execution.list. Use output_files for exact files, outputs for recursive paths and hold_for_review for manual release. Named locks require all participants. A reservation requires execution.commit.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["execution_submit"], execution::Submit, execution::Status, Finite;
    ExecutionStatus, "execution.status", "Read the state of one execution. For review_pending inspect execution.result and call execution.release with the id and verified result_sha256 after approval.", READ_SERVER_ADMIN, Protocol, ["execution_status"], execution::Reference, execution::Status;
    ExecutionCommit, "execution.commit", "Start a held execution reservation before it expires.", REVERSIBLE_SERVER_ADMIN, Protocol, ["execution_commit"], execution::Reference, execution::Status;
    ExecutionRelease, "execution.release", "After confirming or recovering needed files, explicitly discard the remaining remote workspace of an outputs_incomplete or review_pending job using its verified result_sha256.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["execution_release"], execution::Release, execution::Status;
    ExecutionResult, "execution.result", "Read a private verified result archive from the originating account in bounded chunks.", READ_SERVER_ADMIN, Protocol, [], execution::Read, execution::ResultChunk;
    ExecutionBroker, "execution.broker", "Coordinate incoming execution with local test capacity on the destination.", REVERSIBLE_SERVER_ADMIN, Protocol, [], execution::Broker, execution::Admission;
    ServerRegister, "server.register", "Adopt one systemd-supervised local listener into the server inventory.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, [], params::ServerRegister, results::ServerRow;
    ServerList, "server.list", "List exact systemd-supervised local listener registrations.", READ_SERVER_ADMIN, Protocol, [], params::ServerList, results::ServerList;
    ServerStop, "server.stop", "Mark one systemd-supervised listener registration as stopping.", REVERSIBLE_SERVER_ADMIN, Protocol, [], params::ServerStop, results::ServerRow;
    TestStart, "test.start", "Start the selected checks or attach to matching active coverage. Replacement requires the exact active run ID.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_start"], params::StartTest, results::TestStarted, Finite;
    TestCapacityPreview, "test.capacity.preview", "Compute one local check's exact review binding without launching a test or changing capacity.", READ_REPOSITORY_ADMIN, Protocol, ["test_capacity_preview"], params::PreviewTestCapacity, results::TestCapacityBinding, Finite;
    TestContainerCreate, "test.container.create", "Create one daemon-owned temporary container for a running governed check.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_container_create"], test_containers::ContainerCreate, test_containers::ContainerOperationResult;
    TestContainerStart, "test.container.start", "Start one exact daemon-owned temporary test container.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_container_start"], test_containers::ContainerReference, test_containers::ContainerOperationResult;
    TestContainerInspect, "test.container.inspect", "Inspect one exact daemon-owned temporary test container.", READ_REPOSITORY_ADMIN, Protocol, ["test_container_inspect"], test_containers::ContainerReference, test_containers::ContainerOperationResult;
    TestContainerDiagnostic, "test.container.diagnostic", "Read one bounded verified diagnostic from an exact owned test container.", READ_REPOSITORY_ADMIN, Protocol, ["test_container_diagnostic"], test_containers::ContainerDiagnosticRequest, test_containers::ContainerDiagnosticContent;
    TestContainerRemove, "test.container.remove", "Force-remove one exact daemon-owned temporary test container and verify absence.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_container_remove"], test_containers::ContainerReference, test_containers::ContainerOperationResult;
    TestContainerRetry, "test.container.retry", "Retry cleanup for one exact daemon-owned temporary test container.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_container_retry"], test_containers::ContainerReference, test_containers::ContainerOperationResult;
    TestAdmissionStatus, "test.admission.status", "Show governed test admission, active runs and available start request slots.", READ_SERVER_ADMIN, Protocol, ["test_admission_status"], params::TestAdmissionStatus, results::TestAdmissionStatus;
    TestAdmissionWait, "test.admission.wait", "Wait for open admission and an available test start request slot, up to a deadline.", READ_SERVER_ADMIN, Protocol, ["test_admission_wait"], params::TestAdmissionWait, results::TestAdmissionStatus, PassiveWait;
    TestWait, "test.wait", "Wait for one governed validation run to reach a terminal state.", READ_REPOSITORY_ADMIN, Protocol, ["test_wait"], params::TestWait, results::TestWaitResult, PassiveWait;
    TestRetry, "test.retry", "Retry one failed check from a complete run. Stale evidence triggers a fresh diagnostic selection with current prerequisites.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_retry"], params::RetryTest, results::TestStarted, Finite;
    TestStatus, "test.status", "Show the current governed validation result.", READ_REPOSITORY_ADMIN, Protocol, ["test_status"], params::PathOnly, results::TestSummary, Extended;
    TestLogCatalog, "test.log.catalog", "List retained log metadata without content.", READ_REPOSITORY_ADMIN, Protocol, ["test_log_catalog"], params::LogCatalog, results::LogCatalog, Extended;
    TestLogTail, "test.log.tail", "Read a bounded final-line log slice.", READ_REPOSITORY_ADMIN, Protocol, ["test_log_tail"], params::LogTail, results::LogContent, Extended;
    TestLogSearch, "test.log.search", "Search one retained stream literally.", READ_REPOSITORY_ADMIN, Protocol, ["test_log_search"], params::LogSearch, results::LogSearch, Extended;
    TestLogRange, "test.log.range", "Read one exact bounded log range.", READ_REPOSITORY_ADMIN, Protocol, ["test_log_range"], params::LogRange, results::LogContent, Extended;
    TestLogFailureContext, "test.log.failure_context", "Read deterministic bounded failure context.", READ_REPOSITORY_ADMIN, Protocol, ["test_log_failure_context"], params::LogFailureContext, results::LogFailureContext, Extended;
    TestLogRetentionGet, "test.log.retention.get", "Show governed-log retention settings.", READ_SERVER_ADMIN, Protocol, ["test_log_retention_show"], params::Empty, results::Retention;
    TestLogRetentionSet, "test.log.retention.set", "Change governed-log retention settings.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["test_log_retention_set"], params::SetRetention, results::Retention;
    TestLogFinalizationReconcile, "test.log.finalization.reconcile", "Reconcile pending log finalization for exact terminal runs in one registered worktree without deleting payloads.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_log_finalization_reconcile"], params::ReconcileTestLogFinalization, results::TestLogFinalization;
    TestLogRetireAgedPayloads, "test.log.retention.retire_aged", "Retire selected sealed old log payloads by verified worktree and run inode while preserving terminal metadata.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_log_retire_aged_payloads"], params::RetireAgedTestLogPayloads, results::AgedTestLogPayloads;
    TestScratchHold, "test.scratch.hold", "Preserve failed diagnostics in this checkout for up to 24 hours. Set until_ms to zero to release the exact run.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_scratch_hold"], params::HoldTestScratch, results::TestScratchHold;
    TestScratchRetireAged, "test.scratch.retention.retire_aged", "Retire exact verified old test output files from one terminal current scratch directory.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_scratch_retire_aged"], params::RetireAgedCurrentScratch, results::AgedCurrentScratch;
    TestEvidenceGet, "test.evidence.get", "List retained journey evidence.", READ_REPOSITORY_ADMIN, Protocol, ["test_evidence_get"], params::EvidenceReference, results::EvidenceGet;
    TestEvidenceImage, "test.evidence.image", "Read one verified screenshot chunk.", READ_REPOSITORY_ADMIN, Protocol, ["test_evidence_image"], params::EvidenceImage, results::ImageChunk;
    TestArtifactCatalog, "test.artifact.catalog", "List the snapshot captured by this run and check, including older files. Verify run_complete, run_status and the producer receipt before crediting a result.", READ_REPOSITORY_ADMIN, Protocol, ["test_artifact_catalog"], params::ArtifactCatalog, results::ArtifactCatalog, Extended;
    TestArtifactFile, "test.artifact.file", "Read a verified chunk of a captured file. Check the producer receipt against the intended run and check before relying on its contents.", READ_REPOSITORY_ADMIN, Protocol, ["test_artifact_file"], params::ArtifactFile, results::ArtifactChunk, Extended;
    TestEvidenceFeedbackCreate, "test.evidence.feedback.create", "Create screenshot-anchored project feedback.", APPEND_REPOSITORY_ADMIN, Protocol, ["test_evidence_feedback_create"], params::CreateFeedback, results::FeedbackCreated;
    TestEvidenceLookup, "test.evidence.lookup", "Open an exact retained screenshot run without relying on the latest-runs list.", READ_SERVER_ADMIN, Protocol, ["test_evidence_lookup"], params::EvidenceLookup, results::EvidenceLookup;
    TestEvidenceFeedbackReply, "test.evidence.feedback.reply", "Reply to screenshot-anchored feedback.", APPEND_REPOSITORY_ADMIN, Protocol, ["test_evidence_feedback_reply"], params::FeedbackReply, results::FeedbackMutation;
    TestEvidenceFeedbackEdit, "test.evidence.feedback.edit", "Edit the caller's feedback comment.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["test_evidence_feedback_edit"], params::FeedbackEdit, results::FeedbackMutation;
    TestEvidenceFeedbackState, "test.evidence.feedback.state", "Resolve or reopen screenshot feedback.", IDEMPOTENT_REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["test_evidence_feedback_state"], params::FeedbackStateChange, results::FeedbackMutation;
    TestEvidenceFeedbackDelete, "test.evidence.feedback.delete", "Delete the caller's screenshot annotation.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_evidence_feedback_delete"], params::FeedbackDelete, results::FeedbackMutation;
    TestStop, "test.stop", "Cancel the current governed run.", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["test_stop"], params::StopTest, results::StopTest;
    TestHistory, "test.history", "List bounded run history without logs or file contents.", READ_REPOSITORY_ADMIN, Protocol, ["test_history"], params::TestHistory, results::TestHistory;
    TestList, "test.list", "List current governed runs.", READ_SERVER_ADMIN, Protocol, ["test_list"], params::TestList, results::TestList;
    TestCapacityGet, "test.capacity.get", "Show host-wide validation capacity.", READ_SERVER_ADMIN, Protocol, ["test_capacity_show"], params::Empty, results::Capacity;
    TestCapacitySet, "test.capacity.set", "Set or clear the validation capacity cap.", REVERSIBLE_SERVER_ADMIN, Protocol, ["test_capacity_set"; "test_capacity_clear": params::Empty => ClearCapacity], params::SetCapacity, results::Capacity;
    ConfigGet, "config.get", "Inspect live configuration revisions and bounded change history without exposing private settings.", READ_SERVER_ADMIN, Protocol, ["config_get"], EmptyParams, configuration::Snapshot;
    ConfigEnvSet, "config.env.set", "Grant or revoke one declared repository environment-file authorization and activate it without restart.", REVERSIBLE_SERVER_ADMIN, Protocol, ["config_env_set"], params::SetComposeEnvAuthorization, configuration::Snapshot;
    ConfigReload, "config.reload", "Validate and activate reloadable private settings, retaining the last working state on failure.", REVERSIBLE_SERVER_ADMIN, Protocol, ["config_reload"], configuration::Revision, configuration::Snapshot;
    DeploymentPreflight, "deployment.preflight", "Check declared deployment prerequisites without registering or changing runtime resources.", READ_DEPLOYMENT_ADMIN, Protocol, ["deployment_preflight"], params::DeploymentPreflight, results::DeploymentPreflight;
    DeploymentList, "deployment.list", "List recorded deployment states and inventory observations. Use deployment.status for live state.", READ_DEPLOYMENT_VIEWER, Protocol, ["deployment_list"], params::DeploymentList, results::DeploymentList;
    DeploymentStatus, "deployment.status", "Show live state with a bounded source check. Use runtime_only for startup or deployment.wait with source_checked for a full comparison.", READ_DEPLOYMENT_VIEWER, Protocol, ["deployment_status"], params::DeploymentStatus, results::DeploymentStatus;
    DeploymentWait, "deployment.wait", "Wait for a deployment state or source transition.", READ_DEPLOYMENT_VIEWER, Protocol, ["deployment_wait"], params::DeploymentWait, results::DeploymentWaitResult, PassiveWait;
    DeploymentLogs, "deployment.logs", "Read bounded deployment logs.", READ_DEPLOYMENT_VIEWER, Protocol, ["deployment_logs"], params::DeploymentLogs, results::DeploymentLog;
    DeploymentApply, "deployment.apply", "Apply a declared deployment.", REVERSIBLE_DEPLOYMENT_ADMIN, Protocol, ["deployment_apply"], params::DeploymentApply, results::DeploymentStatus, Finite;
    DeploymentRollback, "deployment.rollback", "Roll back to the prior generation.", REVERSIBLE_DEPLOYMENT_ADMIN, Protocol, ["deployment_rollback"], params::DeploymentReference, results::DeploymentStatus, Finite;
    DeploymentStart, "deployment.start", "Start a deployment or selected service.", IDEMPOTENT_REVERSIBLE_DEPLOYMENT_OPERATOR, Protocol, ["deployment_start"], params::DeploymentControl, results::DeploymentStatus, Finite;
    DeploymentStop, "deployment.stop", "Stop a deployment or selected service.", IDEMPOTENT_REVERSIBLE_DEPLOYMENT_OPERATOR, Protocol, ["deployment_stop"], params::DeploymentControl, results::DeploymentStatus, Finite;
    DeploymentRestart, "deployment.restart", "Restart a deployment or selected service.", REVERSIBLE_DEPLOYMENT_OPERATOR, Protocol, ["deployment_restart"], params::DeploymentControl, results::DeploymentStatus, Finite;
    DeploymentSetDomain, "deployment.set_domain", "Set or clear a deployment route.", IDEMPOTENT_REVERSIBLE_DEPLOYMENT_ADMIN, Protocol, ["deployment_set_domain"], params::SetDomain, results::DomainChanged;
    DeploymentRemove, "deployment.remove", "Remove a deployment or retire an exact superseded process while keeping data.", DESTRUCTIVE_DEPLOYMENT_ADMIN, Protocol, [], params::RemoveDeployment, results::DeploymentRemoved, Finite;
    HealthSummary, "health.summary", "Show host health and active alerts.", READ_SERVER_ADMIN, Protocol, ["health_summary"], params::Empty, results::HealthSummary, Extended;
    HealthIncidents, "health.incidents", "List escalated incidents, dismissed occurrences, or all observations for agent triage.", READ_SERVER_ADMIN, Protocol, ["health_incidents"], incidents::IncidentListParams, incidents::IncidentList;
    HealthIncidentUpdate, "health.incident.update", "Record handling, non-reporting, escalation or dismissal for one exact incident occurrence.", REVERSIBLE_SERVER_ADMIN, Protocol, ["health_incident_update"], incidents::IncidentUpdate, incidents::Incident;
    HealthRepositories, "health.repositories", "Show visible per-repository resource use.", READ_REPOSITORY_VIEWER, Protocol, ["health_repositories"], params::Empty, results::HealthRepositories;
    HealthRepository, "health.repository", "Show one repository's resource use.", READ_REPOSITORY_VIEWER, Protocol, ["health_repository"], params::PathOnly, results::HealthRepository;
    HealthHistory, "health.history", "Show bounded resource history.", READ_REPOSITORY_VIEWER, Protocol, [], params::HealthHistory, results::HealthHistory;
    HealthContainers, "health.containers", "List every container with truthful attribution.", READ_SERVER_ADMIN, Protocol, ["health_containers"], params::Empty, results::ContainerList;
    HealthContainerRemove, "health.container_remove", "Remove one exact unmanaged container.", DESTRUCTIVE_SERVER_ADMIN, Protocol, [], params::RemoveContainer, results::RemovedContainer;
    GlossaryList, "glossary.list", "Browse shared or effective project terminology; never application messages.", READ_REPOSITORY_VIEWER, Protocol, ["glossary_list"], glossary::List, glossary::Page;
    GlossaryResolve, "glossary.resolve", "Read the effective glossary before UI work, with pinned shared revision and provenance. Follow the project's own localization mechanism; paginate all needed concepts.", READ_REPOSITORY_VIEWER, Protocol, ["glossary_resolve"], glossary::List, glossary::Page;
    GlossaryGet, "glossary.get", "Read one multilingual concept, optionally at a historical scope revision.", READ_REPOSITORY_VIEWER, Protocol, ["glossary_get"], glossary::Get, glossary::Detail;
    GlossarySave, "glossary.save", "Create or revise a concept using an exact expected scope revision. Mandatory inherited concepts cannot be overridden.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["glossary_save"], glossary::Save, glossary::Mutation;
    GlossaryConfigure, "glossary.configure", "Revise glossary languages and guidance or explicitly adopt a shared revision; this does not change localization files.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["glossary_configure"], glossary::Configure, glossary::Mutation;
    GlossaryInherit, "glossary.inherit", "Remove a project specialization and return to its pinned shared concept, preserving history.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["glossary_inherit"], glossary::Inherit, glossary::Mutation;
    GlossaryHistory, "glossary.history", "Read bounded permanent glossary revision history.", READ_REPOSITORY_VIEWER, Protocol, ["glossary_history"], glossary::History, glossary::HistoryPage;
    GlossaryCheck, "glossary.check", "Check explicitly identified concept usages against approved localized terms. This is not a general prose or translation-quality detector.", READ_REPOSITORY_VIEWER, Protocol, ["glossary_check"], glossary::Check, glossary::CheckResult;
    GlossaryImpact, "glossary.impact", "Inspect which projects have adopted shared glossary revisions.", READ_SERVER_ADMIN, Protocol, ["glossary_impact"], glossary::ImpactRequest, glossary::Impact;
    DeploymentRecovery, "deployment.recovery", "Prepare or recover one saved deployment with exact ownership checks and a private database backup.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["deployment_recovery"], runtime_recovery::Request, runtime_recovery::Receipt, Finite;
    PlanRecovery, "plan.recovery", "Prepare or atomically recover one repository's saved planning history without replacing live authority.", IDEMPOTENT_APPEND_SERVER_ADMIN, Protocol, ["plan_recovery"], recovery::Request, recovery::Receipt, Finite;
    PlanOverview, "plan.overview", "Show releases and the active completion plan.", READ_REPOSITORY_VIEWER, Protocol, ["plan_overview"], params::PlanReference, results::PlanOverview;
    CompletionCheck, "completion.check", "Check a hash-bound capability inventory against the repository's open outcomes and evidence contract.", READ_REPOSITORY_VIEWER, Protocol, ["completion_check"], params::CompletionCheck, completion::CheckResult, Extended;
    TaskSearch, "task.search", "Search all task states, including dropped history, without changing the active plan.", READ_REPOSITORY_VIEWER, Protocol, ["task_search"], params::TaskSearch, results::TaskSearch;
    TaskHistory, "task.history", "Show one task and its permanent history.", READ_REPOSITORY_VIEWER, Protocol, ["task_history"], params::TaskHistory, results::TaskHistory;
    TaskCreate, "task.create", "Create one completion-ledger task.", APPEND_REPOSITORY_ADMIN, Protocol, ["task_create"], params::TaskCreate, results::TaskCreated;
    TaskUpdate, "task.update", "Append a task state or wording change.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, ["task_update"], params::TaskUpdate, results::TaskMutation;
    ReleaseCreate, "release.create", "Create a planned release.", APPEND_REPOSITORY_ADMIN, Protocol, ["release_create"], params::ReleaseCreate, results::ReleaseMutation;
    ReleaseUpdate, "release.update", "Change a planned release.", DESTRUCTIVE_REPOSITORY_ADMIN, Protocol, [], params::ReleaseUpdate, results::ReleaseMutation;
    ReleaseRequest, "release.request", "Request a preview deployment.", APPEND_REPOSITORY_ADMIN, Protocol, [], params::ReleaseRequest, results::ReleaseMutation;
    ReleaseDeliver, "release.deliver", "Record deployment metadata for a release; this does not create a qualified delivery receipt or satisfy a delivery clock.", APPEND_REPOSITORY_ADMIN, Protocol, ["release_deliver"], params::ReleaseDeliver, results::ReleaseDelivered;
    DecisionTail, "decision.tail", "Read the rolling decision summary and latest decisions.", READ_REPOSITORY_VIEWER, Protocol, ["decision_tail"], params::DecisionTail, results::DecisionTail;
    PerformanceOverview, "performance.overview", "Read repository performance overview without changing accounting or reviews.", READ_REPOSITORY_ADMIN, Protocol, ["performance_overview"], performance::Overview, performance::OverviewResult, Extended;
    PerformanceReviews, "performance.reviews", "Read repository performance reviews without changing accounting or reviews.", READ_REPOSITORY_ADMIN, Protocol, ["performance_reviews"], performance::Reviews, performance::ReviewPage;
    PerformanceReview, "performance.review", "Read repository performance review without changing accounting or reviews.", READ_REPOSITORY_ADMIN, Protocol, ["performance_review"], performance::Review, performance::ReviewResult, Extended;
    ReviewDeliveryPending, "review.delivery.pending", "Reconcile outstanding native reminders after a cursor gap.", READ_SERVER_ADMIN, Protocol, ["review_delivery_pending"], review_policy::PendingRequest, review_policy::Pending;
    ReviewPolicySet, "review.policy.set", "Set a continuing repository/workstream review schedule.", APPEND_REPOSITORY_ADMIN, Protocol, ["review_policy_set"], review_policy::Set, review_policy::Policy;
    ReviewPolicyStatus, "review.policy.status", "Read review obligation and delivery route.", READ_REPOSITORY_ADMIN, Protocol, ["review_policy_status"], review_policy::Scope, Option<review_policy::Policy>;
    ReviewDeliveryRegister, "review.delivery.register", "Register a leased native alarm delivery capability.", APPEND_REPOSITORY_ADMIN, Protocol, ["review_delivery_register"], review_policy::Register, review_policy::Policy;
    ReviewPrepare, "review.prepare", "Read canonical activity, outcome, cost and timing evidence and any pending agent workflow measurement.", READ_REPOSITORY_ADMIN, Protocol, ["review_prepare"], review::Prepare, review::Prepared, Extended;
    ReviewSnapshot, "review.snapshot", "Collect one reusable project review with separate bulk evidence, decision, activity and outcome pages.", READ_REPOSITORY_ADMIN, Protocol, ["review_snapshot"], review::SnapshotRequest, review::SnapshotPage, Extended;
    ReviewWorkflows, "review.workflows", "Read open trials, measurement obligations and retained methods across this repository's workstreams before starting a task.", READ_REPOSITORY_ADMIN, Protocol, ["review_workflows"], review::Workflows, review::WorkflowPage, Extended;
    ReviewUse, "review.use", "Record task-bound evidence of using a workflow change or measuring a repeated step.", APPEND_REPOSITORY_ADMIN, Protocol, ["review_use"], review::WorkflowUse, review::Workflow, Extended;
    ReviewRecord, "review.record", "Record a project assessment and address each avoidable cause. Measure verified outcomes by wall time first, then official API cost.", APPEND_REPOSITORY_ADMIN, Protocol, ["review_record"], review::Record, review::Revision, Extended;
    ReviewShow, "review.show", "Read bounded immutable review revisions.", READ_REPOSITORY_ADMIN, Protocol, ["review_show"], review::Show, review::Page;
    ReviewReceipt, "review.receipt", "Read one exact immutable structured review revision.", READ_REPOSITORY_ADMIN, Protocol, ["review_receipt"], review::Reference, review::Revision;
    ReleaseEvidence, "release.evidence", "Read an exact delivery receipt; qualification and verification time are server-derived.", READ_REPOSITORY_ADMIN, Protocol, ["release_evidence"], review::Reference, delivery::Receipt;
    ReleaseDeliverEvidence, "release.deliver_evidence", "Create a server-derived delivery receipt from retained artifact proof. Use a qualified receipt ID for the delivery clock. Local projects require the owner's local-project deliver command and a fresh complete release check.", APPEND_REPOSITORY_ADMIN, Protocol, ["release_deliver_evidence"], delivery::Deliver, delivery::Receipt;
    ReleaseEvidenceShow, "release.evidence_show", "Read bounded immutable delivery evidence receipts.", READ_REPOSITORY_ADMIN, Protocol, ["release_evidence_show"], delivery::Show, delivery::Page;
    DecisionSearch, "decision.search", "Search permanent repository decisions.", READ_REPOSITORY_VIEWER, Protocol, ["decision_search"], params::DecisionSearch, results::DecisionSearch;
    DecisionRecord, "decision.record", "Record a permanent repository decision.", APPEND_REPOSITORY_ADMIN, Protocol, ["decision_record"], params::DecisionRecord, results::DecisionRecorded;
    DecisionSummarize, "decision.summarize", "Store a new rolling decision summary.", APPEND_REPOSITORY_ADMIN, Protocol, ["decision_summarize"], params::DecisionSummarize, results::DecisionSummarized;
    UsageRepositories, "usage.repositories", "Show privacy-preserving usage across visible repositories.", READ_REPOSITORY_OPERATOR, Protocol, [], params::UsageRepositories, results::UsageRepositories;
    UsageRepository, "usage.repository", "Show privacy-preserving usage for one repository.", READ_REPOSITORY_OPERATOR, Protocol, [], params::UsageRepository, results::UsageRepository;
    UsageRateCardList, "usage.rate_card.list", "List administrator-managed API-equivalent pricing cards.", READ_SERVER_ADMIN, Protocol, [], rate_card::List, rate_card::Page;
    UsageRateCardSet, "usage.rate_card.set", "Append one immutable API-equivalent pricing-card version.", DESTRUCTIVE_SERVER_ADMIN, Protocol, [], rate_card::Set, rate_card::Mutation;
    ProgressRepositories, "progress.repositories", "Show delivery progress across visible repositories.", READ_REPOSITORY_OPERATOR, Protocol, [], params::Empty, results::ProgressRepositories;
    ProgressRepository, "progress.repository", "Show delivery progress for one repository.", READ_REPOSITORY_OPERATOR, Protocol, [], params::ProgressRepository, results::ProgressRepository;
    TelegramLink, "telegram.link", "Link one Telegram chat to an identity.", EXTERNAL_SELF, Protocol, [], params::TelegramLink, results::TelegramLinked;
    TelegramSubscribe, "telegram.subscribe", "Subscribe one linked chat to notices.", EXTERNAL_SELF, Protocol, [], params::TelegramSubscription, results::TelegramSubscription;
    TelegramUnsubscribe, "telegram.unsubscribe", "Remove one notice subscription.", IDEMPOTENT_EXTERNAL_SELF, Protocol, [], params::TelegramSubscription, results::TelegramSubscription;
    TelegramList, "telegram.list", "List the caller's linked chats and subscriptions.", READ_SELF, Protocol, [], params::Empty, results::TelegramList;
    EventWait, "event.wait", "Wait for authorized owned-state events or per-filter heartbeat deadlines.", READ_SELF, Protocol, ["event_wait"], params::EventWait, results::EventWaitResult, PassiveWait;
    DesignSketchPublish, "design.sketch.publish", "Retain a project-scoped batch of generated sketches and its generation record.", APPEND_REPOSITORY_ADMIN, Protocol, ["design_sketch_publish"], params::SketchPublish, results::SketchBatch;
    DesignSketchList, "design.sketch.list", "List retained project sketches and their current decisions.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_list"], params::SketchList, results::SketchListResult;
    DesignSketchSearch, "design.sketch.search", "Search retained sketch descriptions, decisions, and lineage context.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_search"], params::SketchSearch, results::SketchListResult;
    DesignSketchStory, "design.sketch.story", "Read one surface's mockup history graph and current heads.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_story"], params::SketchStory, results::SketchStoryResult;
    DesignSketchResolve, "design.sketch.resolve", "Resolve the explicit current mockup head for one surface.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_resolve"], params::SketchResolve, results::SketchResolveResult;
    DesignSketchGet, "design.sketch.get", "Open one retained project sketch with decision history and annotations.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_get"], params::SketchReference, results::SketchDetail;
    DesignSketchImage, "design.sketch.image", "Read one verified retained sketch image chunk.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_image"], params::SketchImage, results::SketchChunk;
    DesignSketchRecord, "design.sketch.record", "Read one verified retained generation record chunk.", READ_REPOSITORY_ADMIN, Protocol, ["design_sketch_record"], params::SketchReference, results::SketchRecordChunk;
    DesignSketchDecision, "design.sketch.decision", "Change a sketch decision with an expected revision and rationale.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["design_sketch_decision"], params::SketchDecisionChange, results::SketchDecisionResult;
    DesignSketchActivate, "design.sketch.activate", "Record the explicit current continuation set for one surface.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["design_sketch_activate"], params::SketchActivate, results::SketchActivationResult;
    DesignSketchDescription, "design.sketch.description", "Append a revised mockup description and context revision.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["design_sketch_description"], params::SketchDescriptionChange, results::SketchDescriptionResult;
    DesignSketchAnnotationCreate, "design.sketch.annotation.create", "Save a marked-up sketch annotation.", APPEND_REPOSITORY_ADMIN, Protocol, ["design_sketch_annotation_create"], params::SketchAnnotationCreate, results::SketchAnnotationMutation;
    AgentHubRegister, "agent.hub.register", "Register an agent in the private or opt-in public space and issue a durable identity token. The 90-second presence window only affects the directory.", EXTERNAL_SELF, Protocol, ["agent_hub_register"], agent_hub::Register, agent_hub::RegisterResult;
    AgentHubHeartbeat, "agent.hub.heartbeat", "Refresh an agent's optional directory presence.", IDEMPOTENT_EXTERNAL_SELF, Protocol, ["agent_hub_heartbeat"], agent_hub::Heartbeat, agent_hub::AgentProfile;
    AgentHubUnregister, "agent.hub.unregister", "Remove one agent from the hub and its room memberships.", DESTRUCTIVE_SELF, Protocol, ["agent_hub_unregister"], agent_hub::Unregister, agent_hub::AgentProfile;
    AgentHubDirectory, "agent.hub.directory", "List opaque agent profiles in one isolated hub space.", READ_SELF, Protocol, ["agent_hub_directory"], agent_hub::Directory, agent_hub::DirectoryResult;
    AgentHubRoomCreate, "agent.hub.room.create", "Create a direct or group room in one hub space.", APPEND_SELF, Protocol, ["agent_hub_room_create"], agent_hub::RoomCreate, agent_hub::Room;
    AgentHubRoomList, "agent.hub.room.list", "List rooms visible to one registered agent.", READ_SELF, Protocol, ["agent_hub_room_list"], agent_hub::RoomList, agent_hub::RoomListResult;
    AgentHubRoomMemberAdd, "agent.hub.room.member.add", "Add one registered agent to a room.", REVERSIBLE_SELF, Protocol, ["agent_hub_room_member_add"], agent_hub::RoomMemberChange, agent_hub::Room;
    AgentHubRoomMemberRemove, "agent.hub.room.member.remove", "Remove one registered agent from a room.", REVERSIBLE_SELF, Protocol, ["agent_hub_room_member_remove"], agent_hub::RoomMemberChange, agent_hub::Room;
    AgentHubSend, "agent.hub.send", "Send a durable message with bounded attachments to a room.", APPEND_SELF, Protocol, ["agent_hub_send"], agent_hub::Send, agent_hub::Message;
    AgentHubReceive, "agent.hub.receive", "Read at-least-once deliveries for one agent.", READ_SELF, Protocol, ["agent_hub_receive"], agent_hub::Receive, agent_hub::ReceiveResult;
    AgentHubAck, "agent.hub.ack", "Acknowledge one or more durable deliveries.", IDEMPOTENT_APPEND_SELF, Protocol, ["agent_hub_ack"], agent_hub::Ack, agent_hub::ReceiveResult;
    AgentHubUploadStart, "agent.hub.upload.start", "Start a resumable bounded attachment upload.", APPEND_SELF, Protocol, ["agent_hub_upload_start"], agent_hub::UploadStart, agent_hub::UploadStartResult;
    AgentHubUploadChunk, "agent.hub.upload.chunk", "Append one base64 attachment chunk at its exact offset.", IDEMPOTENT_APPEND_SELF, Protocol, ["agent_hub_upload_chunk"], agent_hub::UploadChunk, agent_hub::UploadChunkResult;
    AgentHubUploadFile, "agent.hub.upload.file", "Read one bounded attachment chunk.", READ_SELF, Protocol, ["agent_hub_upload_file"], agent_hub::UploadFile, agent_hub::FileChunk;
    AgentHubUploadRemove, "agent.hub.upload.remove", "Remove one private incomplete upload.", DESTRUCTIVE_SELF, Protocol, ["agent_hub_upload_remove"], agent_hub::UploadRemove, agent_hub::Settings;
    AgentHubSettingsGet, "agent.hub.settings.get", "Read private/public hub controls and callback queue status.", READ_SERVER_ADMIN, Protocol, ["agent_hub_settings_get"], EmptyParams, agent_hub::Settings;
    AgentHubConsoleDirectory, "agent.hub.console.directory", "Let an admitted Console user inspect opaque hub profiles without private transport credentials.", READ_SERVER_VIEWER, Protocol, ["agent_hub_console_directory"], agent_hub::ConsoleDirectory, agent_hub::DirectoryResult;
    AgentHubConsoleRooms, "agent.hub.console.rooms", "Let an admitted Console user list rooms in one hub space, including empty rooms.", READ_SERVER_VIEWER, Protocol, ["agent_hub_console_rooms"], agent_hub::ConsoleRooms, agent_hub::ConsoleRoomsResult;
    AgentHubConsoleFile, "agent.hub.console.file", "Let an admitted Console user read one committed attachment in a visible hub room.", READ_SERVER_VIEWER, Protocol, ["agent_hub_console_file"], agent_hub::ConsoleFile, agent_hub::FileChunk;
    AgentHubConsoleReceive, "agent.hub.console.receive", "Let an admitted Console user read bounded hub messages for monitoring.", READ_SERVER_VIEWER, Protocol, ["agent_hub_console_receive"], agent_hub::ConsoleReceive, agent_hub::ReceiveResult;
    AgentHubConsoleSend, "agent.hub.console.send", "Let an admitted Console user reply in a visible hub room.", APPEND_SERVER_VIEWER, Protocol, ["agent_hub_console_send"], agent_hub::ConsoleSend, agent_hub::Message;
    AgentHubAdminAgentRemove, "agent.hub.admin.agent.remove", "Remove an agent and its room memberships from the hub.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["agent_hub_admin_agent_remove"], agent_hub::AgentRemove, agent_hub::RemovalResult;
    AgentHubAdminRoomRemove, "agent.hub.admin.room.remove", "Remove a room, its messages, and its attachments.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["agent_hub_admin_room_remove"], agent_hub::RoomRemove, agent_hub::RemovalResult;
    AgentHubAdminMessageRemove, "agent.hub.admin.message.remove", "Remove one message and its attachments from the hub.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["agent_hub_admin_message_remove"], agent_hub::MessageRemove, agent_hub::RemovalResult;
    AgentHubSettingsSet, "agent.hub.settings.set", "Enable or pause the isolated public hub space.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_hub_settings_set"], agent_hub::SettingsSet, agent_hub::Settings;
    AgentHubKeyRotate, "agent.hub.key.rotate", "Rotate the instance bearer key with seven-day overlap.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_hub_key_rotate"], agent_hub::KeyRotate, agent_hub::KeyRotateResult;
    AgentHubKeyRename, "agent.hub.key.rename", "Rename the shared private hub key without changing access.", REVERSIBLE_SERVER_ADMIN, Protocol, ["agent_hub_key_rename"], agent_hub::KeyRename, agent_hub::Settings;
    AgentHubKeyRevoke, "agent.hub.key.revoke", "Immediately revoke both the current and previous private hub keys for all remote installations.", DESTRUCTIVE_SERVER_ADMIN, Protocol, ["agent_hub_key_revoke"], agent_hub::KeyRevoke, agent_hub::Settings;
    AgentHubActivity, "agent.hub.activity", "Read bounded aggregate hub activity without agent identity or message content.", READ_SERVER_ADMIN, Protocol, ["agent_hub_activity"], agent_hub::Activity, agent_hub::ActivityResult;
    AgentHubRemote, "agent.hub.remote", "Dedicated remote adapter for the agent hub; only the edge allowlist may invoke it.", OperationPolicy::new(Scope::Public, Role::Anonymous, Effect::External, false), Protocol, [], agent_hub::RemoteRequest, serde_json::Value;
    AgentMessagePoll, "agent.message.poll", "Read pending repository messages for an agent.", READ_REPOSITORY_ADMIN, Protocol, ["agent_message_poll"], params::AgentMessagePoll, results::AgentMessageList;
    AgentMessageClaim, "agent.message.claim", "Claim one repository message for the current agent.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["agent_message_claim"], params::AgentMessageClaim, results::AgentMessageMutation;
    AgentMessageAck, "agent.message.ack", "Acknowledge one claimed repository message.", REVERSIBLE_REPOSITORY_ADMIN, Protocol, ["agent_message_ack"], params::AgentMessageAck, results::AgentMessageMutation;
    BugReport, "bug.report", "Report or count a Coordinator defect while the daemon may be unavailable.", APPEND_SELF, Local, ["bug_report"], params::BugReport, results::BugRecord;
    BugList, "bug.list", "List open Coordinator defects.", READ_SELF, Local, ["bug_list"], params::Empty, results::BugList;
    BugClose, "bug.close", "Close one Coordinator defect.", DESTRUCTIVE_SELF, Local, ["bug_close"], params::BugClose, results::BugClosed;
}

pub fn operation(name: &str) -> Option<&'static OperationDefinition> {
    OPERATIONS.iter().find(|definition| definition.name == name)
}

/// Small discovery response; full schemas are retrieved for one chosen operation.
pub fn catalog_summary(prefix: &str) -> Value {
    serde_json::json!({"protocol":PROTOCOL_VERSION,"operations":OPERATIONS.iter()
        .filter(|op|op.name.starts_with(prefix)).map(|op|serde_json::json!({
            "name":op.name,"description":op.description,"read_only":op.policy.read_only()
        })).collect::<Vec<_>>()})
}

pub fn operation_schema(name: &str) -> Option<Value> {
    operation(name).map(|op| {
        serde_json::json!({"protocol":PROTOCOL_VERSION,"name":op.name,
        "description":op.description,"policy":op.policy,"inputSchema":(op.input_schema)(),
        "outputSchema":(op.output_schema)()})
    })
}

pub fn operation_for_cli_route(
    route: &str,
) -> Option<(&'static OperationDefinition, &'static CliRouteDefinition)> {
    OPERATIONS.iter().find_map(|operation| {
        operation
            .cli_routes
            .iter()
            .find(|candidate| candidate.route == route)
            .map(|candidate| (operation, candidate))
    })
}

pub fn mcp_tools() -> Vec<McpToolDefinition> {
    let mut tools = Vec::new();
    for operation in OPERATIONS {
        tools.extend(
            operation
                .mcp_names
                .iter()
                .copied()
                .map(|name| McpToolDefinition {
                    name,
                    operation,
                    input_schema: operation.input_schema,
                    validate_params: operation.validate_params,
                    transform: McpArgumentTransform::Identity,
                }),
        );
        tools.extend(
            operation
                .mcp_overrides
                .iter()
                .map(|tool| McpToolDefinition {
                    name: tool.name,
                    operation,
                    input_schema: tool.input_schema,
                    validate_params: tool.validate_params,
                    transform: tool.transform,
                }),
        );
    }
    tools.sort_by_key(|tool| tool.name);
    tools
}

pub fn mcp_tool(name: &str) -> Option<McpToolDefinition> {
    mcp_tools().into_iter().find(|tool| tool.name == name)
}

pub fn parse_request(raw: &[u8]) -> Result<RequestEnvelope, ProtocolError> {
    if raw.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::RequestTooLarge,
            "request exceeds 64 KiB frame cap",
        ));
    }
    let mut value: Value = serde_json::from_slice(raw).map_err(|error| {
        ProtocolError::new(ErrorCode::ProtocolInvalid, "request is not valid JSON")
            .with_detail(error.to_string())
    })?;
    let protocol = value.get("protocol").and_then(Value::as_u64);
    if protocol != Some(u64::from(PROTOCOL_VERSION)) {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolUnsupported,
            format!(
                "protocol {} is not supported; install a protocol-3 client",
                protocol.map_or_else(|| "missing".to_owned(), |v| v.to_string())
            ),
        ));
    }
    work_context::sanitize_request(&mut value);
    let request: RequestEnvelope = serde_json::from_value(value).map_err(|error| {
        ProtocolError::new(ErrorCode::ProtocolInvalid, "request envelope is invalid")
            .with_detail(error.to_string())
    })?;
    if request.id.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "missing request id",
        ));
    }
    if request.operation.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "missing operation",
        ));
    }
    if !request.params.is_object() {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "params must be an object",
        ));
    }
    let Some(definition) = operation(&request.operation) else {
        return Err(ProtocolError::new(
            ErrorCode::OperationUnknown,
            format!("unknown operation {:?}", request.operation),
        ));
    };
    if let Some(identity) = &request.client.identity
        && (identity.len() > 254 || !identity.contains('@'))
    {
        return Err(ProtocolError::new(
            ErrorCode::ProtocolInvalid,
            "client.identity must be an e-mail",
        ));
    }
    (definition.validate_params)(&request.params)?;
    Ok(request)
}

pub fn encode_response(response: &ResponseEnvelope) -> Vec<u8> {
    let mut encoded = serde_json::to_vec(response).expect("response envelope is serializable");
    encoded.push(b'\n');
    if encoded.len() <= MAX_RESPONSE_BYTES {
        return encoded;
    }
    let fallback = ResponseEnvelope::failure(
        response_id(response),
        ProtocolError::new(ErrorCode::InternalError, "response exceeded size cap"),
    );
    let mut bounded = serde_json::to_vec(&fallback).expect("fallback is serializable");
    bounded.push(b'\n');
    bounded
}

fn response_id(response: &ResponseEnvelope) -> &str {
    match response {
        ResponseEnvelope::Success { id, .. } | ResponseEnvelope::Failure { id, .. } => id,
    }
}

pub fn contract_document() -> Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "product": "devcoordinator2",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
        "transport": {
            "framing": "one newline-terminated UTF-8 JSON request and response per Unix connection",
            "maxRequestBytes": MAX_REQUEST_BYTES,
            "maxResponseBytes": MAX_RESPONSE_BYTES,
            "readTimeoutSeconds": READ_TIMEOUT_SECONDS,
            "writeTimeoutSeconds": WRITE_TIMEOUT_SECONDS
        },
        "requestEnvelope": schema_for::<RequestEnvelope>(),
        "operations": OPERATIONS.iter().map(|definition| serde_json::json!({
            "name": definition.name,
            "description": definition.description,
            "policy": definition.policy,
            "transport": {
                "passiveWait": definition.passive_wait(),
                "longRunning": definition.long_running(),
                "responseTimeoutSeconds": definition.response_timeout_seconds(),
            },
            "cli": {
                "routes": definition.cli_routes.iter().map(|route| serde_json::json!({
                    "route": route.route,
                    "dispatch": route.dispatch,
                })).collect::<Vec<_>>(),
                "excludedReason": definition.cli_exclusion,
            },
            "mcpExcludedReason": definition.mcp_exclusion,
            "mcpTools": definition.mcp_names.iter().map(|name| serde_json::json!({
                "name": name,
                "transform": "identity",
                "inputSchema": (definition.input_schema)()
            })).chain(definition.mcp_overrides.iter().map(|tool| serde_json::json!({
                "name": tool.name,
                "transform": match tool.transform {
                    McpArgumentTransform::Identity => "identity",
                    McpArgumentTransform::ClearCapacity => "clear_capacity"
                },
                "inputSchema": (tool.input_schema)()
            }))).collect::<Vec<_>>(),
            "inputSchema": (definition.input_schema)(),
            "outputSchema": (definition.output_schema)()
        })).collect::<Vec<_>>()
    })
}

/// Compact generated metadata consumed by the JavaScript edge transport.
pub fn edge_operation_metadata() -> Value {
    let operations: serde_json::Map<String, Value> = OPERATIONS
        .iter()
        .map(|definition| {
            (
                definition.name.to_owned(),
                serde_json::json!({
                    "passiveWait":definition.passive_wait(),
                    "responseTimeoutSeconds":definition.response_timeout_seconds(),
                    "policy":definition.policy,
                }),
            )
        })
        .collect();
    serde_json::json!({"protocol":PROTOCOL_VERSION,"operations":operations})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_three_round_trip_is_strict() {
        let request = br#"{"protocol":3,"id":"abc","operation":"ping","params":{},"client":{"kind":"codex"}}"#;
        let parsed = parse_request(request).expect("valid request");
        assert_eq!(parsed.operation, "ping");
        assert_eq!(parsed.client.kind, ClientKind::Codex);

        let unknown =
            br#"{"protocol":3,"id":"abc","operation":"ping","params":{},"client":{},"extra":true}"#;
        assert_eq!(
            parse_request(unknown).unwrap_err().code,
            ErrorCode::ProtocolInvalid
        );
    }

    #[test]
    fn protocol_one_is_rejection_only() {
        let request = br#"{"protocol":1,"id":"old","command":"ping","args":{},"client":{}}"#;
        let error = parse_request(request).unwrap_err();
        assert_eq!(error.code, ErrorCode::ProtocolUnsupported);
    }

    #[test]
    fn operation_parameters_reject_unknown_fields_before_dispatch() {
        let request = br#"{"protocol":3,"id":"abc","operation":"user.whoami","params":{"extra":true},"client":{}}"#;
        assert_eq!(
            parse_request(request).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );

        let evidence = br#"{"protocol":3,"id":"abc","operation":"test.evidence.get","params":{"path":"/repo","run_id":"run","extra":true},"client":{}}"#;
        assert_eq!(
            parse_request(evidence).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
        let refresh = br#"{"protocol":3,"id":"abc","operation":"storage.revalidate","params":{"artifact_id":"target","expected_revision":1,"idempotency_key":"refresh","delete":true},"client":{}}"#;
        assert_eq!(
            parse_request(refresh).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
        let mark = br##"{"protocol":3,"id":"abc","operation":"test.evidence.feedback.create","params":{"path":"/repo","run_id":"run","image_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","body":"change this","marks":[{"type":"pin","id":"mark-1","color":"#ef4444","x":0.5,"y":0.5,"extra":true}]},"client":{}}"##;
        assert_eq!(
            parse_request(mark).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }

    #[test]
    fn contract_has_one_typed_ping_definition() {
        let document = contract_document();
        assert_eq!(document["protocol"], 3);
        assert_eq!(document["operations"][0]["name"], "ping");
        assert!(document["operations"][0]["inputSchema"].is_object());
        assert!(document["operations"][0]["outputSchema"].is_object());
    }

    #[test]
    fn repository_health_schema_preserves_component_attribution() {
        let operation = operation("health.repository").expect("health repository operation");
        let schema = serde_json::to_string(&(operation.output_schema)()).unwrap();
        for field in [
            "deployment_id",
            "component",
            "component_type",
            "name",
            "image",
            "state",
            "binding",
            "container_layer",
            "pg_connections",
            "pg_wal_bytes",
            "pg_temp_bytes",
            "pg_database_bytes",
        ] {
            assert!(
                schema.contains(&format!("\"{field}\"")),
                "health repository output omitted {field}"
            );
        }
    }

    #[test]
    fn registry_names_and_mcp_tools_are_unique() {
        let mut operations = std::collections::BTreeSet::new();
        let mut tools = std::collections::BTreeSet::new();
        let mut cli_routes = std::collections::BTreeSet::new();
        for definition in OPERATIONS {
            assert!(operations.insert(definition.name), "duplicate operation");
            assert_eq!(
                definition.cli_routes.is_empty(),
                definition.cli_exclusion.is_some(),
                "{} must declare routes or one deliberate CLI exclusion",
                definition.name
            );
            for route in definition.cli_routes {
                assert!(!route.route.is_empty());
                assert!(cli_routes.insert(route.route), "duplicate CLI route");
                assert_eq!(
                    operation_for_cli_route(route.route)
                        .map(|(operation, candidate)| (operation.name, candidate.dispatch)),
                    Some((definition.name, route.dispatch))
                );
            }
            assert_eq!(
                definition.mcp_names.is_empty() && definition.mcp_overrides.is_empty(),
                definition.mcp_exclusion.is_some(),
                "{} must declare MCP tools or one deliberate exclusion",
                definition.name
            );
        }
        for tool in mcp_tools() {
            assert!(tools.insert(tool.name), "duplicate MCP tool");
        }
        assert_eq!(OPERATIONS.len(), 258);
        assert_eq!(tools.len(), 226);
        for (name, policy) in [
            ("review.snapshot", READ_REPOSITORY_ADMIN),
            ("review.workflows", READ_REPOSITORY_ADMIN),
            ("review.use", APPEND_REPOSITORY_ADMIN),
            ("execution.release", DESTRUCTIVE_SERVER_ADMIN),
            ("agent.runtime.model.save", REVERSIBLE_SERVER_ADMIN),
            (
                "agent.runtime.telegram.upload",
                IDEMPOTENT_APPEND_SERVER_ADMIN,
            ),
            (
                "agent.runtime.telegram.chunk",
                IDEMPOTENT_APPEND_SERVER_ADMIN,
            ),
            ("agent.runtime.telegram.send", APPEND_SERVER_ADMIN),
            ("agent.runtime.telegram.status", READ_SERVER_ADMIN),
            ("test.capacity.preview", READ_REPOSITORY_ADMIN),
            ("test.scratch.hold", IDEMPOTENT_DESTRUCTIVE_REPOSITORY_ADMIN),
            ("agent.hub.key.rename", REVERSIBLE_SERVER_ADMIN),
            ("agent.hub.key.revoke", DESTRUCTIVE_SERVER_ADMIN),
        ] {
            assert_eq!(operation(name).unwrap().policy, policy);
            assert_eq!(
                mcp_tool(&name.replace('.', "_")).map(|tool| tool.operation.name),
                Some(name)
            );
        }
        for name in ["storage.build", "storage.capacity"] {
            let definition = operation(name).expect("managed build operation");
            assert_eq!(definition.policy.scope, Scope::Server);
            assert_eq!(definition.policy.role, Role::Administrator);
            assert_eq!(
                mcp_tool(&name.replace('.', "_")).map(|tool| tool.operation.name),
                Some(name)
            );
        }
        for name in ["agent.hub.console.rooms", "agent.hub.console.file"] {
            let definition = operation(name).expect("Console hub read operation");
            assert_eq!(definition.policy.scope, Scope::Server);
            assert_eq!(definition.policy.role, Role::Viewer);
            assert_eq!(definition.policy.effect, Effect::Read);
            assert_eq!(
                mcp_tool(&name.replace('.', "_")).map(|tool| tool.operation.name),
                Some(name),
                "Console hub reads retain their explicit MCP operation mapping"
            );
        }
        for name in [
            "project.checkout.remove.plan.status",
            "project.checkout.remove.plan.cancel",
            "project.checkout.artifact.list",
            "project.checkout.artifact.adopt",
            "project.checkout.artifact.detach",
            "project.checkout.relocate.rebind",
        ] {
            assert!(
                operations.contains(name),
                "missing Explorer operation {name}"
            );
        }
        assert_eq!(
            operation("project.refresh").unwrap().policy.role,
            Role::Viewer
        );
        assert_eq!(
            operation("project.branch.commits.refresh")
                .unwrap()
                .policy
                .role,
            Role::Viewer
        );
        for (name, policy) in [
            (
                "project.checkout.remove.start",
                DESTRUCTIVE_PROJECT_OPERATOR,
            ),
            ("project.checkout.remove.job", READ_SERVER_VIEWER),
            (
                "project.checkout.remove.cancel",
                REVERSIBLE_PROJECT_OPERATOR,
            ),
        ] {
            let definition = operation(name).unwrap();
            assert_eq!(definition.policy, policy);
            assert!(!definition.long_running() && !definition.passive_wait());
            assert_eq!(definition.response_timeout_seconds(), Some(100));
            let tool = mcp_tool(&name.replace('.', "_")).unwrap();
            assert_eq!(tool.operation.id, definition.id);
        }
        for name in [
            "project.checkout.remove.plan.status",
            "project.job.status",
            "storage.job.status",
        ] {
            assert_eq!(
                operation(name).unwrap().response_timeout_seconds(),
                Some(10)
            );
        }
        assert_eq!(
            operation("project.branch.retire").unwrap().policy.role,
            Role::Administrator
        );
        assert_eq!(
            operation("project.checkout.relocate.rebind")
                .unwrap()
                .policy,
            REVERSIBLE_SERVER_ADMIN,
            "stopped Compose rebind must retain its administrative write guard"
        );
        assert_eq!(
            mcp_tool("project_checkout_relocate_rebind").map(|tool| tool.operation.name),
            Some("project.checkout.relocate.rebind")
        );
        let recorded_contract: Value = serde_json::from_str(include_str!(
            "../../../contracts/devcoordinator2-v3.schema.json"
        ))
        .expect("checked-in protocol contract");
        let recorded_edge: Value =
            serde_json::from_str(include_str!("../../../edge/lib/operations.json"))
                .expect("checked-in edge operation metadata");
        assert!(
            recorded_contract == contract_document() && recorded_edge == edge_operation_metadata(),
            "generated CLI/MCP and edge contracts drifted; run devcoordinator2-tooling contract export"
        );
        assert_eq!(cli_routes.len(), OPERATIONS.len());
        let discovered = catalog_summary("storage.");
        assert!(
            discovered["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|op| op["name"] == "storage.revalidate")
        );
        let refresh = operation_schema("storage.revalidate").unwrap();
        assert_eq!(refresh["policy"]["role"], "administrator");
        assert_eq!(refresh["policy"]["idempotent"], true);
        assert_eq!(refresh["inputSchema"]["additionalProperties"], false);
        assert_eq!(
            refresh["inputSchema"]["required"],
            serde_json::json!(["artifact_id", "expected_revision", "idempotency_key"])
        );
        assert_eq!(
            mcp_tool("storage_revalidate").unwrap().operation.name,
            "storage.revalidate"
        );
    }

    #[test]
    fn recovery_guidance_round_trips_and_is_bounded() {
        let error = ProtocolError::new(ErrorCode::TestsDraining, "tests are draining")
            .with_recovery(recovery::Guidance {
                class: recovery::Class::Transient,
                retryable: false,
                waitable: true,
                safe_to_continue: true,
                state: Some("draining".into()),
                reason: "wait for admission to reopen".into(),
                run_id: None,
                deployment_id: None,
                generation: None,
                repository_id: None,
                options: vec![recovery::RecoveryOption {
                    id: "wait".into(),
                    action: recovery::Action::Wait,
                    operation: Some("test.admission.wait".into()),
                    effect: "wait".into(),
                    target: None,
                    cost: Some("bounded".into()),
                    risk: Some("none".into()),
                    prerequisites: vec![],
                    independent_work_safe: true,
                    user_action_required: false,
                }],
                field_errors: vec![],
                example: None,
            });
        let response = ResponseEnvelope::failure("abc", error);
        let encoded = encode_response(&response);
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.contains("test.admission.wait"));
        assert!(text.contains("safe_to_continue"));

        // A new plan or a fresh selection is a distinct operation. The
        // original destructive or evidence-bound request stays refused.
        for (code, message, next) in [
            (
                ErrorCode::StorageConflict,
                "plan_expired",
                "storage.cleanup.plan",
            ),
            (
                ErrorCode::StorageBlocked,
                "plan_expired",
                "storage.cleanup.plan",
            ),
            (
                ErrorCode::StorageConflict,
                "project_changed",
                "project.checkout.remove.plan",
            ),
            (
                ErrorCode::StorageBlocked,
                "worktree_index_review_required",
                "project.checkout.remove.plan",
            ),
            (
                ErrorCode::StorageBlocked,
                "next_build_inputs_changed",
                "storage.artifact.get",
            ),
            (
                ErrorCode::StorageConflict,
                "approval_receipt_expired",
                "project.checkout.remove.plan",
            ),
            (
                ErrorCode::TestStartFailed,
                "retry evidence is stale for current source or config",
                "test.start",
            ),
        ] {
            let response = ResponseEnvelope::failure("abc", ProtocolError::new(code, message));
            let wire = encode_response(&response);
            let decoded: ResponseEnvelope = serde_json::from_slice(&wire).unwrap();
            let ResponseEnvelope::Failure { error, .. } = decoded else {
                panic!("expected refusal")
            };
            let advice = error.recovery.unwrap();
            assert_eq!(advice.class, recovery::Class::Conflict, "{message}");
            assert!(!advice.retryable && !advice.waitable && advice.safe_to_continue);
            let option = &advice.options[0];
            assert_eq!(option.operation.as_deref(), Some(next));
            assert!(!matches!(
                option.action,
                recovery::Action::Retry | recovery::Action::Replace
            ));
            assert!(!option.prerequisites.is_empty());
            assert!(
                operation(next).is_some_and(|op| !op.policy.destructive() || next == "test.start")
            );
        }
        for (request, code, message, next) in [
            (
                OperationId::ProjectCheckoutRemoveStart,
                ErrorCode::StorageConflict,
                "plan_expired",
                "project.checkout.remove.plan",
            ),
            (
                OperationId::ProjectCheckoutRemoveApprove,
                ErrorCode::StorageConflict,
                "artifact_changed",
                "project.checkout.get",
            ),
            (
                OperationId::StorageCleanupStart,
                ErrorCode::StorageConflict,
                "artifact_changed",
                "storage.artifact.get",
            ),
            (
                OperationId::TestStart,
                ErrorCode::TestsDraining,
                "draining",
                "test.admission.wait",
            ),
            (
                OperationId::ProjectBranchUpdate,
                ErrorCode::ConfigurationConflict,
                "the record changed; refresh before editing",
                "project.branch.get",
            ),
        ] {
            let body = ProtocolError::new(code, message)
                .in_operation(request)
                .into_body();
            let advice = body.recovery.unwrap();
            assert_eq!(advice.options[0].operation.as_deref(), Some(next));
            assert!(!advice.retryable);
            assert_eq!(advice.waitable, code == ErrorCode::TestsDraining);
            let explicit = recovery::Guidance::transient("specific guidance", "blocked");
            let body = ProtocolError::new(code, message)
                .with_recovery(explicit.clone())
                .in_operation(request)
                .into_body();
            assert_eq!(body.recovery.as_deref(), Some(&explicit));
        }
        // The stored job predates optional advice. Only the matching status
        // read can offer a next step, without echoing arbitrary diagnostics.
        let prior = serde_json::json!({
            "job_id":"sj-test", "kind":"revalidate", "state":"failed",
            "created_at_ms":12, "completed_at_ms":15, "actor":"fixture",
            "receipts":[{"artifact_id":"sa-test","status":"blocked","code":"artifact_changed"}],
            "reclaimed_bytes":0, "error_code":"artifact_changed"
        });
        let mut job: storage::Job = serde_json::from_value(prior).unwrap();
        check_terminal_cleanup_guidance(job.clone());
        for reason in [
            "git_owner_unknown",
            "worktree_membership_changed",
            "configured_checkout_revalidation_required",
            "tracked_source",
            "configured_root_identity_changed",
            "revalidation_root_membership_changed",
        ] {
            let mut held = job.clone();
            held.error_code = Some(reason.into());
            held.receipts[0].code = held.error_code.clone();
            held.populate_recovery();
            let advice = held
                .recovery
                .as_ref()
                .expect("specific Git or configured root hold");
            assert!(!advice.retryable && !advice.waitable && advice.example.is_none());
            assert_eq!(advice.reason, reason);
            assert_eq!(
                advice.options[0].operation.as_deref(),
                Some("storage.artifact.get")
            );
            assert_eq!(advice.options[0].target.as_deref(), Some("sa-test"));
            let detail = advice.options[0].prerequisites.join(" ");
            if reason == "configured_checkout_revalidation_required" {
                assert!(detail.contains("storage.revalidate") && detail.contains("new"));
            }
            held.receipts[0].removed_at_ms = Some(15);
            held.populate_recovery();
            assert!(
                held.recovery.is_none(),
                "must not replay a completed effect"
            );
            held.kind = "checkout_review".into();
            held.receipts.clear();
            held.populate_recovery();
            assert!(
                held.recovery.is_none(),
                "must not advise storage checks for a checkout review"
            );
        }
        assert!(job.recovery.is_none());
        job.populate_recovery();
        let status = serde_json::to_value(&job).unwrap();
        assert_eq!(status["recovery"]["retryable"], false);
        assert_eq!(
            status["recovery"]["options"][0]["operation"],
            "storage.artifact.get"
        );
        assert_eq!(status["recovery"]["options"][0]["target"], "sa-test");
        job.state = storage::JobState::Running;
        job.populate_recovery();
        assert!(job.recovery.is_none());
        job.state = storage::JobState::Failed;
        job.kind = "cleanup".into();
        job.populate_recovery();
        assert!(job.recovery.is_none());
        job.kind = "checkout_review".into();
        job.receipts.clear();
        job.error_code = Some("checkout_git_membership_changed".into());
        job.populate_recovery();
        let advice = job.recovery.as_ref().expect("failed checkout review");
        assert_eq!(
            advice.options[0].operation.as_deref(),
            Some("project.refresh")
        );
        assert_eq!(advice.reason, "checkout_git_membership_changed");
        assert!(!advice.retryable && !advice.waitable && advice.example.is_none());
        let steps = advice.options[0].prerequisites.join(" ");
        assert!(steps.contains("project.checkout.remove.plan") && steps.contains("new"));
        for (reason, next) in [
            ("checkout_nested_artifact_changed", "project.checkout.get"),
            (
                "checkout_artifact_identity_unverified",
                "project.checkout.artifact.list",
            ),
            ("checkout_artifact_limit_exceeded", "project.checkout.get"),
            ("checkout_git_inventory_incomplete", "project.refresh"),
            ("checkout_review_failed", "project.checkout.get"),
        ] {
            job.error_code = Some(reason.into());
            job.populate_recovery();
            let recovery = job.recovery.as_ref().expect("specific review guidance");
            assert_eq!(recovery.reason, reason);
            assert_eq!(recovery.options[0].operation.as_deref(), Some(next));
            assert!(!recovery.retryable && !recovery.waitable && recovery.example.is_none());
            if reason == "checkout_nested_artifact_changed" {
                let steps = recovery.options[0].prerequisites.join(" ");
                assert!(steps.contains("storage.scan") && steps.contains("storage.job.status"));
            }
        }
        job.error_code = Some("unclassified native failure".into());
        job.populate_recovery();
        assert!(job.recovery.is_none());
        job.kind = "revalidate".into();
        job.error_code = Some("unclassified native failure".into());
        job.populate_recovery();
        assert!(
            serde_json::to_value(&job)
                .unwrap()
                .get("recovery")
                .is_none()
        );
        for (code, message) in [
            (ErrorCode::StorageBlocked, "ownership_conflict"),
            (ErrorCode::StorageConflict, "idempotency_key_reused"),
            (ErrorCode::PermissionDenied, "plan_expired"),
            (
                ErrorCode::TestStartFailed,
                "retry origin is not a complete run",
            ),
            (ErrorCode::AuthorizationRequired, "approval is missing"),
        ] {
            let advice = ProtocolError::new(code, message)
                .into_body()
                .recovery
                .unwrap();
            assert!(!advice.retryable && !advice.waitable);
            assert!(
                advice
                    .options
                    .iter()
                    .all(|option| option.operation.is_none())
            );
        }
    }

    fn check_terminal_cleanup_guidance(mut job: storage::Job) {
        use OperationId as Op;
        use storage::{Effect, JobState};
        let mut plan: storage::CleanupPlan = serde_json::from_value(serde_json::json!({
            "plan_id":"sp-reviewed", "created_at_ms":12, "expires_at_ms":14,
            "items":[{"artifact_id":"sa-test","revision":1,"name":"/private/fixture",
                "kind":"build_output","effect":"rebuildable","blockers":[]}],
            "automatic":false,"ready":true,"reclaimable_bytes":4,"includes_persistent_data":false
        }))
        .unwrap();
        job.kind = "cleanup".into();
        job.plan_id = Some(plan.plan_id.clone());
        job.error_code = Some("cleanup_has_blocked_items".into());
        for (source, reason, operation) in [
            (
                Op::StorageCleanupStart,
                "git_owner_unknown",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "worktree_membership_changed",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "tracked_source",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "configured_checkout_revalidation_required",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "revalidation_root_membership_changed",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "configured_root_identity_changed",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "plan_expired",
                Op::StorageCleanupPlan,
            ),
            (
                Op::StorageCleanupStart,
                "artifact_changed",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "activity_changed",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "checks_expired",
                Op::StorageArtifactGet,
            ),
            (
                Op::StorageCleanupStart,
                "active_lease",
                Op::StorageArtifactGet,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "plan_expired",
                Op::ProjectCheckoutRemovePlan,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "approval_receipt_expired",
                Op::ProjectCheckoutRemovePlan,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "approval_receipt_target_changed",
                Op::ProjectCheckoutRemovePlan,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "project_changed",
                Op::ProjectCheckoutRemovePlan,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "checkout_git_membership_changed",
                Op::ProjectRefresh,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "checkout_git_head_changed",
                Op::ProjectCheckoutGet,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "checkout_contents_changed",
                Op::ProjectCheckoutGet,
            ),
            (
                Op::ProjectCheckoutRemoveStart,
                "checkout_retained_copy_changed",
                Op::ProjectCheckoutGet,
            ),
        ] {
            let checkout = source == Op::ProjectCheckoutRemoveStart;
            plan.items[0].effect = if checkout {
                Effect::SourceWorktree
            } else {
                Effect::Rebuildable
            };
            plan.items[0].kind = if checkout {
                storage::Kind::Worktree
            } else {
                storage::Kind::BuildOutput
            };
            job.receipts[0].code = Some(reason.into());
            job.populate_recovery();
            assert!(
                job.recovery.is_none(),
                "bare job does not identify a plan type"
            );
            job.populate_cleanup_recovery(&plan, source);
            let response = ResponseEnvelope::success("fixture", &job).unwrap();
            let encoded = encode_response(&response);
            let ResponseEnvelope::Success { data, .. } = serde_json::from_slice(&encoded).unwrap()
            else {
                panic!("status did not serialize")
            };
            assert_eq!(data["error_code"], "cleanup_has_blocked_items");
            assert_eq!(data["receipts"][0]["code"], reason);
            let advice = &data["recovery"];
            assert_eq!(advice["reason"], reason);
            assert_eq!(advice["retryable"], false);
            assert_eq!(advice["waitable"], false);
            assert!(advice["example"].is_null());
            assert!(!advice.to_string().contains("/private/"));
            assert_eq!(advice["options"][0]["operation"], operation.name());
            assert!(
                !super::operation(operation.name())
                    .unwrap()
                    .policy
                    .destructive()
            );
        }
        let source = Op::StorageCleanupStart;
        plan.items[0].effect = Effect::Rebuildable;
        plan.items[0].kind = storage::Kind::BuildOutput;
        for code in [
            "explicitly_protected",
            "protected_source_or_credentials",
            "checkout_git_membership_changed",
            "project_changed",
            "artifact_changed /private/fixture",
            "storage_worker_interrupted",
        ] {
            job.receipts[0].code = Some(code.into());
            job.populate_cleanup_recovery(&plan, source);
            assert!(job.recovery.is_none(), "{code}");
        }
        job.receipts[0].code = Some("artifact_changed".into());
        for state in [
            JobState::Queued,
            JobState::Running,
            JobState::Cancelling,
            JobState::Cancelled,
            JobState::Completed,
        ] {
            job.state = state;
            job.populate_cleanup_recovery(&plan, source);
            assert!(job.recovery.is_none());
        }
        job.state = JobState::Partial;
        for status in ["removed", "partial", "cancelled"] {
            job.receipts[0].status = status.into();
            job.populate_cleanup_recovery(&plan, source);
            assert!(job.recovery.is_none());
        }
        job.receipts[0].status = "blocked".into();
        for effect in [
            Effect::PermanentData,
            Effect::RecoveryCopy,
            Effect::RetainedEvidence,
            Effect::Unknown,
        ] {
            plan.items[0].effect = effect;
            job.populate_cleanup_recovery(&plan, source);
            assert!(job.recovery.is_none());
        }
        plan.items[0].effect = Effect::Rebuildable;
        job.receipts[0].artifact_id = "/private/fixture".into();
        job.populate_cleanup_recovery(&plan, source);
        assert!(job.recovery.is_none());
        plan.items[0]
            .artifact_id
            .clone_from(&job.receipts[0].artifact_id);
        job.populate_cleanup_recovery(&plan, source);
        assert!(
            job.recovery.is_none(),
            "unsafe IDs cannot be offered as a target"
        );
    }

    #[test]
    fn clear_capacity_tool_has_empty_input_and_normalizes_to_null() {
        let clear = mcp_tool("test_capacity_clear").expect("clear tool");
        (clear.validate_params)(&serde_json::json!({})).expect("empty params");
        assert_eq!(
            clear.transform.apply(serde_json::json!({})),
            serde_json::json!({"cap": null})
        );
        assert_eq!(clear.operation.name, "test.capacity.set");
        let contract = contract_document();
        let exported = contract["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["name"] == "test.capacity.set")
            .unwrap();
        assert!(
            exported["mcpTools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "test_capacity_clear"
                    && tool["transform"] == "clear_capacity")
        );
    }

    #[test]
    fn governed_test_operations_use_finite_and_extended_execution_profiles() {
        for name in ["test.start", "test.retry"] {
            let definition = operation(name).expect("test operation");
            assert!(definition.long_running(), "{name} must be finite work");
            assert_eq!(definition.response_timeout_seconds(), None);
        }
        for name in [
            "test.status",
            "test.log.catalog",
            "test.log.tail",
            "test.log.search",
            "test.log.range",
            "completion.check",
            "test.log.failure_context",
            "test.artifact.catalog",
            "test.artifact.file",
            "health.summary",
        ] {
            let definition = operation(name).expect("read operation");
            assert!(!definition.long_running(), "{name} must remain a read");
            assert_eq!(definition.response_timeout_seconds(), Some(20));
        }
    }

    #[test]
    fn relocation_operations_wait_for_the_bounded_fingerprint_review() {
        for name in [
            "project.checkout.relocate.prepare",
            "project.checkout.relocate.rebind",
            "project.checkout.relocate.verify",
            "project.checkout.relocate.commit",
            "project.checkout.relocate.cancel",
        ] {
            let definition = operation(name).expect("relocation operation");
            assert!(
                definition.long_running(),
                "{name} must wait for its bounded native review"
            );
            assert_eq!(definition.response_timeout_seconds(), None);
        }
        let old_request = serde_json::json!({"project_id":"p","repository_id":"r","worktree_id":"w","old_path":"/old","new_path":"/new","expected_checkout_revision":1,"idempotency_key":"legacy-exact-key","allow_stopped_compose_rebind":false});
        let decoded: project::relocation::Prepare =
            serde_json::from_value(old_request.clone()).unwrap();
        assert!(decoded.module_member_moves.is_none());
        assert_eq!(
            serde_json::to_value(decoded).unwrap(),
            old_request,
            "an old exact idempotency request must not acquire a new serialized field"
        );
        let mut cohort = old_request;
        cohort["module_member_moves"] = serde_json::json!([{"old_path":"/actual-module-working-tree","new_path":"/declared-target"}]);
        let operation = operation("project.checkout.relocate.prepare").unwrap();
        assert!((operation.validate_params)(&cohort).is_ok());
        cohort["module_member_moves"][0]["admin_as_source"] = true.into();
        assert!(
            (operation.validate_params)(&cohort).is_err(),
            "nested cohort move fields remain strict through CLI/MCP dispatch"
        );
    }

    #[test]
    fn every_operation_has_a_strict_concrete_contract() {
        let contract = contract_document();
        for operation in contract["operations"].as_array().expect("operations") {
            assert_eq!(
                operation["inputSchema"]["additionalProperties"], false,
                "{} input is not strict",
                operation["name"]
            );
            let output = operation["outputSchema"].to_string();
            assert!(!output.contains("ObjectData"));
            assert!(!output.contains("PendingDomainResult"));
        }
    }
}
