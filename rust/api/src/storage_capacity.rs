//! Server-admin diagnostics for the filesystems used by registered build roots.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub measured_at_ms: u64,
    pub filesystems: Vec<Filesystem>,
    pub unavailable_build_roots: u64,
    /// Timestamp published by discovery. Check coverage_gaps before relying on it.
    pub last_scan_at_ms: Option<u64>,
    pub scan_age_ms: Option<u64>,
    /// No discovery timestamp within the hourly cadence.
    pub scan_overdue: bool,
    /// The timestamp itself is outside the inventory freshness window.
    pub scan_stale: bool,
    pub coverage_gaps: Vec<String>,
    pub queued_scans: u64,
    /// Includes scans that are cancelling.
    pub running_scans: u64,
    /// Unfinished scans older than the inventory freshness period.
    pub overdue_scans: u64,
    pub oldest_pending_scan_age_ms: Option<u64>,
    /// Latest 20 failed or partial cleanup, revalidation and scan jobs within 24 hours.
    pub recent_failures: Vec<Failure>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub job_id: String,
    pub kind: String,
    pub state: String,
    pub completed_at_ms: u64,
    pub error_code: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Pressure {
    Normal,
    Accelerated,
    Urgent,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filesystem {
    pub filesystem_id: String,
    pub build_roots: u64,
    pub capacity_bytes: u64,
    pub used_bytes: u64,
    /// Space available to unprivileged builds, excluding the filesystem reserve.
    pub available_bytes: u64,
    pub pressure: Pressure,
    /// Latest measured sizes per distinct resource, including expired observations.
    pub last_measured_bytes: u64,
    /// Fresh measurements only. Both totals exclude measured descendants of measured parents.
    pub fresh_measured_bytes: u64,
    pub expired_resources: u64,
    pub unmeasured_resources: u64,
    /// Used space outside fresh inventory. Includes data unrelated to builds.
    /// Approximate because measurements are asynchronous and can share physical blocks.
    pub unaccounted_bytes_estimate: u64,
    /// Amount by which fresh measurements exceed current filesystem usage.
    pub overcount_bytes: u64,
}
