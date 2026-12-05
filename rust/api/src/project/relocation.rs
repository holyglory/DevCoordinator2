//! Explicit trusted-local checkout relocation with identity-preserving receipts.
//! Stopped Compose source dependencies require an explicitly reviewed rebind.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Immutable Git metadata captured as an input of an identified completed test.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetainedGitInputManifest {
    pub run_id: String,
    pub manifest: std::path::PathBuf,
    pub manifest_sha256: String,
    /// Relative directories whose sole child is the immutable .git payload.
    pub inputs: Vec<std::path::PathBuf>,
}

/// One explicitly selected real module working tree, never an administration
/// directory. The owning checkout supplies the closed graph and project scope.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleMemberMove {
    pub old_path: String,
    pub new_path: String,
}

/// A live, natively identified module checkout participating in an owner move.
/// Canonical module sources and their private common Git paths remain separate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleMember {
    pub repository_id: String,
    pub worktree_id: String,
    pub module_relative_path: String,
    pub git_common_relative_path: String,
    pub old_path: String,
    pub new_path: String,
    pub role: String,
}

/// Retained Git administration for an absent historical working-tree path.
/// A metadata checkout ID never claims an unobserved native source identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleHistory {
    pub repository_id: String,
    pub checkout_id: String,
    pub registered_worktree_id: Option<String>,
    pub module_relative_path: String,
    pub git_common_relative_path: String,
    pub private_git_relative_path: String,
    pub last_path: String,
    pub recorded_head: Option<String>,
}

/// A named local Git fixture created in a governed check's scratch directory.
/// Both locations are relative to the run's scratch root.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalGitFixture {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalGitFixtures {
    pub run_id: String,
    pub repositories: Vec<TerminalGitFixture>,
}

/// The exact local process and its complete set of inotify watch paths.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetainedCwdReader {
    pub pid: u32,
    pub start_ticks: u64,
    pub boot_id: String,
    pub watched_paths: Vec<std::path::PathBuf>,
}

/// The operator's observed directory identity for an existing registered path without Git controls.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetainedProjectDirectory {
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutCwdReader {
    /// Original path of the moving source, or a separately registered stationary linked member.
    pub checkout: std::path::PathBuf,
    pub reader: RetainedCwdReader,
}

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
    /// Preserve only birth-time-pinned, idle debugger FIFOs in a terminal run
    /// after the retention owner has removed its raw logs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_idle_test_fifos: bool,
    /// One tracked module whose complete Git administration lives in this
    /// linked checkout's own private worktree directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_private_submodule: Option<String>,
    /// Retain the old path as a direct alias for exact, external directory reads of a stopped consumer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_external_environment_reads: bool,
    /// Keep a stopped process deployment's literal source-root environment through the original exact directory lookup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_stopped_source_environment: bool,
    /// Pin a local same-owner reader whose only source uses are its cwd and enumerated inode watches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_cwd_reader: Option<RetainedCwdReader>,
    /// Explicit readers whose working directories must survive a same-filesystem move.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_cwd_readers: Vec<CheckoutCwdReader>,
    /// A closed set of terminal test repositories to preserve during a linked rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_git_fixtures: Option<TerminalGitFixtures>,
    /// A closed, in-run Git metadata payload whose every file is in its immutable source-check manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_git_input_manifest: Option<RetainedGitInputManifest>,
    /// Preserve a never-applied finite Compose study and its exact, inactive native objects through the old path.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_inactive_finite_compose: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_project_directory: Option<RetainedProjectDirectory>,
    /// Explicit version-7 owner/module closure. None retains the original
    /// request bytes and semantics; an empty list can select retained history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_member_moves: Option<Vec<ModuleMemberMove>>,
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
    /// Present for a registered directory that has files but no Git marker. True requires
    /// the original pathname to remain a direct symlink to the new directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_data_requires_old_path: Option<bool>,
    #[serde(default)]
    pub pending_deployments: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_members: Vec<ModuleMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_history: Vec<ModuleHistory>,
    pub state: String,
    pub checkout_revision: u64,
    pub prepared_at: String,
    pub verified_at: Option<String>,
    pub committed_at: Option<String>,
}
