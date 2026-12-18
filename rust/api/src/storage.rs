//! Shared storage inventory and exact-target cleanup contracts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const CACHE_IDLE_SECONDS: u64 = 3 * 86_400;
pub const DATA_IDLE_SECONDS: u64 = 14 * 86_400;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Container,
    Image,
    BuildCache,
    Network,
    Volume,
    Mount,
    BackingDirectory,
    BuildOutput,
    DependencyCache,
    Worktree,
    Backup,
    Evidence,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Safety {
    Safe,
    InUse,
    Protected,
    NeedsReview,
    Observing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Rebuildable,
    PermanentData,
    SourceWorktree,
    RecoveryCopy,
    RetainedEvidence,
    RuntimeResource,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub artifact_id: String,
    pub revision: u64,
    pub repository_id: Option<String>,
    pub repository_name: Option<String>,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    #[serde(default)]
    pub accounting_id: String,
    pub name: String,
    pub kind: Kind,
    pub effect: Effect,
    pub ownership: String,
    pub filesystem_id: Option<String>,
    pub allocated_bytes: Option<u64>,
    pub last_used_at_ms: Option<u64>,
    pub observed_since_ms: u64,
    pub verified_at_ms: Option<u64>,
    pub eligible_at_ms: Option<u64>,
    pub safety: Safety,
    pub reasons: Vec<String>,
    pub protected: bool,
    pub deletable: bool,
    pub automatic_eligible: bool,
    pub dependencies: Vec<String>,
    pub aliases: Vec<String>,
    pub removed_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filesystem {
    pub filesystem_id: String,
    pub label: String,
    pub capacity_bytes: u64,
    pub available_bytes: u64,
    pub measured_at_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct List {
    pub repository_id: Option<String>,
    pub filesystem_id: Option<String>,
    pub kind: Option<Kind>,
    pub safety: Option<Safety>,
    pub query: Option<String>,
    #[serde(default)]
    pub include_removed: bool,
    #[serde(default)]
    pub offset: u32,
    pub limit: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub revision: u64,
    pub artifacts: Vec<Artifact>,
    pub filesystems: Vec<Filesystem>,
    pub last_scan_at_ms: Option<u64>,
    pub coverage_gaps: Vec<String>,
    pub next_offset: Option<u32>,
    pub total: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub repository_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub repository_id: Option<String>,
    pub revision: u64,
    pub automatic: bool,
    pub cache_idle_seconds: u64,
    pub data_idle_seconds: u64,
    pub minimum_verified_backups: u32,
    pub inherited: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicySet {
    pub repository_id: Option<String>,
    pub expected_revision: u64,
    pub automatic: bool,
    pub cache_idle_seconds: u64,
    pub data_idle_seconds: u64,
    pub minimum_verified_backups: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub artifact_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Protection {
    pub artifact_id: String,
    pub expected_revision: u64,
    pub protected: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Register {
    pub artifact_id: String,
    pub expected_revision: u64,
    pub repository_id: Option<String>,
    pub effect: Effect,
    #[serde(default)]
    pub reviewed_ignored_files: Option<Vec<IgnoredFileReview>>,
    /// An explicit disposal decision; it never overrides a live reference.
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IgnoredFileReview {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LegacyRegister {
    pub deployment_id: String,
    pub expected_inventory_revision: u64,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub root_id: String,
    pub repository_id: Option<String>,
    pub label: String,
    pub kind: Kind,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RootSet {
    pub root_id: Option<String>,
    pub repository_id: Option<String>,
    pub expected_revision: u64,
    pub label: String,
    pub path: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Roots {
    pub roots: Vec<Root>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub repository_id: Option<String>,
    /// Discover only this registered root at the reviewed revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<ScanRoot>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanRoot {
    pub root_id: String,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Revalidate {
    pub artifact_id: String,
    pub expected_revision: u64,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub artifact_ids: Vec<String>,
    /// Require every group to pass before starting. Defaults to false locally
    /// and true for Console and edge requests. Coupled items always stay together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atomic: Option<bool>,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub include_persistent_data: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanItem {
    pub artifact_id: String,
    pub revision: u64,
    pub name: String,
    pub kind: Kind,
    pub effect: Effect,
    pub allocated_bytes: Option<u64>,
    pub blockers: Vec<String>,
    /// Only a new, exact native observation can make this item executable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_revalidation: bool,
}

pub(crate) fn legacy_atomic() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanupPlan {
    pub plan_id: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub items: Vec<PlanItem>,
    pub reclaimable_bytes: u64,
    /// At least one group can start. Held items retain their reasons.
    pub ready: bool,
    /// The entire selection must pass preflight before the first removal.
    #[serde(default = "legacy_atomic")]
    pub atomic: bool,
    pub automatic: bool,
    pub includes_persistent_data: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub plan_id: String,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobReference {
    pub job_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Cancelling,
    Cancelled,
    Completed,
    Partial,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpaceChange {
    pub filesystem_id: String,
    pub available_before: u64,
    pub available_after: u64,
    pub measured_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemReceipt {
    pub artifact_id: String,
    pub status: String,
    pub code: Option<String>,
    pub measured_bytes_before: Option<u64>,
    pub removed_at_ms: Option<u64>,
    #[serde(default)]
    pub space_change: Option<SpaceChange>,
}

impl ItemReceipt {
    /// Only echo an opaque item ID from a blocked observation. Historical
    /// diagnostic strings or partially measured effects are not targets.
    fn blocked_reason(&self) -> Option<&str> {
        if self.status != "blocked"
            || self.removed_at_ms.is_some()
            || self.space_change.is_some()
            || !(1..=128).contains(&self.artifact_id.len())
            || !self
                .artifact_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return None;
        }
        self.code.as_deref()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanProgress {
    /// Current step of an active scan. No paths or native cursor contents.
    pub phase: String,
    /// Completed maintenance slices in the current worker attempt.
    pub steps_completed: u64,
    pub last_success_at_ms: Option<u64>,
    pub retry_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub job_id: String,
    pub kind: String,
    pub state: JobState,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub completed_at_ms: Option<u64>,
    pub actor: String,
    pub plan_id: Option<String>,
    /// Fresh plans recorded after comparing unchanged, disposable targets.
    /// The original plan and approval deadlines remain bound to plan_id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refreshed_plan_ids: Vec<String>,
    pub receipts: Vec<ItemReceipt>,
    pub reclaimed_bytes: u64,
    /// Items whose removal was verified but whose space change was unavailable.
    #[serde(default)]
    pub unmeasured_items: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_progress: Option<ScanProgress>,
    pub error_code: Option<String>,
    /// Status-only next steps for recognized holds. The original stored job stays unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Box<crate::recovery::Guidance>>,
}

impl Job {
    /// Only known terminal failures can suggest a new operation. Neither
    /// native diagnostic text nor saved request parameters enter the advice.
    pub fn populate_recovery(&mut self) {
        use crate::{ErrorCode, OperationId, recovery};
        self.recovery = None;
        if !matches!(self.state, JobState::Failed) {
            return;
        }
        let Some(reason) = self.error_code.as_deref() else {
            return;
        };
        if self.kind == "checkout_review" && self.plan_id.is_none() && self.receipts.is_empty() {
            self.recovery = recovery::cleanup_hold(reason, OperationId::ProjectCheckoutRemovePlan)
                .map(Box::new);
            return;
        }
        // A cleanup job has no public discriminator for checkout vs artifact
        // plans. Its originating plan must be established by the status reader.
        if self.kind != "revalidate" {
            return;
        }
        let code = match reason {
            "artifact_changed" => ErrorCode::StorageConflict,
            "next_build_inputs_changed" => ErrorCode::StorageBlocked,
            "git_owner_unknown"
            | "worktree_membership_changed"
            | "configured_checkout_revalidation_required"
            | "tracked_source"
            | "revalidation_root_membership_changed"
            | "configured_root_identity_changed"
                if self.reclaimed_bytes == 0
                    && matches!(self.receipts.as_slice(), [item] if item.blocked_reason() == Some(reason)) =>
            {
                ErrorCode::StorageBlocked
            }
            _ => return,
        };
        self.recovery =
            recovery::next_operation(code, reason, Some(OperationId::StorageRevalidate))
                .map(Box::new);
        if let [receipt] = self.receipts.as_slice()
            && receipt.blocked_reason() == Some(reason)
            && let Some(advice) = &mut self.recovery
            && let Some(option) = advice.options.first_mut()
        {
            option.target = Some(receipt.artifact_id.clone());
        }
    }

    /// Suggest one next step for a confirmed, unattempted hold. The original
    /// receipts remain authoritative for every other member of the selection.
    pub fn populate_cleanup_recovery(&mut self, plan: &CleanupPlan, source: crate::OperationId) {
        use crate::OperationId as Op;
        use std::collections::{BTreeMap, BTreeSet};

        self.recovery = None;
        if self.kind != "cleanup"
            || !matches!(self.state, JobState::Failed | JobState::Partial)
            || self.error_code.as_deref() != Some("cleanup_has_blocked_items")
            || self.plan_id.as_ref() != Some(&plan.plan_id)
            || !matches!(
                source,
                Op::StorageCleanupStart | Op::ProjectCheckoutRemoveStart
            )
        {
            return;
        }

        let items: BTreeMap<_, _> = plan
            .items
            .iter()
            .map(|item| (&item.artifact_id, item))
            .collect();
        let mut seen = BTreeSet::new();
        if items.len() != plan.items.len()
            || self
                .receipts
                .iter()
                .any(|r| !items.contains_key(&r.artifact_id) || !seen.insert(&r.artifact_id))
        {
            return;
        }
        for receipt in &self.receipts {
            let Some(reason) = receipt.blocked_reason() else {
                continue;
            };
            let item = items[&receipt.artifact_id];
            if item.blockers.iter().any(|b| b != reason)
                || !matches!(
                    (source, item.effect),
                    (Op::ProjectCheckoutRemoveStart, Effect::SourceWorktree)
                        | (
                            Op::StorageCleanupStart,
                            Effect::Rebuildable | Effect::SourceWorktree
                        )
                )
            {
                continue;
            }
            let Some(mut advice) = crate::recovery::cleanup_hold(reason, source) else {
                continue;
            };
            let option = &mut advice.options[0];
            if option.operation.as_deref() == Some(Op::StorageArtifactGet.name()) {
                option.target = Some(receipt.artifact_id.clone());
            }
            option.prerequisites.push(
                "Check the blocked receipts for this reason. Keep coupled and atomic groups together. Preserve protected items, prior approvals and every receipt. Never repeat a completed or partial effect.".into()
            );
            self.recovery = Some(Box::new(advice));
            break;
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryRequest {
    pub artifact_id: Option<String>,
    /// Exclusive creation time. Values above i64::MAX alone include all stored times.
    pub before_ms: Option<u64>,
    /// Use the previous page's next_before_job_id only with its matching before_ms
    /// in 0..=i64::MAX. Together they exclude just the last key in descending order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^[A-Za-z0-9._:-]{1,128}$"))]
    pub before_job_id: Option<String>,
    pub limit: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub jobs: Vec<Job>,
    pub next_before_ms: Option<u64>,
    /// Present only when the page splits a creation millisecond. Pass as
    /// before_job_id together with next_before_ms as before_ms for the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_job_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseSet {
    pub lease_id: Option<String>,
    pub artifact_ids: Vec<String>,
    pub duration_seconds: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub lease_id: String,
    pub artifact_ids: Vec<String>,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseRelease {
    pub lease_id: String,
}

/// Only a disposable one-off build authorizes removal upon success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuildPurpose {
    OneOff,
    Reusable,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuildAction {
    Begin,
    Renew,
    Succeeded,
    Failed,
    Superseded,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BuildRequest {
    pub repository_id: String,
    pub path: String,
    pub run_id: String,
    pub purpose: BuildPurpose,
    pub action: BuildAction,
}
