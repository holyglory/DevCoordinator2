//! Safe next operations and explicit recovery of saved planning history.
use crate::{ErrorCode, OperationId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bounded, provider-neutral guidance for recovering from a failed operation.
/// This is deliberately separate from the human-oriented error message so CLI,
/// MCP and edge callers can make their own decision without guessing.
#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Transient,
    Conflict,
    Invalid,
    External,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Wait,
    Inspect,
    Retry,
    Continue,
    Repair,
    Replace,
    AskUser,
    Stop,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryOption {
    pub id: String,
    pub action: Action,
    pub operation: Option<String>,
    pub effect: String,
    pub target: Option<String>,
    pub cost: Option<String>,
    pub risk: Option<String>,
    pub prerequisites: Vec<String>,
    pub independent_work_safe: bool,
    pub user_action_required: bool,
}

#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guidance {
    pub class: Class,
    pub retryable: bool,
    pub waitable: bool,
    pub safe_to_continue: bool,
    pub state: Option<String>,
    pub reason: String,
    pub run_id: Option<String>,
    pub deployment_id: Option<String>,
    pub generation: Option<u32>,
    pub repository_id: Option<String>,
    pub options: Vec<RecoveryOption>,
    pub field_errors: Vec<FieldError>,
    pub example: Option<serde_json::Value>,
}

impl Guidance {
    pub fn transient(reason: impl Into<String>, state: impl Into<String>) -> Self {
        Self {
            class: Class::Transient,
            retryable: false,
            waitable: true,
            safe_to_continue: true,
            state: Some(state.into()),
            reason: reason.into(),
            run_id: None,
            deployment_id: None,
            generation: None,
            repository_id: None,
            options: Vec::new(),
            field_errors: Vec::new(),
            example: None,
        }
    }
}

/// A durable job stores stable reasons without their original protocol class.
/// Only translate cases the originating cleanup route can actually report.
pub(crate) fn cleanup_hold(reason: &str, source: OperationId) -> Option<Guidance> {
    use ErrorCode::{StorageBlocked, StorageConflict};
    use OperationId as Op;
    let checkout = matches!(
        source,
        Op::ProjectCheckoutRemovePlan | Op::ProjectCheckoutRemoveStart
    );
    let code = match reason {
        "project_changed" | "checkout_plan_changed" | "checkout_binding_changed" if checkout => {
            StorageConflict
        }
        "approval_receipt_expired" | "approval_receipt_target_changed"
            if source == Op::ProjectCheckoutRemoveStart =>
        {
            StorageConflict
        }
        "artifact_changed" | "plan_expired" => StorageConflict,
        "policy_changed" if !checkout => StorageConflict,
        "next_build_inputs_changed" if checkout => return None,
        "worktree_index_review_required" if !checkout => return None,
        "plan_has_blockers" => return None,
        _ => StorageBlocked,
    };
    next_operation(code, reason, Some(source))
}

/// Give the caller a *new* operation for a stale request. Only known reason
/// codes are actionable. Never copy raw request parameters, error details,
/// loss approvals or idempotency keys into a recovery example.
pub(crate) fn next_operation(
    code: ErrorCode,
    reason: &str,
    source: Option<OperationId>,
) -> Option<Guidance> {
    use ErrorCode::{ConfigurationConflict, StorageBlocked, StorageConflict, TestStartFailed};
    use OperationId as Op;

    let checkout = matches!(
        source,
        Some(
            Op::ProjectCheckoutRemovePlan
                | Op::ProjectCheckoutRemoveApprove
                | Op::ProjectCheckoutRemoveStart
        )
    );
    let checkout_plan = (
        Op::ProjectCheckoutRemovePlan,
        "Request a new review with a new idempotency key. Keep the prior plan, deadlines and receipts.",
        "Use project.status and project.checkout.get to compare the original IDs, ownership and current revisions. Keep the original grouping. Review only unresolved targets. Never replay a start or transfer approval. Any loss requires current consent for the exact contents.",
    );
    let inspect_checkout = (
        Op::ProjectCheckoutGet,
        "Read the selected checkout again and compare its identity, owner and current revision.",
        "Keep the original selection. Continue only if the intended change still applies to that checkout.",
    );
    let storage = matches!(
        source,
        Some(Op::StorageCleanupStart | Op::StorageRevalidate | Op::StorageRegister)
    );
    let (next, effect, prerequisite) = match (code, reason) {
        (StorageBlocked, "configured_checkout_revalidation_required") if storage => (
            Op::StorageArtifactGet,
            "Inspect the exact artifact. Its earlier checks did not verify the configured directory's Git owner.",
            "For the same approved output, request a full storage.revalidate with its current revision and a new key. Check storage.job.status for a revalidated receipt before requesting a new storage.cleanup.plan. For unapproved output, run storage.scan on that root and review it separately. Never replay the old request.",
        ),
        (
            StorageBlocked,
            "git_owner_unknown"
            | "worktree_membership_changed"
            | "revalidation_root_membership_changed"
            | "configured_root_identity_changed",
        ) if storage => (
            Op::StorageArtifactGet,
            "Inspect the exact artifact and compare its root and owner with storage.roots.list and the current Git checkout registration.",
            "Keep the item in place. If the owner and contents still match, use storage.revalidate with a new key where supported. After a move or registration change, scan the confirmed root again and review its artifacts separately. Never transfer an approval.",
        ),
        (StorageBlocked, "tracked_source") if storage => (
            Op::StorageArtifactGet,
            "Preserve the tracked source in this directory. Review it in its owning Git checkout.",
            "Leave tracked files and index protections intact. Exclude the directory from cleanup and review independent outputs separately.",
        ),
        (StorageBlocked, "checkout_nested_artifact_changed") if checkout => (
            Op::ProjectCheckoutGet,
            "Keep the checkout. A build output or cache inside it is missing or no longer matches the recorded identity.",
            "Compare the original checkout and repository with storage.inventory. Have an administrator run storage.scan for that repository and check storage.job.status. Confirm the affected records with storage.artifact.get before requesting a new project.checkout.remove.plan with the same selection and a new key. Never reuse approval.",
        ),
        (StorageBlocked, "checkout_artifact_identity_unverified") if checkout => (
            Op::ProjectCheckoutArtifactList,
            "Check the ownership and identity of the outputs linked to this checkout. Keep any replacement in place.",
            "Compare the original links with project.checkout.get and storage.artifact.get. Resolve missing or changed ownership before requesting a new project.checkout.remove.plan with a new key. Never transfer an approval.",
        ),
        (StorageBlocked, "checkout_artifact_limit_exceeded") if checkout => (
            Op::ProjectCheckoutGet,
            "Keep the checkout. Its output inventory exceeded the inspection limit.",
            "Verify the checkout and all recorded build outputs and caches with the storage administrator. Leave the review blocked until every item can be inspected.",
        ),
        (StorageBlocked, "checkout_review_failed")
            if source == Some(Op::ProjectCheckoutRemovePlan) =>
        {
            (
                Op::ProjectCheckoutGet,
                "Keep the checkout in place. The review stopped without a more specific reason.",
                "Check the original checkout, current ownership, protections and outputs. Resolve the cause before requesting a new project.checkout.remove.plan with a new key. Never transfer an approval.",
            )
        }
        (
            StorageBlocked,
            "checkout_git_membership_changed"
            | "checkout_membership_changed"
            | "checkout_git_inventory_incomplete",
        ) if checkout => (
            Op::ProjectRefresh,
            "Refresh the same project with a new idempotency key. Follow project.job.status until the checkout inventory is current.",
            "Compare the original checkout IDs, owners and revisions with project.status and project.checkout.get. If the selection still matches, request a new project.checkout.remove.plan with a new key and the same grouping. Preserve unverified work and never reuse a loss approval.",
        ),
        (
            StorageBlocked,
            "checkout_retained_copy_changed" | "checkout_retained_copy_unverified",
        ) if checkout => (
            Op::ProjectCheckoutGet,
            "Keep both copies. Verify the original checkout and independently compare every ignored file with its private recovery copy.",
            "Recheck the registered build root, owner, permissions, bytes and links. Preserve existing evidence. Use a new project.checkout.remove.plan key with the same targets and grouping only after the complete copy is safe. Never transfer loss consent.",
        ),
        (
            StorageBlocked,
            "checkout_git_changed"
            | "checkout_git_head_changed"
            | "checkout_git_index_changed"
            | "checkout_git_status_changed"
            | "checkout_git_history_changed"
            | "checkout_git_preservation_changed"
            | "checkout_contents_changed"
            | "checkout_external_outputs_changed",
        ) if checkout => (
            Op::ProjectCheckoutGet,
            "Inspect the same checkout and preserve local changes, history and external outputs.",
            "Compare the current project and checkout revisions with the original selection. Request a new project.checkout.remove.plan with a new key only after confirming the intended targets and grouping. Never transfer an approval to changed contents.",
        ),
        (
            StorageBlocked,
            "active_process" | "active_worktree" | "active_lease" | "artifact_cleanup_in_progress",
        ) if checkout || source == Some(Op::StorageCleanupStart) => (
            if checkout {
                Op::ProjectCheckoutGet
            } else {
                Op::StorageArtifactGet
            },
            "Inspect current use of the blocked target. Keep the active process, lease or competing operation intact.",
            "Wait for its owner to finish. Verify the same target and its current revision before requesting a new review. Do not replay the failed job or bypass any hold.",
        ),
        (StorageBlocked, "activity_changed" | "checks_expired" | "git_baseline_changed")
            if source == Some(Op::StorageCleanupStart) =>
        {
            (
                Op::StorageArtifactGet,
                "Inspect the same artifact, its current revision and the reason it is held. Preserve changed contents.",
                "Use storage.revalidate with a new key where supported. Inspect its result and compare the original ownership, selection and dependencies before requesting a new storage.cleanup.plan.",
            )
        }
        (StorageConflict | StorageBlocked, "plan_expired" | "plan_has_blockers") if checkout => {
            checkout_plan
        }
        (StorageBlocked, "worktree_index_review_required") => (
            Op::ProjectCheckoutRemovePlan,
            "Inspect the exact registered checkout for tracked changes that Git status may omit.",
            "Use the same worktree and current revisions. Leave index flags intact. Preserve unverified files unless the owner approves the exact loss.",
        ),
        (StorageConflict | StorageBlocked, "plan_expired" | "plan_has_blockers") => (
            Op::StorageCleanupPlan,
            "Prepare a new plan for the original unresolved artifact IDs and options. Preserve the refused plan, receipts and deadline.",
            "Compare current revisions and protections using storage.artifact.get. Revalidate eligible records with storage.revalidate and review dependencies and effects. Never replay a start or reuse expired consent.",
        ),
        (
            StorageConflict,
            "project_changed"
            | "checkout_plan_changed"
            | "checkout_binding_changed"
            | "approval_receipt_expired"
            | "approval_receipt_target_changed",
        ) => checkout_plan,
        (StorageConflict, "artifact_changed") if checkout => (
            Op::ProjectCheckoutGet,
            "Compare the original checkout identity, owner and current revision.",
            "Preserve changed files. Confirm the original selection and grouping using project.status, then request a new project.checkout.remove.plan with a new key. Obtain fresh consent for any loss.",
        ),
        (StorageBlocked, "next_build_inputs_changed") => (
            Op::StorageArtifactGet,
            "Inspect the same output, its source and build settings. Preserve local changes. Run storage.scan for that repository with a new key and retrieve the artifact again.",
            "If disposal authority is missing, use storage.register only for a verified rebuildable output covered by current authorization. Revalidate its current revision and inspect the receipt before making a new plan. Keep the old refusal.",
        ),
        (StorageConflict, "artifact_changed") => (
            Op::StorageArtifactGet,
            "Read the current artifact revision and protection reasons.",
            "Compare the same artifact and its dependencies. Use storage.revalidate where supported before requesting a new plan.",
        ),
        (StorageConflict, "policy_changed") => (
            Op::StoragePolicyGet,
            "Read the effective cleanup policy and its current revision.",
            "Preserve concurrent policy changes and check the intended edit still applies.",
        ),
        (StorageConflict, "root_changed") => (
            Op::StorageRootsList,
            "Read the current discovery roots and revisions.",
            "Check the selected root and preserve concurrent changes before submitting a new edit.",
        ),
        (ConfigurationConflict, "project changed; refresh before removing checkouts") => {
            checkout_plan
        }
        (ConfigurationConflict, "selected checkout changed; refresh before removing it") => {
            inspect_checkout
        }
        (ConfigurationConflict, "the record changed; refresh before editing") => match source {
            Some(Op::ProjectCheckoutUpdate) => inspect_checkout,
            Some(Op::ProjectBranchUpdate | Op::ProjectBranchRetire) => (
                Op::ProjectBranchGet,
                "Read the selected branch and compare its current revision and head.",
                "Preserve concurrent changes. Recheck integration and ownership before retirement.",
            ),
            _ => return None,
        },
        (TestStartFailed, "retry evidence is stale for current source or config") => (
            Op::TestStart,
            "Run the same selection afresh with current prerequisites. Keep the original run as diagnostic history.",
            "Verify the original test, targets, checks, cases and tier still exist. Keep this run diagnostic and request fresh complete release proof separately.",
        ),
        _ => return None,
    };
    let diagnostic = next == Op::TestStart;
    Some(Guidance {
        class: Class::Conflict,
        retryable: false,
        waitable: false,
        safe_to_continue: true,
        state: None,
        reason: reason.into(),
        run_id: None,
        deployment_id: None,
        generation: None,
        repository_id: None,
        options: vec![RecoveryOption {
            id: if diagnostic {
                "fresh-selection"
            } else {
                "review-current-state"
            }
            .into(),
            action: if diagnostic {
                Action::Continue
            } else {
                Action::Inspect
            },
            operation: Some(next.name().into()),
            effect: effect.into(),
            target: None,
            cost: None,
            risk: Some(
                if diagnostic {
                    "runs selected repository checks"
                } else {
                    "no removal"
                }
                .into(),
            ),
            prerequisites: vec![prerequisite.into()],
            independent_work_safe: true,
            user_action_required: false,
        }],
        field_errors: vec![],
        example: None,
    })
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub repository_id: String,
    pub transaction_dir: String,
    pub backup_sha256: String,
    #[serde(default)]
    pub expected_live_sha256: Option<String>,
    #[serde(default)]
    pub apply: bool,
    #[serde(default)]
    #[schemars(length(max = 64))]
    pub preserve_live_tasks: Vec<PreserveLiveTask>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreserveLiveTask {
    pub task_id: String,
    pub saved_sha256: String,
    pub live_sha256: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub kind: String,
    pub id: String,
    pub original_sequence: i64,
    pub assigned_sequence: i64,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    pub kind: String,
    pub id: String,
    pub fields: Vec<String>,
    pub saved_sha256: String,
    pub live_sha256: String,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub recovery_id: String,
    pub repository_id: String,
    pub backup_sha256: String,
    pub live_sha256: String,
    pub provenance: String,
    pub status: String,
    pub counts: BTreeMap<String, u64>,
    pub mappings: Vec<Mapping>,
    #[serde(default)]
    pub existing_counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub conflict_count: u64,
    #[serde(default)]
    pub conflicts: Vec<Conflict>,
    #[serde(default)]
    pub preserved_live_tasks: Vec<PreserveLiveTask>,
}
