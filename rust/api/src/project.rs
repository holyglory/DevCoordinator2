//! Persistent product projects, explicit source membership, and cached explorer views.
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
pub mod artifacts;
pub mod cleanup;
pub mod relocation;
/// Private detached sources reserved for the installer and edge rollback.
pub const INSTALLER_SOURCE_ROOT: &str = "/var/lib/devcoordinator2-sources";
fn default_limit() -> u16 {
    50
}
fn default_true() -> bool {
    true
}
/// Missing means keep; an explicit JSON null means clear.
fn patch<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub after_project_id: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u16,
}
impl Default for List {
    fn default() -> Self {
        Self {
            query: None,
            after_project_id: None,
            limit: default_limit(),
        }
    }
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub project_id: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchItem {
    pub project_id: String,
    pub branch_id: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutItem {
    pub project_id: String,
    pub worktree_id: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub project_id: String,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub lifecycle: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u16,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchReference {
    pub project_id: String,
    pub branch_id: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u16,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchUpdate {
    pub project_id: String,
    pub branch_id: String,
    pub expected_revision: u32,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub intent: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub outcome: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub next_action: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub task_id: Option<Option<String>>,
    #[serde(default)]
    pub lifecycle: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutUpdate {
    pub project_id: String,
    pub worktree_id: String,
    pub expected_revision: u32,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub intent: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub outcome: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub next_action: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub task_id: Option<Option<String>>,
    #[serde(default)]
    pub lifecycle: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configure {
    #[serde(default)]
    pub project_id: Option<String>,
    pub expected_revision: u32,
    pub name: String,
    pub slug: String,
    pub roots: Vec<RootInput>,
    pub repositories: Vec<RepositoryInput>,
    /// Explicit non-executing observations. Omission retains earlier entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bare_worktrees: Vec<BareWorktreeInput>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BareWorktreeInput {
    /// Physical working copy under a configured project root.
    pub path: String,
    /// Earlier lookup path retained for existing consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
}

/// A project accounting observation. This type carries no execution identity,
/// cleanup permission, branch-retirement reference or synthetic main checkout.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BareWorktree {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    pub git_common_dir: String,
    pub head: String,
    pub branch: Option<String>,
    pub observed_at: String,
    pub allocated_bytes: Option<u64>,
    pub git_store_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootInput {
    pub kind: String,
    pub label: String,
    pub path: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryInput {
    /// Existing canonical source identity. Its histories are never rewritten.
    pub repository_id: String,
    pub name: String,
    #[serde(default)]
    pub github_url: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Registered physical clones explicitly assigned to this source.
    pub physical_repository_ids: Vec<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refresh {
    pub project_id: String,
    pub idempotency_key: String,
    #[serde(default = "default_true")]
    pub include_remote: bool,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobReference {
    pub project_id: String,
    pub job_id: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub project_id: String,
    pub job_id: String,
    pub kind: String,
    pub state: String,
    pub queued_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub revision: u32,
    pub retirement: Option<RetirementReceipt>,
    /// Saved work for a project refresh. Absent for other jobs and legacy records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_progress: Option<RefreshProgress>,
}
#[derive(Clone, Copy, Debug, Default, JsonSchema, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshPhase {
    #[default]
    Inventory,
    Checkouts,
    Retry,
    GithubBranches,
    GithubPullRequests,
    Complete,
}
#[derive(Clone, Debug, Default, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshProgress {
    /// Next work, or complete for a terminal result. Use Job.state to determine success.
    pub phase: RefreshPhase,
    pub repositories_total: u32,
    /// Authorized physical repositories attempted, including unavailable inventories.
    pub inventories_processed: u32,
    /// Completed inspections since progress recording began, including missing and held copies.
    pub checkouts_processed: u32,
    /// Bounded follow-up inspections scheduled for this request.
    pub inspection_retries: u32,
    /// A confirmed failure will make this refresh partial.
    pub incomplete: bool,
    /// Pages of local branch metadata published in complete source transactions.
    #[serde(default)]
    pub local_branch_pages: u32,
    /// Successful GitHub branch pages, including consistency checks.
    #[serde(default)]
    pub remote_branch_pages: u32,
    /// Up to 32 individual failures in authorized repositories. Contains no paths or Git output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<RefreshFailure>,
    /// Additional failures beyond the returned examples.
    #[serde(default)]
    pub further_failures: u32,
    /// Time of the last saved step, including GitHub pages. Polls do not change it.
    pub last_progress_at: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshFailure {
    pub repository_id: Option<String>,
    pub physical_repository_id: Option<String>,
    pub worktree_id: Option<String>,
    pub stage: String,
    pub reason: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchRetire {
    pub project_id: String,
    pub branch_id: String,
    pub expected_revision: u32,
    pub expected_head: String,
    pub cleanup_job_id: String,
    pub worktree_id: String,
    pub idempotency_key: String,
    pub pull_request_number: u64,
    #[serde(default)]
    pub integration_branch: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetirementReceipt {
    pub branch_id: String,
    pub repository_id: String,
    pub branch_name: String,
    pub head_sha: String,
    pub local_cleanup_receipt_id: String,
    pub local_branch_receipt_ids: Vec<String>,
    pub remote_receipt_id: String,
    pub observed_at: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectList {
    pub projects: Vec<ProjectSummary>,
    pub next_project_id: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSummary {
    pub project_id: String,
    pub name: String,
    pub slug: String,
    pub revision: u32,
    pub repository_count: u32,
    pub checkout_count: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bare_worktree_count: u32,
    pub branch_count: u32,
    pub local_bytes: Option<u64>,
    pub unmeasured_count: u32,
}
fn is_zero(value: &u32) -> bool {
    *value == 0
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    /// Opaque version shared by both lists at this snapshot. Restart paging on a revision conflict.
    #[serde(default)]
    pub inventory_revision: String,
    pub project: ProjectSummary,
    pub roots: Vec<Root>,
    pub repositories: Vec<Repository>,
    pub branches: Vec<Branch>,
    pub checkouts: Vec<Checkout>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bare_worktrees: Vec<BareWorktree>,
    pub next_branch_cursor: Option<String>,
    pub next_checkout_cursor: Option<String>,
    pub storage: Storage,
    pub activity: Vec<Event>,
    pub permissions: Permissions,
    pub revision: u32,
    pub refreshing: bool,
    pub refreshed_at: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub kind: String,
    pub label: String,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_path: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    pub repository_id: String,
    pub name: String,
    pub github_url: Option<String>,
    pub default_branch: Option<String>,
    pub primary_checkout_id: Option<String>,
    pub refresh_state: String,
    pub last_success: Option<String>,
    #[serde(default)]
    pub github_observation: Option<GithubObservation>,
    pub error: Option<String>,
    pub permissions: Permissions,
    #[serde(default)]
    pub details_omitted: bool,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubObservation {
    pub job_id: String,
    pub state: String,
    pub last_success: Option<String>,
}
#[derive(Clone, Debug, Default, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    pub edit: bool,
    pub cleanup: bool,
    pub admin: bool,
}
#[derive(Clone, Debug, Default, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    pub allocated_bytes: Option<u64>,
    pub source_bytes: Option<u64>,
    pub build_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
    pub unmeasured_count: u32,
    pub measured_at: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub worktree_id: String,
    pub repository_id: String,
    pub relative_path: String,
    pub root_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_path: Option<String>,
    pub role: String,
    pub branch_id: Option<String>,
    pub branch_name: Option<String>,
    pub head: Option<String>,
    pub dirty: Option<bool>,
    pub exists: Option<bool>,
    pub lifecycle: String,
    pub owner: Option<String>,
    pub intent: Option<String>,
    pub outcome: Option<String>,
    pub next_action: Option<String>,
    pub task_id: Option<String>,
    pub revision: u32,
    pub source_bytes: Option<u64>,
    pub build_bytes: Option<u64>,
    pub local_bytes: Option<u64>,
    pub artifact_ids: Vec<String>,
    pub protection_reasons: Vec<String>,
    pub can_remove: bool,
    pub locations: Vec<Location>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default = "unregistered")]
    pub registration_state: String,
    #[serde(default)]
    pub immutable_generation: bool,
    #[serde(default)]
    pub deployment_references: Vec<DeploymentReference>,
    #[serde(default)]
    pub details_omitted: bool,
}
fn unregistered() -> String {
    "unregistered".into()
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentReference {
    pub deployment_id: String,
    pub name: String,
    pub generation: Option<u32>,
    pub kind: String,
    pub state: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Location {
    pub kind: String,
    pub relative_path: String,
    pub root_kind: String,
    pub allocated_bytes: Option<u64>,
    pub artifact_id: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    pub branch_id: String,
    pub repository_id: String,
    pub branch_name: String,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub remote_present: Option<bool>,
    pub local_present: bool,
    pub lifecycle: String,
    pub intent: Option<String>,
    pub outcome: Option<String>,
    pub owner: Option<String>,
    pub next_action: Option<String>,
    pub task_id: Option<String>,
    pub revision: u32,
    pub worktree_ids: Vec<String>,
    pub local_bytes: Option<u64>,
    pub source_bytes: Option<u64>,
    pub build_bytes: Option<u64>,
    pub pr: Option<PullRequest>,
    pub merge_proof: Option<MergeProof>,
    #[serde(default)]
    pub cleanup_receipt: Option<CleanupReceiptCandidate>,
    #[serde(default)]
    pub details_omitted: bool,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupReceiptCandidate {
    pub job_id: String,
    pub worktree_id: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: String,
    pub merged: bool,
    pub head_sha: String,
    pub merge_commit_sha: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeProof {
    pub kind: String,
    pub head_sha: String,
    pub merged_into: String,
    pub observed_at: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchPage {
    /// Opaque version shared by both lists at this snapshot. Restart paging on a revision conflict.
    #[serde(default)]
    pub inventory_revision: String,
    pub branches: Vec<Branch>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutPage {
    /// Opaque version shared by both lists at this snapshot. Restart paging on a revision conflict.
    #[serde(default)]
    pub inventory_revision: String,
    pub checkouts: Vec<Checkout>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub events: Vec<Event>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub event_id: String,
    pub repository_id: Option<String>,
    pub target_id: Option<String>,
    pub kind: String,
    pub summary: String,
    pub at: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitPage {
    pub repository_id: String,
    pub branch_id: String,
    pub commits: Vec<Commit>,
    pub next_cursor: Option<String>,
    pub refresh_required: bool,
    pub refreshed_at: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub sha: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub authored_at: String,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRefresh {
    pub project_id: String,
    pub branch_id: String,
    pub idempotency_key: String,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub repository_ids: Vec<String>,
    /// Also return the authorized physical repositories and their registered worktrees.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_worktrees: bool,
    /// Continue a single requested repository using its last worktree ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_worktree_id: Option<String>,
    /// Select visible registered worktrees of one project source instead of include_worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_scope: Option<WorktreeScope>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memberships {
    pub memberships: Vec<Membership>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_page: Option<WorktreePage>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeScope {
    pub project_id: String,
    /// Canonical source, also the only entry in repository_ids.
    pub repository_id: String,
    /// Case-insensitive literal search over branch, physical repository and worktree IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_worktree_id: Option<String>,
    /// Verify one selection. Omit query and after_worktree_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreePage {
    pub worktrees: Vec<RegisteredWorktree>,
    pub next_worktree_id: Option<String>,
}

#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredWorktree {
    /// Physical owner of the registration and its access role.
    pub repository_id: String,
    pub worktree_id: String,
    pub branch_name: Option<String>,
    pub primary: bool,
    pub access_role: crate::params::AccessRole,
}

/// Path-free registry facts. Grouping never transfers a grant or usage.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryContext {
    pub repository_id: String,
    pub parent_repository_id: Option<String>,
    /// Effective repository scope. Each operation still enforces its own grants.
    pub access_role: crate::params::AccessRole,
    pub worktree_ids: Vec<String>,
    pub next_worktree_id: Option<String>,
}
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    pub project_id: String,
    pub project_name: String,
    pub project_slug: String,
    pub repository_id: String,
    pub source_repository_id: String,
}
