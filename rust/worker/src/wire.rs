use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Demand {
    /// Unsupplied estimates use the history for this command and project.
    pub cores: u32,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub exclusive: Vec<String>,
    pub quiet: bool,
}
/// A reviewed controller operates the destination over its own existing
/// transport. No command, input payload, or job workspace is created here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportClaim {
    pub id: String,
    pub origin: String,
    pub project: String,
    pub title: String,
    pub demand: Demand,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub origin: String,
    pub project: String,
    pub title: String,
    pub command: Vec<String>,
    pub demand: Demand,
    pub native: bool,
    pub outputs: Vec<String>,
    /// Omit defaults so old request hashes and strict v1 peers still match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_for_review: bool,
    pub source_sha256: String,
    pub source_bytes: u64,
    pub reservation_seconds: u32,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Metrics {
    pub cores: u32,
    pub cpu_percent: f32,
    pub memory_mb: u64,
    pub available_mb: u64,
    pub disk_mb: u64,
    pub free_mb: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueueItem {
    pub id: String,
    pub origin: String,
    pub project: String,
    pub title: String,
    pub local: bool,
    pub phase: String,
    pub reason: String,
    pub since: u64,
    pub demand: Demand,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Health {
    pub worker_id: String,
    pub version: u32,
    /// This worker enforces exact regular-file declarations before packing.
    #[serde(default)]
    pub exact_output_files: bool,
    #[serde(default)]
    pub transport_claims: bool,
    pub os: String,
    pub arch: String,
    pub coordinator: bool,
    pub accepting: bool,
    pub sampled_at: u64,
    pub metrics: Metrics,
    pub queue: Vec<QueueItem>,
    pub projects: Vec<String>,
    pub devices: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Health,
    Transport {
        claim: TransportClaim,
    },
    ActivateTransport {
        id: String,
        origin: String,
    },
    ReleaseTransport {
        id: String,
        origin: String,
    },
    Pause {
        paused: bool,
    },
    Begin {
        job: Job,
    },
    Write {
        id: String,
        offset: u64,
        data: String,
    },
    Submit {
        id: String,
    },
    Commit {
        id: String,
    },
    Status {
        id: String,
    },
    Read {
        id: String,
        offset: u64,
    },
    Ack {
        id: String,
        sha256: String,
    },
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub error: Option<String>,
    pub health: Option<Health>,
    pub phase: String,
    pub offset: u64,
    pub data: String,
    pub result_sha256: String,
    pub result_bytes: u64,
    pub exit_code: Option<i32>,
}
