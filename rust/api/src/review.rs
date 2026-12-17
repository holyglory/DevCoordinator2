use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::results::{
    UsageActivity, UsageCoverage, UsageSemantics, UsageTime, UsageTools, UsageTotals,
};

pub const MAX_PAGE_OFFSET: u32 = 100_000;
pub const MAX_PAGE_LIMIT: u8 = 10;
pub const MAX_OUTCOME_LIMIT: u32 = 50;

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    pub repository_id: String,
    pub workstream_id: Option<String>,
    pub window_start_ms: u64,
    pub window_end_ms: u64,
    #[serde(default)]
    #[schemars(range(min = 0, max = MAX_PAGE_OFFSET))]
    pub offset: u32,
    #[serde(default = "page_limit")]
    #[schemars(range(min = 1, max = MAX_PAGE_LIMIT))]
    pub limit: u8,
    pub before_decision_seq: Option<u32>,
    pub outcome_cursor: Option<String>,
    #[schemars(range(min = 1, max = MAX_OUTCOME_LIMIT))]
    pub outcome_limit: Option<u32>,
}

pub fn page_limit() -> u8 {
    MAX_PAGE_LIMIT
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub record_id: Option<String>,
    pub expected_revision: u32,
    pub record: ReviewRecord,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Show {
    pub repository_id: String,
    pub record_id: Option<String>,
    #[serde(default)]
    #[schemars(range(min = 0, max = MAX_PAGE_OFFSET))]
    pub offset: u32,
    #[serde(default = "page_limit")]
    #[schemars(range(min = 1, max = MAX_PAGE_LIMIT))]
    pub limit: u8,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub reference: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewRecord {
    /// Use version 2 for new writes. Version 1 receipts remain readable.
    pub version: u8,
    pub repository_id: String,
    pub project_id: String,
    pub workstream_id: Option<String>,
    pub window_start_ms: u64,
    pub window_end_ms: u64,
    pub outcome_id: Option<String>,
    /// Required for version 2. Absent on historical version 1 receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efficiency: Option<AgentEfficiency>,
    pub experiment: OptimizationExperiment,
}

/// Optimize the agent's wall time to a verified result first, then the
/// official API-equivalent token cost of comparable work.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEfficiency {
    /// Agent activity in the usage breakdown, or unclassified when unknown.
    pub activity: String,
    /// Change to the agent's method, or why the method is staying the same.
    pub workflow_change: String,
    /// Repeatable unit of work with the same acceptance criteria.
    pub comparable_work: String,
    pub owner: String,
    /// When and how the next comparable outcome will be measured.
    pub next_measurement: String,
    /// The exact pending applied revision, including its @revision suffix.
    pub follow_up_of: Option<String>,
    pub baseline: Option<OutcomeTiming>,
    pub result: Option<OutcomeTiming>,
}

/// One outcome from task start to verification, including elapsed waits.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutcomeTiming {
    pub outcome_id: String,
    pub started_at_ms: u64,
    pub verified_at_ms: u64,
    pub quality: EvidenceRef,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OptimizationExperiment {
    pub hypothesis: String,
    pub evidence_refs: Vec<EvidenceRef>,
    pub alternatives: Vec<String>,
    pub chosen_action: String,
    pub baseline: Baseline,
    pub success_criteria: String,
    pub rollback_condition: String,
    pub disposition: Disposition,
    pub result_evidence_refs: Vec<EvidenceRef>,
    pub scope_repo_id: String,
    pub preserves_quality: bool,
    pub reason: String,
    pub observations: Vec<Observation>,
    pub comparison: Option<Comparison>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Comparison {
    pub narrative: String,
    pub input_change_reason: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Baseline {
    pub evidence_refs: Vec<EvidenceRef>,
    pub interpretation: String,
    pub missing_measurements: Vec<String>,
}

/// A proposal is a draft. In version 2 an applied action completes the daily
/// review but remains pending until that record gets a measured revision.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Proposed,
    Applied,
    Retained,
    Reverted,
    Inconclusive,
    Unchanged,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceRef {
    pub kind: EvidenceKind,
    /// For run evidence, use the complete worktree_id/run_id from review.prepare.
    pub reference: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Usage,
    Outcome,
    Decision,
    Run,
    Release,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Observation {
    pub kind: ObservationKind,
    pub interpretation: String,
    pub evidence_refs: Vec<EvidenceRef>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationKind {
    UserWait,
    IntentionalValidation,
    AvoidableWork,
    Other,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub reference: String,
    pub record_id: String,
    pub revision: u32,
    pub recorded_at_ms: u64,
    pub completed: bool,
    pub record: ReviewRecord,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub records: Vec<Revision>,
    pub next_offset: Option<u32>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<crate::work_context::WorkAttribution>,
    pub source: EvidenceRef,
    pub source_sha256: Option<String>,
    pub config_sha256: Option<String>,
    pub title: String,
    pub state: String,
    pub detail: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepared {
    pub repository_id: String,
    pub workstream_id: Option<String>,
    pub window_start_ms: u64,
    pub window_end_ms: u64,
    pub generated_at_ms: u64,
    /// Apply the measured result to this exact record. A separate review
    /// citing it can defer the measurement without closing the action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_follow_up: Option<Revision>,
    pub source_refs: Vec<EvidenceRef>,
    pub coverage_gaps: Vec<String>,
    pub usage: ReviewUsage,
    pub evidence: Vec<Evidence>,
    pub next_offset: Option<u32>,
    pub standing_decisions: Vec<Evidence>,
    pub next_before_decision_seq: Option<u32>,
    pub interpretation_rules: Vec<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewUsage {
    pub coverage: UsageCoverage,
    pub totals: UsageTotals,
    /// With no activity_page these are all repository activities, repeated
    /// on each outcome page. For a slice, append by offset and follow
    /// outcomes.nextCursor until it is null, including pages without outcomes.
    pub activities: Vec<UsageActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_page: Option<ActivityPage>,
    pub time: UsageTime,
    pub tools: UsageTools,
    pub semantics: UsageSemantics,
    pub outcomes: crate::outcomes::OutcomeReport,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityPage {
    pub offset: usize,
    pub total_rows: usize,
}
