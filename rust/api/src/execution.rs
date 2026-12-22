//! Execution inventory is separate from application listener registrations.
use devcoordinator2_worker::{Demand, Health};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Versioned, machine-readable behavior shared by every execution host.
///
/// The values are intentionally descriptive rather than inferred from a
/// particular operating system. A caller can use this contract together with
/// the host's advertised platform and devices before submitting a job.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecutionContract {
    pub version: u32,
    pub demand: DemandContract,
    pub runtime: RuntimeContract,
    pub reservation: ReservationContract,
    pub outputs: OutputContract,
}

impl Default for ExecutionContract {
    fn default() -> Self {
        Self {
            version: 1,
            demand: DemandContract::default(),
            runtime: RuntimeContract::default(),
            reservation: ReservationContract::default(),
            outputs: OutputContract::default(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DemandContract {
    pub exclusive_semantics: String,
    pub generic_resource_match: String,
    pub gpu_example: String,
    pub unadvertised_device: String,
    pub cpu_limit_percent: u8,
    pub sustained_cpu_seconds: u64,
    pub local_resource_constraints: String,
    pub device_prefix: String,
    pub device_label_source: String,
    pub device_match: String,
    pub legacy_wrappers_coordinate: bool,
    pub automatic_physical_device_detection: bool,
    pub quiet_cpu_percent_max: u8,
    pub quiet_seconds: u64,
    pub quiet_requires_no_active_jobs: bool,
    pub external_conditions_guaranteed: bool,
}

impl Default for DemandContract {
    fn default() -> Self {
        Self {
            exclusive_semantics: "exact_named_worker_lock".into(),
            generic_resource_match: "exact_name_and_both_jobs_must_request_it".into(),
            gpu_example: "Use demand.exclusive=[\"gpu\"] on every participating job. Set demand.quiet=true for measurements. Verify hardware separately. Approved DC2_TRANSPORT controllers share these locks with health.transport_claims=true. For authenticated single-launch handoff and recovery require verified_return=true and health.verified_transport_return=true. The existing controller must retain its grant, verify the result and obtain wrapper cleanup acknowledgement. The worker checks absence only for its ticket directory. See docs/execution-hosts.md.".into(),
            unadvertised_device: "waits_with_device_unavailable_until_advertised_in_health.devices".into(),
            cpu_limit_percent: devcoordinator2_worker::CPU_HOT as u8,
            sustained_cpu_seconds: devcoordinator2_worker::CPU_WINDOW,
            local_resource_constraints: "cores_memory_mb_disk_mb_and_worker_admission_state".into(),
            device_prefix: "device:".into(),
            device_label_source: "health.devices_from_devices_json".into(),
            device_match: "exact_advertised_label".into(),
            legacy_wrappers_coordinate: false,
            automatic_physical_device_detection: false,
            quiet_cpu_percent_max: devcoordinator2_worker::QUIET_CPU as u8,
            quiet_seconds: devcoordinator2_worker::QUIET_WINDOW,
            quiet_requires_no_active_jobs: true,
            external_conditions_guaranteed: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeContract {
    pub ordinary_working_directory: String,
    pub native_working_directory: String,
    pub ordinary_profile: String,
    pub native_profile: String,
    pub supervision: String,
    pub platform_selection: String,
    pub stdin: String,
    pub stdout: String,
    pub stderr: String,
    pub live_duplex_pipe: bool,
    pub reverse_forwarding: bool,
}

impl Default for RuntimeContract {
    fn default() -> Self {
        Self {
            ordinary_working_directory: "private_job_work_directory".into(),
            native_working_directory: "private_job_work_directory".into(),
            ordinary_profile: "disposable_job_profile".into(),
            native_profile: "destination_user_profile".into(),
            supervision: "resident_worker_reconciles_process".into(),
            platform_selection: "inspect_host_platform_os_and_arch".into(),
            stdin: "null".into(),
            stdout: "stdout.log".into(),
            stderr: "stderr.log".into(),
            live_duplex_pipe: false,
            reverse_forwarding: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReservationContract {
    pub max_seconds: u32,
    pub requires_commit: bool,
    pub timeout_behavior: String,
}

impl Default for ReservationContract {
    fn default() -> Self {
        Self {
            max_seconds: 3600,
            requires_commit: true,
            timeout_behavior: "reservation_expires_without_start".into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputContract {
    pub required_files: Vec<String>,
    #[serde(default)]
    pub output_files: String,
    #[serde(default)]
    pub hold_for_review: String,
    pub declared_output_prefix: String,
    pub result_bundle: String,
    pub logs_preserved_on_collection_failure: bool,
    pub incomplete_outputs: String,
    pub workspace_cleanup: String,
    pub release_residue: String,
    pub per_job_record_zero_guarantee: bool,
}

impl Default for OutputContract {
    fn default() -> Self {
        Self {
            required_files: vec![
                "stdout.log".into(),
                "stderr.log".into(),
                "result.json".into(),
            ],
            declared_output_prefix: "outputs/".into(),
            output_files: "Use output_files for exact regular files on hosts advertising health.exact_output_files. A descendant can satisfy outputs but never output_files.".into(),
            hold_for_review: "Set hold_for_review to retain a verified bundle in review_pending until execution.release with its exact id and result_sha256. Incomplete results always require recovery.".into(),
            result_bundle: "result.tar.gz".into(),
            logs_preserved_on_collection_failure: true,
            incomplete_outputs: "outputs_incomplete holds the workspace when declared files cannot be verified or an older launch_failed report leaves the start uncertain. Inspect execution.result, check for existing work before retrying, recover files via SSH and only then call execution.release with id and result_sha256.".into(),
            workspace_cleanup: "private_workspace_removed_after_verified_release".into(),
            release_residue: "hashed_job_and_request_ids_result_digest_and_resource_history"
                .into(),
            per_job_record_zero_guarantee: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    pub action: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    pub target: String,
    pub online: bool,
    pub paused: bool,
    pub last_seen: Option<u64>,
    pub health: Option<Health>,
    pub problem: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Inventory {
    /// Read once per inventory. Combine with each host's health and online state.
    pub contract: ExecutionContract,
    pub hosts: Vec<Host>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Device {
    pub name: String,
    pub os: String,
    pub target: String,
    pub online: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Devices {
    pub devices: Vec<Device>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = strict_action)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Configure {
    Add { name: String, target: String },
    Pause { name: String, paused: bool },
    Remove { name: String },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    pub host: String,
    pub repository_id: String,
    pub path: String,
    pub title: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Literal relative regular files. Requires health.exact_output_files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<String>,
    /// Keep a complete workspace until a digest-bound execution.release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_for_review: bool,
    /// Relative regular files. Omit for all currently present tracked files.
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    /// See execution.list contract.demand. Exact locks such as "gpu" require
    /// every participant to opt in. A "device:" label must be advertised.
    pub demand: Demand,
    #[serde(default)]
    /// Use the SSH user's profile. Both modes use a job directory and log
    /// stdout and stderr. Neither mode supports interactive input or tunnels.
    pub native: bool,
    #[serde(default)]
    pub reservation_seconds: u32,
    pub idempotency_key: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub id: String,
}
/// Only after reviewing the verified bundle and recovering any missing files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub id: String,
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub result_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    pub id: String,
    pub host: String,
    pub phase: String,
    pub problem: Option<String>,
    pub exit_code: Option<i32>,
    pub result_sha256: Option<String>,
    pub source_sha256: Option<String>,
    pub attempts: u32,
    #[serde(default)]
    pub refusal: Option<Refusal>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Read {
    pub id: String,
    #[serde(default)]
    pub offset: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResultChunk {
    pub sha256: String,
    pub total: u64,
    pub offset: u64,
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = strict_action)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Broker {
    Sync {
        active: Vec<devcoordinator2_worker::QueueItem>,
    },
    Admit {
        item: devcoordinator2_worker::QueueItem,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Admission {
    pub granted: bool,
    pub health: Option<Health>,
}

// MCP clients require an object with named fields at the top level. Keep
// the generated, closed oneOf branches so each action still requires and
// accepts exactly its own fields.
fn strict_action(schema: &mut schemars::Schema) {
    use serde_json::{Map, json};
    let mut fields = Map::new();
    let mut actions = Vec::new();
    for variant in schema
        .get("oneOf")
        .and_then(|v| v.as_array())
        .expect("tagged action")
    {
        let properties = variant["properties"].as_object().expect("action fields");
        actions.push(properties["action"]["const"].clone());
        fields.extend(properties.clone());
    }
    fields.insert("action".into(), json!({"type":"string","enum":actions}));
    schema.insert("type".into(), json!("object"));
    schema.insert("required".into(), json!(["action"]));
    schema.insert("properties".into(), fields.into());
    schema.insert("additionalProperties".into(), false.into());
}
