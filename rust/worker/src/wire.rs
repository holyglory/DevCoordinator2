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

/// Private bearer values travel only on the approved controller's permit
/// and the existing authenticated RPC. Queue entries contain no credentials.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TicketKey(pub String);

impl std::fmt::Debug for TicketKey {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("[private ticket key]")
    }
}

impl TicketKey {
    pub fn verifier(&self) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(self.0.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketGrant {
    pub id: String,
    pub worker_id: String,
    pub origin: String,
    pub controller_key: TicketKey,
    pub wrapper_key: TicketKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TicketStep {
    Activate,
    Preflight,
    Take {
        demand: Demand,
    },
    Inspect,
    Result {
        sha256: String,
        bytes: u64,
        exit_code: i32,
    },
    Received {
        sha256: String,
    },
    Cleaned {
        sha256: String,
    },
    Release,
    CancelUnstarted,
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
    /// False for older workers and peers without the verified ticket protocol.
    #[serde(default)]
    pub verified_transport_return: bool,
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
    ReserveTicket {
        claim: TransportClaim,
        worker_id: String,
        controller_sha256: String,
        wrapper_sha256: String,
    },
    Ticket {
        id: String,
        origin: String,
        worker_id: String,
        key: TicketKey,
        step: TicketStep,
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
    /// True exactly once, in the committed handoff reply to the wrapper.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub launch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<TransportClaim>,
}
