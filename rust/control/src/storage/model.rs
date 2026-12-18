use devcoordinator2_api::storage as api;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Private native identity, never projected into an inventory or event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Locator {
    Directory {
        path: PathBuf,
        device: u64,
        inode: u64,
        root: PathBuf,
        git_root: Option<PathBuf>,
    },
    Docker {
        object_type: String,
        identity: String,
        created: String,
    },
    Mount {
        source: PathBuf,
        target: PathBuf,
        entry: String,
        device: u64,
        inode: u64,
    },
    Evidence {
        worktree: PathBuf,
        run_id: String,
        leaf: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IgnoredReviewFile {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IgnoredReview {
    pub worktree_device: u64,
    pub worktree_inode: u64,
    pub files: Vec<IgnoredReviewFile>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    /// Persistent observation/mutation order, independent of wall-clock changes.
    #[serde(default)]
    pub update_sequence: u64,
    pub artifact: api::Artifact,
    pub locator: Locator,
    pub resource_key: String,
    #[serde(default)]
    pub ancestor_keys: Vec<String>,
    pub fingerprint: String,
    pub owner_deployment: Option<String>,
    pub last_activity_signature: String,
    pub discovered_effect: api::Effect,
    pub disposal_approved: bool,
    pub disposal_reason: Option<String>,
    pub blockers: Vec<String>,
    pub recovery_lineage: Option<String>,
    pub recovery_verified: bool,
    #[serde(default)]
    pub recovery_created_at_ms: Option<u64>,
    pub private_aliases: Vec<PathBuf>,
    #[serde(default)]
    pub retention_eligible: bool,
    #[serde(default)]
    pub ignored_review: Option<IgnoredReview>,
    /// Opaque hash of the bound worktree's HEAD, branch, upstream and
    /// published history. Old observations cannot supply a missing proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_baseline: Option<String>,
    /// The registered checkout and physical Git owner of a configured
    /// output. Keep the scope locator stable across upgrades and rescans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) configured_checkout: Option<String>,
    /// Generated directory or generic worktree membership and inode metadata.
    /// A missing historical observation never permits automatic renewal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_baseline: Option<[u8; 32]>,
    /// Effective build manifest plus its tracked Next.js project inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_output_baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cargo_build: Option<super::builds::ManagedBuild>,
}

impl Record {
    /// Paths whose own use or enclosing checkout can protect this exact
    /// object. Include the native locator even for an old row without aliases.
    pub(super) fn related_paths(&self) -> Vec<&std::path::Path> {
        let mut paths = self
            .private_aliases
            .iter()
            .map(PathBuf::as_path)
            .collect::<Vec<_>>();
        match &self.locator {
            Locator::Directory { path, .. } => paths.push(path),
            Locator::Evidence { worktree, .. } => paths.push(worktree),
            Locator::Mount { source, target, .. } => {
                paths.extend([source.as_path(), target.as_path()])
            }
            Locator::Docker { .. } => {}
        }
        paths.sort_unstable();
        paths.dedup();
        paths
    }

    /// Use the same physical scope during review, admission and native checks.
    /// A hold survives even when the file is temporarily absent.
    pub(super) fn contains_retained_data(&self, files: &BTreeSet<PathBuf>) -> bool {
        let held =
            |path: &std::path::Path| crate::deployment_state::retained::overlaps(files, path);
        matches!(&self.locator, Locator::Directory {path, ..} if held(path))
            || self.private_aliases.iter().any(|path| held(path))
    }

    /// Adding the first directory proof on a routine scan does not change
    /// an older, still-valid explicit review. Renewal separately requires
    /// that the original plan already held the proof.
    pub(super) fn activity_changed(&self, observed: &Self) -> bool {
        self.last_activity_signature != observed.last_activity_signature
            || self.directory_baseline.is_some()
                && self.directory_baseline != observed.directory_baseline
    }

    /// Older scoped scans recorded the exact directory but no Git owner.
    /// Only unchanged, fully measured contents can keep a prior decision
    /// when a new observation first verifies that owner.
    pub(super) fn same_configured_output(&self, observed: &Self) -> bool {
        self.configured_checkout.is_none()
            && observed.configured_checkout.is_some()
            && self.directory_baseline.is_some()
            && !self.activity_changed(observed)
            && !self.last_activity_signature.is_empty()
            && self.locator == observed.locator
            && self.private_aliases == observed.private_aliases
            && self.ancestor_keys == observed.ancestor_keys
            && self.artifact.kind == observed.artifact.kind
            && self.artifact.group_id == observed.artifact.group_id
            && self.artifact.repository_id == observed.artifact.repository_id
            && self.discovered_effect == observed.discovered_effect
    }

    /// Standard Next builds were historically inventoried with an unknown effect.
    /// Only a previously approved repository worktree may acquire the typed proof.
    pub(super) fn approved_legacy_next(&self) -> bool {
        matches!(&self.locator, Locator::Directory {path, git_root: Some(_), ..}
            if path.file_name().is_some_and(|name|name==".next") && self.private_aliases.as_slice()==std::slice::from_ref(path))
            && self.next_output_baseline.is_none()
            && self.artifact.kind == api::Kind::BuildOutput
            && self.discovered_effect == api::Effect::Unknown
            && self.artifact.effect == api::Effect::Rebuildable
            && self.artifact.ownership == "cleanup_owned"
            && self.artifact.repository_id.is_some()
            && self.artifact.group_id.is_none()
            && self.disposal_approved
    }

    /// Compare against the approved output even when the producer's manifest
    /// is not yet verifiable. Size and mtime alone cannot prove continuity.
    pub(super) fn same_legacy_next_output(&self, observed: &Self) -> bool {
        self.directory_baseline.is_some()
            && self.artifact.kind == observed.artifact.kind
            && self.artifact.group_id == observed.artifact.group_id
            && self.discovered_effect == observed.discovered_effect
            && self.locator == observed.locator
            && self.artifact.artifact_id == observed.artifact.artifact_id
            && self.resource_key == observed.resource_key
            && self.artifact.repository_id == observed.artifact.repository_id
            && self.private_aliases == observed.private_aliases
            && !self.last_activity_signature.is_empty()
            && !self.activity_changed(observed)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RootRecord {
    pub root: api::Root,
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredPlan {
    pub public: api::CleanupPlan,
    pub records: Vec<Record>,
    pub policies: BTreeMap<String, u64>,
    /// Only the same trusted local operator can request automatic revalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_uid: Option<u32>,
    /// Per-artifact repository, worktree and configured-root ownership.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub storage_witnesses: BTreeMap<String, String>,
    /// A comparison issued inside a cleanup job cannot be started separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_id: Option<String>,
    #[serde(default)]
    pub(crate) checkout_removal: Option<super::lifecycle::CheckoutPlanData>,
}

#[derive(Clone, Debug, Default)]
pub struct Discovery {
    pub scan_root: Option<api::ScanRoot>,
    pub repository_id: Option<String>,
    pub records: Vec<Record>,
    pub filesystems: Vec<api::Filesystem>,
    pub coverage_gaps: Vec<String>,
    pub complete_kinds: Vec<api::Kind>,
    /// Directory names that were skipped as generated output because Git
    /// showed tracked source files below them. Reconciliation uses this
    /// evidence to retire rows persisted by an older classifier.
    pub tracked_source_directories: BTreeSet<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct Repository {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub execution_uid: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Context {
    pub(crate) checkout_removals: BTreeMap<String, super::lifecycle::BoundCheckout>,
    /// Reviewed siblings cannot be counted on to retain each other's history.
    pub(crate) checkout_selection: BTreeSet<PathBuf>,
    /// Only considered for a local, non-atomic linked review. Issuance
    /// and execution each require a proven safe original selection.
    pub(crate) checkout_peer_advances: bool,
    /// Earlier exact removals proved by this job's durable item receipts.
    pub(crate) checkout_removed: BTreeSet<String>,
    pub(crate) checkout_sampled_at: Option<std::time::Instant>,
    /// Time left on the exact generic cleanup plan at the last live checks.
    pub(crate) cleanup_deadline: Option<(std::time::Instant, u64)>,
    /// Nonroot execution identities proven for the selected archived independent clones.
    pub(crate) archived_clone_owners: BTreeMap<PathBuf, u32>,
    pub(crate) scan_pass: Option<super::scan_pages::ScanPass>,
    pub discovering: bool,
    /// Valid only within one discovery pass; removal always remeasures.
    pub discovery_measurements: BTreeMap<PathBuf, super::fs::Measurement>,
    pub docker_snapshot: Option<std::sync::Arc<Vec<serde_json::Value>>>,
    /// Earliest observation used by records that depend on the cached snapshot.
    pub docker_snapshot_at_ms: Option<u64>,
    pub docker_unavailable: bool,
    pub scan_repository_id: Option<String>,
    pub scan_root: Option<api::ScanRoot>,
    pub active_worktrees: Vec<PathBuf>,
    pub repositories: Vec<Repository>,
    pub worktrees: Vec<(String, PathBuf)>,
    /// A persisted worktree and a live Git checkout are independent facts.
    /// Only their current binding can qualify a prior source observation.
    pub(crate) registered_worktrees: BTreeMap<(String, PathBuf), String>,
    pub(crate) git_worktrees: BTreeSet<(String, PathBuf)>,
    pub(crate) git_worktree_gaps: BTreeSet<String>,
    pub roots: Vec<RootRecord>,
    pub deployment_repositories: BTreeMap<String, String>,
    pub current_paths: Vec<PathBuf>,
    pub(crate) retained_process_data: BTreeSet<PathBuf>,
    pub ignored_reviews: BTreeMap<String, IgnoredReview>,
    pub current_container_ids: Vec<String>,
    pub current_projects: BTreeMap<String, String>,
    pub current_images: Vec<String>,
    pub deployment_names: BTreeMap<String, String>,
    pub observed: BTreeMap<String, (String, String)>,
    pub recorded_containers: BTreeMap<String, (String, String)>,
    pub leased_artifacts: Vec<String>,
    pub protected_resources: Vec<String>,
    pub protected_ancestors: Vec<String>,
    pub leased_resources: Vec<String>,
    pub leased_ancestors: Vec<String>,
    pub now_ms: u64,
    pub retention_age_seconds: u64,
    pub retention_depth: u64,
}

pub fn persistent(effect: api::Effect) -> bool {
    matches!(
        effect,
        api::Effect::PermanentData | api::Effect::RecoveryCopy | api::Effect::SourceWorktree
    )
}

pub fn atom<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}
