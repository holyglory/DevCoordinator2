//! Explicit trusted-local checkout relocation with identity-preserving receipts.
//! Stopped Compose source dependencies require an explicitly reviewed rebind.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    pub project_id: String,
    /// The registered physical repository identity.
    pub repository_id: String,
    pub worktree_id: String,
    pub old_path: String,
    pub new_path: String,
    pub expected_checkout_revision: u64,
    pub idempotency_key: String,
    /// Explicitly prepare a journaled, stopped Compose source rebind. Existing
    /// callers keep the observation-only refusal for source-bound containers.
    #[serde(default)]
    pub allow_stopped_compose_rebind: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub relocation_id: String,
    pub expected_fingerprint: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RebindAction {
    Freeze,
    Apply,
    Restore,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rebind {
    pub relocation_id: String,
    pub expected_fingerprint: String,
    pub action: RebindAction,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub relocation_id: String,
    pub project_id: String,
    pub repository_id: String,
    pub worktree_id: String,
    pub old_path: String,
    pub new_path: String,
    pub fingerprint: String,
    /// Physical operation selected by the verified source and destination: rename, verified_copy or retarget_bind_mount.
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub pending_deployments: Vec<String>,
    pub state: String,
    pub checkout_revision: u64,
    pub prepared_at: String,
    pub verified_at: Option<String>,
    pub committed_at: Option<String>,
}
