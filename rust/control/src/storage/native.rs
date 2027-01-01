//! Native storage observation and exact-target mutations; no shell commands.
mod configured;
mod discovery;
mod docker;
mod docker_engine;
mod evidence;
mod lifecycle;
mod mounts;
mod next_output;
pub(crate) use mounts::persistent_checkout_bind;
#[cfg(test)]
pub(crate) mod process_tests;
#[cfg(test)]
mod relocation_tests;
mod revalidate;
mod sources;
#[doc(hidden)]
pub use super::lifecycle::{BoundCheckout, CheckoutBinding, IntegrationProof};
use super::{
    blocked, db_error, fs, hash, json,
    model::{Context, Discovery, Locator, Record},
    stable_id, unavailable,
};
use crate::{
    config::Config,
    docker::{DockerCli, DockerControl},
    metrics_source::{run_bounded, run_bounded_with_limit},
    repository::WORKTREE_LIST_OUTPUT_LIMIT,
};
use devcoordinator2_api::{ProtocolError, storage as api};
pub use discovery::{DiscoveryBudget, DiscoveryCursor};
pub use lifecycle::{CheckoutObservationCursor, CheckoutReviewBudget};
pub(crate) use mounts::execute as run_mount_helper;
pub use revalidate::ReobserveCursor;
pub(super) use revalidate::ancestors;
pub(crate) use revalidate::supports_revalidation;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

fn tree_scope(record: &Record) -> fs::TreeScope {
    if record.cargo_build.is_some() {
        fs::TreeScope::ManagedBuild
    } else {
        fs::TreeScope::Ordinary
    }
}

fn check_deadline(context: &Context) -> Result<(), ProtocolError> {
    if context
        .cleanup_deadline
        .is_some_and(|(start, remaining)| start.elapsed() > Duration::from_millis(remaining))
    {
        return Err(blocked("plan_expired"));
    }
    Ok(())
}

pub trait Backend: Send + Sync {
    fn observe_checkout_step(
        &self,
        _binding: &super::lifecycle::CheckoutBinding,
        _integration: Option<super::lifecycle::IntegrationProof>,
        _context: &Context,
        _cursor: &mut CheckoutObservationCursor,
        _budget: CheckoutReviewBudget,
    ) -> Result<Option<(Record, super::lifecycle::BoundCheckout)>, ProtocolError> {
        Err(blocked("checkout_provider_unsupported"))
    }
    fn observe_checkout(
        &self,
        _binding: &super::lifecycle::CheckoutBinding,
        _integration: Option<super::lifecycle::IntegrationProof>,
        _context: &Context,
    ) -> Result<(Record, super::lifecycle::BoundCheckout), ProtocolError> {
        Err(blocked("checkout_provider_unsupported"))
    }
    fn discover(&self, context: &Context) -> Result<Discovery, ProtocolError>;
    /// Refresh a single bound source worktree. Providers must implement actual
    /// observation; validation alone cannot renew an inventory observation.
    fn reobserve_step(
        &self,
        _record: &Record,
        _context: &Context,
        _cursor: &mut ReobserveCursor,
        _budget: DiscoveryBudget,
    ) -> Result<Option<Record>, ProtocolError> {
        Err(blocked("revalidation_provider_unsupported"))
    }
    fn discover_step(
        &self,
        context: &Context,
        cursor: &mut DiscoveryCursor,
        _budget: DiscoveryBudget,
    ) -> Result<Option<Discovery>, ProtocolError> {
        if cursor.complete {
            return Err(unavailable("discovery_already_complete"));
        }
        let result = self.discover(context)?;
        cursor.complete = true;
        Ok(Some(result))
    }
    fn validate(
        &self,
        record: &Record,
        context: &Context,
        selected: &[String],
    ) -> Result<(), ProtocolError> {
        self.validate_with_worktree_baseline(record, context, selected)
            .map(drop)
    }
    /// Capture the proof already computed during the native checks. Only
    /// storage worktrees have this proof. Exact checkout plans bind their own.
    fn validate_with_worktree_baseline(
        &self,
        record: &Record,
        context: &Context,
        selected: &[String],
    ) -> Result<Option<String>, ProtocolError>;
    /// Validate a recognized source-worktree disposal intent without running
    /// the unbounded discovery context or full native safety checks.
    fn validate_disposal_intent(
        &self,
        record: &Record,
        repository_id: &str,
        now_ms: u64,
        reviewed_ignored_files: Option<&[api::IgnoredFileReview]>,
    ) -> Result<(String, Option<super::model::IgnoredReview>), ProtocolError>;
    fn remove(
        &self,
        record: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
    ) -> Result<(), ProtocolError>;
    /// Set `attempted` before an effect can occur. A durable intent does not
    /// imply that the last native checks allowed the first unlink. Providers
    /// without a finer boundary retain the conservative original behavior.
    fn remove_with_progress(
        &self,
        record: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
        attempted: &mut bool,
    ) -> Result<(), ProtocolError> {
        *attempted = true;
        self.remove(record, context, selected, job_id)
    }
    /// Used only after a durable mutation intent exists, including restart.
    fn absent(&self, record: &Record, context: &Context) -> Result<bool, ProtocolError>;
    fn absent_checkouts(
        &self,
        _targets: &[&BoundCheckout],
        _context: &Context,
    ) -> Result<BTreeSet<String>, ProtocolError> {
        Err(blocked("checkout_provider_unsupported"))
    }
    fn absent_step(
        &self,
        record: &Record,
        context: &Context,
        _cursor: &mut Option<String>,
        _budget: DiscoveryBudget,
    ) -> Result<Option<bool>, ProtocolError> {
        self.absent(record, context).map(Some)
    }
    fn save_recovery(&self, record: &Record, job_id: &str) -> Result<(), ProtocolError>;
    fn resume(
        &self,
        record: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
    ) -> Result<(), ProtocolError>;
    fn legacy_group(
        &self,
        deployment_id: &str,
        records: &[Record],
        context: &Context,
    ) -> Result<Vec<String>, ProtocolError>;
}

pub struct HostBackend {
    config: Config,
    database: crate::database::Database,
    docker: Arc<dyn DockerControl>,
}

impl HostBackend {
    pub fn new(config: Config, database: crate::database::Database) -> Self {
        Self {
            config,
            database,
            docker: Arc::new(DockerCli::default()),
        }
    }
    pub fn with_docker(
        config: Config,
        database: crate::database::Database,
        docker: Arc<dyn DockerControl>,
    ) -> Self {
        Self {
            config,
            database,
            docker,
        }
    }
}

impl Backend for HostBackend {
    fn observe_checkout_step(
        &self,
        binding: &super::lifecycle::CheckoutBinding,
        integration: Option<super::lifecycle::IntegrationProof>,
        context: &Context,
        cursor: &mut CheckoutObservationCursor,
        budget: CheckoutReviewBudget,
    ) -> Result<Option<(Record, super::lifecycle::BoundCheckout)>, ProtocolError> {
        self.observe_checkout_target_step(binding, integration, context, cursor, budget)
    }
    fn observe_checkout(
        &self,
        binding: &super::lifecycle::CheckoutBinding,
        integration: Option<super::lifecycle::IntegrationProof>,
        context: &Context,
    ) -> Result<(Record, super::lifecycle::BoundCheckout), ProtocolError> {
        self.observe_checkout_target(binding, integration, context)
    }
    fn reobserve_step(
        &self,
        record: &Record,
        context: &Context,
        cursor: &mut ReobserveCursor,
        budget: DiscoveryBudget,
    ) -> Result<Option<Record>, ProtocolError> {
        self.reobserve_worktree_step(record, context, cursor, budget)
    }
    fn resume(
        &self,
        r: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
    ) -> Result<(), ProtocolError> {
        if let Some(target) = context.checkout_removals.get(&r.artifact.artifact_id) {
            return self.resume_checkout_target(target, context);
        }
        if matches!(r.locator, Locator::Mount { .. }) {
            self.validate_mount_recovery(r, context, selected, job_id)?;
            self.remove_mount(r, job_id)
        } else {
            self.remove(r, context, selected, job_id)
        }
    }
    fn save_recovery(&self, r: &Record, job_id: &str) -> Result<(), ProtocolError> {
        if matches!(r.locator, Locator::Mount { .. }) {
            return self.save_mount_recovery(r, job_id);
        }
        self.save_private_definition(r, job_id)
    }

    fn validate_disposal_intent(
        &self,
        record: &Record,
        repository_id: &str,
        now_ms: u64,
        reviewed_ignored_files: Option<&[api::IgnoredFileReview]>,
    ) -> Result<(String, Option<super::model::IgnoredReview>), ProtocolError> {
        self.validate_intent(record, repository_id, now_ms, reviewed_ignored_files)
    }

    /// One fresh, complete roster per selected owner in this call only. The
    /// mutation and recovery paths make separate calls around each change.
    fn absent_checkouts(
        &self,
        targets: &[&BoundCheckout],
        context: &Context,
    ) -> Result<BTreeSet<String>, ProtocolError> {
        use std::{collections::BTreeMap, ffi::OsStr, os::unix::ffi::OsStrExt};
        let mut absent = BTreeSet::new();
        let mut linked = BTreeMap::<_, Vec<_>>::new();
        for &target in targets {
            if !fs::absent(&target.binding.path)? {
                continue;
            }
            if target.independent {
                absent.insert(target.artifact_id.clone());
            } else {
                linked
                    .entry(&target.binding.canonical_path)
                    .or_default()
                    .push(target);
            }
        }
        for (root, group) in linked {
            let identity = fs::identity(root)?;
            let listing = git_worktree_bytes(root, context)?;
            let registered = listing
                .split(|b| *b == 0)
                .filter_map(|field| field.strip_prefix(b"worktree "))
                .map(OsStr::from_bytes)
                .collect::<BTreeSet<_>>();
            if !listing.ends_with(b"\0\0")
                || !registered.contains(root.as_os_str())
                || fs::identity(root)? != identity
            {
                return Err(blocked("git_baseline_unverified"));
            }
            for target in group {
                if !registered.contains(target.binding.path.as_os_str())
                    && fs::absent(&target.binding.path)?
                {
                    absent.insert(target.artifact_id.clone());
                }
            }
        }
        Ok(absent)
    }

    fn absent(&self, r: &Record, context: &Context) -> Result<bool, ProtocolError> {
        match &r.locator {
            Locator::Directory { path, .. } => {
                if let Some(target) = context.checkout_removals.get(&r.artifact.artifact_id) {
                    self.checkout_absent(target, context)
                } else {
                    fs::absent(path)
                }
            }
            Locator::Docker { .. } => self.docker_absent(r, context),
            Locator::Mount { target, .. } => {
                Ok(!self.mount_entries()?.iter().any(|e| e.target == *target)
                    && !fs::mount_targets()?
                        .iter()
                        .any(|p| p == target || p.starts_with(target)))
            }
            Locator::Evidence { .. } => self.evidence_absent(r, context),
        }
    }

    fn absent_step(
        &self,
        record: &Record,
        context: &Context,
        cursor: &mut Option<String>,
        budget: DiscoveryBudget,
    ) -> Result<Option<bool>, ProtocolError> {
        if matches!(record.locator, Locator::Evidence { .. }) {
            self.evidence_absent_step(record, context, cursor, budget)
        } else {
            self.absent(record, context).map(Some)
        }
    }

    fn discover(&self, context: &Context) -> Result<Discovery, ProtocolError> {
        let mut cursor = DiscoveryCursor::default();
        loop {
            if let Some(result) =
                self.discover_host_step(context, &mut cursor, DiscoveryBudget::default())?
            {
                return Ok(result);
            }
        }
    }

    fn discover_step(
        &self,
        context: &Context,
        cursor: &mut DiscoveryCursor,
        budget: DiscoveryBudget,
    ) -> Result<Option<Discovery>, ProtocolError> {
        self.discover_host_step(context, cursor, budget)
    }

    fn validate_with_worktree_baseline(
        &self,
        r: &Record,
        context: &Context,
        selected: &[String],
    ) -> Result<Option<String>, ProtocolError> {
        if r.artifact.protected {
            return Err(blocked("explicitly_protected"));
        }
        if r.contains_retained_data(&context.retained_process_data) {
            return Err(blocked("retained_process_data"));
        }
        if context.protected_resources.contains(&r.resource_key)
            || context.protected_ancestors.contains(&r.resource_key)
        {
            return Err(blocked("protected_shared_data"));
        }
        if context.leased_resources.contains(&r.resource_key)
            || context.leased_ancestors.contains(&r.resource_key)
        {
            return Err(blocked("active_lease"));
        }
        if matches!(r.locator, Locator::Evidence { .. }) {
            for alias in &r.private_aliases {
                let (device, inode) = fs::identity(alias)?;
                let key = format!("fs:{device}:{inode}");
                if context.protected_ancestors.contains(&key) {
                    return Err(blocked("protected_shared_data"));
                }
                if context.leased_ancestors.contains(&key) {
                    return Err(blocked("active_lease"));
                }
            }
        }
        for alias in &r.private_aliases {
            for path in alias.ancestors() {
                if let Ok((device, inode)) = fs::identity(path) {
                    if context
                        .protected_resources
                        .contains(&format!("fs:{device}:{inode}"))
                    {
                        return Err(blocked("protected_shared_data"));
                    }
                    if context
                        .leased_resources
                        .contains(&format!("fs:{device}:{inode}"))
                    {
                        return Err(blocked("active_lease"));
                    }
                }
            }
        }
        if context.leased_artifacts.contains(&r.artifact.artifact_id) {
            return Err(blocked("active_lease"));
        }
        match &r.locator {
            Locator::Directory {
                path,
                device,
                inode,
                root,
                git_root,
            } => {
                super::builds::validate(&self.database, r, context)?;
                let adopted_generated = revalidate::adopted_generated(r, context);
                if r.artifact.kind != api::Kind::Worktree
                    && supports_revalidation(r)
                    && r.artifact.group_id.is_some()
                    && !adopted_generated
                {
                    return Err(blocked("revalidation_root_membership_changed"));
                }
                if adopted_generated {
                    let configured = context
                        .roots
                        .iter()
                        .find(|configured| {
                            configured.path == *root
                                && r.artifact.group_id.as_ref() == Some(&configured.root.root_id)
                        })
                        .ok_or_else(|| blocked("revalidation_root_membership_changed"))?;
                    if fs::identity(root)? != (configured.device, configured.inode) {
                        return Err(blocked("configured_root_identity_changed"));
                    }
                }
                let cargo_target = revalidate::adopted_cargo_target(r);
                if cargo_target {
                    revalidate::cargo_baseline(r, path, root, git_root.as_deref(), context)?;
                }
                let node_install = revalidate::adopted_node_install(r);
                let next_output = r.next_output_baseline.is_some();
                if next_output {
                    self.validate_next_output(r, path, root, git_root.as_deref(), context)?;
                }
                let closed_links_allowed = r.cargo_build.is_some()
                    || adopted_generated
                    || cargo_target
                    || node_install
                    || next_output;
                let native_backup =
                    native_backup_generation(path, root, r.artifact.kind, &self.config);
                validate_path(path, &self.config, native_backup, &self.database)?;
                if !path.starts_with(root) {
                    return Err(blocked("outside_registered_root"));
                }
                if fs::identity(path)? != (*device, *inode) {
                    return Err(blocked("identity_changed"));
                }
                if external_checkout_build(r, context)
                    && !configured::enclosing_checkouts(path, context)?.is_empty()
                {
                    return Err(blocked("checkout_output_overlaps_source"));
                }
                if native_backup {
                    self.native_backup_root_identity(r, root, context)?;
                    if path
                        .join("retirement-pending.json")
                        .symlink_metadata()
                        .is_ok()
                    {
                        return Err(blocked("activation_acceptance_pending"));
                    }
                    fs::validate_native_snapshot(path)?;
                }
                if r.artifact.kind == api::Kind::Backup && !context.discovering {
                    self.validate_backup_floor(r, context)?;
                }
                self.validate_directory_use(r, path, context, selected)?;
                let measured = if context.discovering {
                    context
                        .discovery_measurements
                        .get(path)
                        .cloned()
                        .map(Ok)
                        .unwrap_or_else(|| fs::measure_tree(path, tree_scope(r)))?
                } else {
                    fs::measure_tree(path, tree_scope(r))?
                };
                if measured.protected_metadata
                    && (generated_kind(r.artifact.kind) || adopted_generated)
                {
                    return Err(blocked("protected_source_or_credentials"));
                }
                if !context.discovering
                    && (adopted_generated
                        || matches!(
                            r.artifact.kind,
                            api::Kind::BuildOutput
                                | api::Kind::DependencyCache
                                | api::Kind::BackingDirectory
                        ))
                    && r.last_activity_signature
                        != format!(
                            "{}:{}:{}",
                            measured.newest_modified_ns, measured.bytes, measured.entries
                        )
                {
                    return Err(blocked("activity_changed"));
                }
                if measured.nested_git && r.artifact.kind != api::Kind::Worktree {
                    return Err(blocked("nested_repository"));
                }
                if r.artifact.kind != api::Kind::Worktree
                    && supports_revalidation(r)
                    && measured.multiply_linked
                    && !closed_links_allowed
                {
                    return Err(blocked("external_alias"));
                }
                let mut baseline = None;
                if r.artifact.kind == api::Kind::Worktree {
                    if let Some(target) = context.checkout_removals.get(&r.artifact.artifact_id) {
                        self.validate_checkout_target(r, target, context)?;
                    } else {
                        let observed =
                            self.validate_worktree(r, path, git_root.as_deref(), context)?;
                        if r.worktree_baseline
                            .as_ref()
                            .is_some_and(|expected| *expected != observed)
                        {
                            return Err(blocked("git_baseline_changed"));
                        }
                        baseline = Some(observed);
                    }
                } else if generated_kind(r.artifact.kind) && r.artifact.group_id.is_some() {
                    self.require_configured_proof(r, context)?;
                } else if let Some(git) = git_root {
                    let git = context
                        .repositories
                        .iter()
                        .find(|repository| repository.root == *git)
                        .and_then(|repository| {
                            context
                                .worktrees
                                .iter()
                                .filter(|(id, worktree)| {
                                    id == &repository.id && path.starts_with(worktree)
                                })
                                .max_by_key(|(_, worktree)| worktree.components().count())
                                .map(|(_, worktree)| worktree.as_path())
                        })
                        .unwrap_or(git);
                    if !git_bytes(
                        git,
                        &[
                            "ls-files",
                            "-z",
                            "--",
                            path.to_str().ok_or_else(|| blocked("non_utf8_path"))?,
                        ],
                        context,
                    )?
                    .is_empty()
                    {
                        return Err(blocked("tracked_source"));
                    }
                }
                validate_mounted_path(r, path, selected)?;
                #[cfg(target_os = "linux")]
                if closed_links_allowed && measured.multiply_linked {
                    if node_install && !next_output {
                        revalidate::repository_dependency_baseline(
                            r,
                            path,
                            root,
                            git_root.as_deref(),
                            context,
                        )?;
                    }
                    let (fresh, proof) = fs::measure_closed_links(path, tree_scope(r))?;
                    if fresh.protected_metadata {
                        return Err(blocked("protected_source_or_credentials"));
                    }
                    if fresh.nested_git {
                        return Err(blocked("nested_repository"));
                    }
                    // Creating and removing an alias changes ctime even when
                    // its reader still maps the inode. Report the live reader
                    // first. Drift still blocks an inactive, changed target.
                    if processes_reference_with_identities(&r.private_aliases, &proof.identities())?
                    {
                        return Err(blocked("active_process"));
                    }
                    if fresh != measured {
                        return Err(blocked("activity_changed"));
                    }
                    proof.validate()?;
                }
                if !context.discovering
                    && r.directory_baseline.is_some()
                    && measured.directory_baseline != r.directory_baseline
                {
                    return Err(blocked("activity_changed"));
                }
                Ok(baseline)
            }
            Locator::Docker { .. } => self.validate_docker(r, context, selected).map(|_| None),
            Locator::Mount { .. } => self.validate_mount(r, context, selected).map(|_| None),
            Locator::Evidence { .. } => self.validate_evidence(r, context).map(|_| None),
        }
    }

    fn remove(
        &self,
        r: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
    ) -> Result<(), ProtocolError> {
        let mut attempted = false;
        self.remove_with_progress(r, context, selected, job_id, &mut attempted)
    }

    fn remove_with_progress(
        &self,
        r: &Record,
        context: &Context,
        selected: &[String],
        job_id: &str,
        attempted: &mut bool,
    ) -> Result<(), ProtocolError> {
        if r.cargo_build.as_ref().is_some_and(|b| b.retained()) {
            return Err(blocked("retained_release"));
        }
        self.validate(r, context, selected)?;
        check_deadline(context)?;
        if matches!(r.locator, Locator::Directory { .. })
            && r.artifact.kind == api::Kind::Worktree
            && let Some(target) = context.checkout_removals.get(&r.artifact.artifact_id)
        {
            return self.remove_checkout_target(r, target, context, job_id, attempted);
        }
        #[cfg(target_os = "linux")]
        if let Locator::Directory {
            path,
            device,
            inode,
            ..
        } = &r.locator
            && generated_kind(r.artifact.kind)
            && (r.cargo_build.is_some()
                || external_checkout_build(r, context)
                || r.next_output_baseline.is_some()
                || revalidate::adopted_generated(r, context)
                || revalidate::adopted_cargo_target(r)
                || revalidate::adopted_node_install(r))
        {
            return fs::remove_generated_tree(
                path,
                tree_scope(r),
                (*device, *inode),
                r.directory_baseline,
                attempted,
                |identities| {
                    #[cfg(test)]
                    if let Some(change) = GENERATED_FINAL_CHECK.take() {
                        change();
                    }
                    // This walk may take time. A Git add in any enclosing
                    // checkout need not change a single observed file.
                    if r.artifact.group_id.is_some() {
                        self.require_configured_proof(r, context)?;
                    }
                    if external_checkout_build(r, context)
                        && !configured::enclosing_checkouts(path, context)?.is_empty()
                    {
                        return Err(blocked("checkout_output_overlaps_source"));
                    }
                    if processes_reference_with_identities(&r.private_aliases, identities)? {
                        return Err(blocked("active_process"));
                    }
                    check_deadline(context)
                },
            );
        }
        *attempted = true;
        match &r.locator {
            Locator::Directory {
                path,
                device,
                inode,
                root,
                git_root,
            } => {
                if r.artifact.kind == api::Kind::Worktree {
                    let git = git_root
                        .as_deref()
                        .ok_or_else(|| blocked("git_owner_unknown"))?;
                    git_bytes(
                        git,
                        &[
                            "worktree",
                            "remove",
                            "--",
                            path.to_str().ok_or_else(|| blocked("non_utf8_path"))?,
                        ],
                        context,
                    )
                    .map_err(|_| unavailable("worktree_removal_failed"))?;
                    if path.exists() {
                        return Err(unavailable("worktree_removal_unverified"));
                    }
                    Ok(())
                } else if native_backup_generation(path, root, r.artifact.kind, &self.config) {
                    fs::remove_native_snapshot(
                        path,
                        (*device, *inode),
                        self.native_backup_root_identity(r, root, context)?,
                    )
                } else {
                    fs::remove_tree(
                        path,
                        (*device, *inode),
                        false,
                        generated_kind(r.artifact.kind),
                    )
                }
            }
            Locator::Docker { .. } => self.remove_docker(r),
            Locator::Mount { .. } => self.remove_mount(r, job_id),
            Locator::Evidence { .. } => self.remove_evidence(r, context),
        }
    }

    fn legacy_group(
        &self,
        id: &str,
        records: &[Record],
        context: &Context,
    ) -> Result<Vec<String>, ProtocolError> {
        if !context.observed.contains_key(id) {
            return Err(blocked("legacy_identity_not_registered"));
        }
        let owned = records
            .iter()
            .filter(|r| r.owner_deployment.as_deref() == Some(id))
            .collect::<Vec<_>>();
        if owned.is_empty() {
            return Err(blocked("legacy_inventory_unavailable"));
        }
        let ids = owned
            .iter()
            .map(|r| r.artifact.artifact_id.clone())
            .collect::<Vec<_>>();
        for r in owned {
            self.validate(r, context, &ids)?;
        }
        Ok(ids)
    }
}

pub fn validate_root(
    path: &Path,
    config: &Config,
    database: &crate::database::Database,
) -> Result<(), ProtocolError> {
    validate_path(path, config, false, database)
}

pub fn validate_configured_root(
    path: &Path,
    kind: api::Kind,
    config: &Config,
    database: &crate::database::Database,
) -> Result<(), ProtocolError> {
    validate_path(
        path,
        config,
        kind == api::Kind::Backup && path == config.state_dir.join("cutover"),
        database,
    )
}

fn native_backup_generation(path: &Path, root: &Path, kind: api::Kind, config: &Config) -> bool {
    kind == api::Kind::Backup
        && root == config.state_dir.join("cutover")
        && path.parent() == Some(root)
}

pub(super) fn validate_path(
    path: &Path,
    config: &Config,
    native_backup: bool,
    database: &crate::database::Database,
) -> Result<(), ProtocolError> {
    if !path.is_absolute()
        || path.components().any(|p| {
            matches!(
                p,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(blocked("invalid_storage_path"));
    }
    if path.components().count() < 4 {
        return Err(blocked("protected_root"));
    }
    let postgres_data = database
        .data_directory()
        .ok_or_else(|| unavailable("postgres_data_binding_unavailable"))?;
    let postgres_root = postgres_data
        .parent()
        .ok_or_else(|| unavailable("postgres_data_binding_unavailable"))?;
    if path.starts_with(postgres_root) || postgres_root.starts_with(path) {
        return Err(blocked("protected_system_data"));
    }
    let excluded = [
        "/etc", "/usr", "/bin", "/sbin", "/boot", "/dev", "/proc", "/sys", "/run",
    ];
    if excluded.iter().any(|p| path.starts_with(p))
        || path.starts_with("/var/lib/docker")
        || path.starts_with("/var/lib/devcoordinator2-postgres")
        || Path::new("/var/lib/devcoordinator2-postgres").starts_with(path)
        || (path.starts_with(&config.state_dir) && !native_backup)
        || config.state_dir.starts_with(path)
    {
        return Err(blocked("protected_system_data"));
    }
    if path.components().any(|p|matches!(p,std::path::Component::Normal(s) if s==".git" || fs::protected_metadata_name(s))) {return Err(blocked("protected_source_or_credentials"));}
    Ok(())
}

fn external_checkout_build(record: &Record, context: &Context) -> bool {
    context.checkout_removals.values().any(|target| {
        target.selected_outputs().any(|output| {
            output.id == record.artifact.artifact_id
                && output.disposition
                    == devcoordinator2_api::project::cleanup::ArtifactDisposition::Remove
        })
    })
}

fn generated_kind(kind: api::Kind) -> bool {
    matches!(
        kind,
        api::Kind::BuildOutput | api::Kind::DependencyCache | api::Kind::Unknown
    )
}

fn validate_mounted_path(
    record: &Record,
    path: &Path,
    selected: &[String],
) -> Result<(), ProtocolError> {
    let allowed_mount = record
        .artifact
        .dependencies
        .iter()
        .any(|id| selected.contains(id));
    if fs::mount_targets()?
        .iter()
        .any(|p| p == path || p.starts_with(path))
        && !allowed_mount
    {
        return Err(blocked("mounted_path"));
    }
    Ok(())
}

impl HostBackend {
    fn validate_directory_use(
        &self,
        record: &Record,
        path: &Path,
        context: &Context,
        selected: &[String],
    ) -> Result<(), ProtocolError> {
        self.validate_mount_consumers(record, context, selected)?;
        if context
            .current_paths
            .iter()
            .any(|p| path.starts_with(p) || p.starts_with(path))
        {
            return Err(blocked("current_deployment"));
        }
        if context
            .active_worktrees
            .iter()
            .any(|p| path.starts_with(p) || p.starts_with(path))
        {
            return Err(blocked("active_worktree"));
        }
        if processes_reference(&record.private_aliases)? {
            return Err(blocked("active_process"));
        }
        Ok(())
    }

    fn relocated_artifact_id(&self, encoded: &str) -> Result<Option<String>, ProtocolError> {
        // The JSONB index selects the exact evidence locator or physical
        // directory first. The history check is then an indexed lookup for
        // that artifact. Directory root changes are allowed only for a
        // unique match, or when the full locator resolves the ambiguity.
        let mut matches = self.database.read(|connection| {
            let mut query = connection.prepare(
                "SELECT a.artifact_id, ($1::jsonb->>'type' <> 'directory' OR (
                     a.record_json#>>'{locator,root}' IS NOT DISTINCT FROM ($1::jsonb->>'root')
                     AND a.record_json#>>'{locator,git_root}' IS NOT DISTINCT FROM ($1::jsonb->>'git_root')
                 )) AS exact
                 FROM storage_artifacts a
                 WHERE a.removed_at_ms IS NULL AND a.record_json @> jsonb_build_object('locator',
                     CASE WHEN $1::jsonb->>'type' = 'directory' THEN $1::jsonb - 'root' - 'git_root'
                          ELSE $1::jsonb END)
                 AND EXISTS (SELECT 1 FROM storage_changes s WHERE s.artifact_id=a.artifact_id
                     AND s.kind='source_paths_relocated' OFFSET 0)
                 ORDER BY exact DESC, a.artifact_id DESC LIMIT 2",
            )?;
            Ok(query.query_map([encoded], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        }).map_err(db_error)?.into_iter();
        let Some((id, exact)) = matches.next() else {
            return Ok(None);
        };
        if !exact && matches.next().is_some() {
            return Err(blocked("relocated_storage_identity_ambiguous"));
        }
        Ok(Some(id))
    }

    pub(super) fn candidate(
        &self,
        kind: api::Kind,
        effect: api::Effect,
        name: String,
        locator: Locator,
        context: &Context,
    ) -> Result<Record, ProtocolError> {
        let encoded = json(&locator)?;
        let fingerprint = hash(encoded.as_bytes());
        // Committing a source move can relocate directories and evidence.
        // Native Docker and mount bindings block that move instead.
        let relocated = match &locator {
            Locator::Directory {
                path,
                device,
                inode,
                ..
            } => {
                let id = self.relocated_artifact_id(&encoded)?;
                // A concurrent move must not make an older observation issue
                // another ID for the former path after the database changed.
                if fs::identity(path)? != (*device, *inode) {
                    return Err(blocked("identity_changed"));
                }
                id
            }
            Locator::Evidence { .. } => self.relocated_artifact_id(&encoded)?,
            Locator::Docker { .. } | Locator::Mount { .. } => None,
        };
        let id = relocated.unwrap_or_else(|| stable_id("sa", encoded.as_bytes()));
        Ok(Record {
            update_sequence: 0,
            artifact: api::Artifact {
                artifact_id: id.clone(),
                revision: 1,
                repository_id: None,
                repository_name: None,
                group_id: None,
                group_name: None,
                accounting_id: hash(id.as_bytes()),
                name: name.chars().take(180).collect(),
                kind,
                effect,
                ownership: "unknown".into(),
                filesystem_id: None,
                allocated_bytes: None,
                last_used_at_ms: None,
                observed_since_ms: context.now_ms,
                verified_at_ms: Some(context.now_ms),
                eligible_at_ms: None,
                safety: api::Safety::NeedsReview,
                reasons: Vec::new(),
                protected: false,
                deletable: false,
                automatic_eligible: false,
                dependencies: Vec::new(),
                aliases: Vec::new(),
                removed_at_ms: None,
            },
            locator,
            resource_key: id,
            ancestor_keys: Vec::new(),
            fingerprint,
            last_activity_signature: String::new(),
            owner_deployment: None,
            discovered_effect: effect,
            disposal_approved: false,
            disposal_reason: None,
            blockers: Vec::new(),
            recovery_lineage: None,
            recovery_verified: false,
            recovery_created_at_ms: None,
            private_aliases: Vec::new(),
            retention_eligible: false,
            ignored_review: None,
            next_output_baseline: None,
            configured_checkout: None,
            worktree_baseline: None,
            directory_baseline: None,
            cargo_build: None,
        })
    }
}

fn contains_tracked_source(
    checkout: &Path,
    path: &Path,
    context: &Context,
) -> Result<bool, ProtocolError> {
    let path = path.to_str().ok_or_else(|| blocked("non_utf8_path"))?;
    let (files, warning) = git_bytes_with_stderr(
        checkout,
        &["--literal-pathspecs", "ls-files", "-z", "--", path],
        context,
    )?;
    if !warning.is_empty() {
        return Err(unavailable("source_discovery_incomplete"));
    }
    Ok(!files.is_empty())
}

/// A tracked exception changes an earlier catalogue classification. Check
/// the same physical directory and its own checkout's live index at the write.
pub(super) fn still_tracked_source(old: &Record, context: &Context) -> bool {
    let Locator::Directory {
        path,
        device,
        inode,
        root,
        git_root: Some(main),
    } = &old.locator
    else {
        return false;
    };
    let Some(id) = &old.artifact.repository_id else {
        return false;
    };
    context
        .repositories
        .iter()
        .any(|r| r.id == *id && r.root == *main)
        && !context.git_worktree_gaps.contains(id)
        && context.git_worktrees.contains(&(id.clone(), root.clone()))
        && !context
            .worktrees
            .iter()
            .any(|(other, p)| p == root && other != id)
        && path.starts_with(root)
        && fs::identity(path).ok() == Some((*device, *inode))
        && matches!(contains_tracked_source(root, path, context), Ok(true))
}

pub(super) fn git_bytes(
    root: &Path,
    args: &[&str],
    context: &Context,
) -> Result<Vec<u8>, ProtocolError> {
    git_bytes_with_stderr(root, args, context).map(|(stdout, _)| stdout)
}

pub(super) fn git_bytes_with_stderr(
    root: &Path,
    args: &[&str],
    context: &Context,
) -> Result<(Vec<u8>, Vec<u8>), ProtocolError> {
    git_bytes_with_stderr_limit(root, args, context, None)
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) enum CheckoutStep {
    BeforeGuard,
    BeforeIntent,
    GitObserved,
    FinalCheck,
    FilesRemoved,
}

#[cfg(test)]
pub(crate) type CheckoutMutation = (&'static str, CheckoutStep, Box<dyn FnOnce()>);

#[cfg(test)]
thread_local! {
    pub(crate) static WORKTREE_READS: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static CHECKOUT_MUTATION: std::cell::RefCell<Option<CheckoutMutation>> = const { std::cell::RefCell::new(None) };
    pub(crate) static GENERATED_FINAL_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn checkout_step(target: &BoundCheckout, step: CheckoutStep) {
    if let Some((_, _, change)) = CHECKOUT_MUTATION.with_borrow_mut(|hook| {
        hook.take_if(|(id, at, _)| *id == target.binding.worktree_id && *at == step)
    }) {
        change();
    }
}

pub(super) fn git_worktree_bytes(root: &Path, context: &Context) -> Result<Vec<u8>, ProtocolError> {
    #[cfg(test)]
    WORKTREE_READS.with_borrow_mut(|reads| {
        if let Some(reads) = reads {
            reads.push(root.to_path_buf());
        }
    });
    git_bytes_with_stderr_limit(
        root,
        &["worktree", "list", "--porcelain", "-z"],
        context,
        Some(WORKTREE_LIST_OUTPUT_LIMIT),
    )
    .map(|(stdout, _)| stdout)
}

// Status can be empty for changed tracked files marked skip-worktree or
// assume-unchanged. Only a separate, exact checkout content proof can cover
// such a file. Generic storage never has that proof.
const INDEX_FLAGS: &[&str] = &["ls-files", "-v", "-z", "--cached"];

fn index_needs_review(
    listing: &[u8],
    sources: Option<&super::checkout_sources::SourceScope>,
) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if listing.is_empty() {
        return false;
    }
    let Some(rows) = listing.strip_suffix(&[0]) else {
        return true;
    };
    rows.split(|byte| *byte == 0).any(|row| match row {
        [b'H', b' ', name @ ..] if !name.is_empty() => false,
        [b'S' | b's' | b'h', b' ', name @ ..] if !name.is_empty() => {
            let path = Path::new(std::ffi::OsStr::from_bytes(name));
            sources.is_none_or(|scope| scope.file(path).is_none())
        }
        _ => true,
    })
}

fn git_bytes_with_stderr_limit(
    root: &Path,
    args: &[&str],
    context: &Context,
    output_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), ProtocolError> {
    let mut registered = context.repositories.iter().filter(|repository| {
        repository.root == root
            || context
                .worktrees
                .iter()
                .any(|(id, path)| id == &repository.id && path == root)
    });
    let repository = registered
        .next()
        .ok_or_else(|| blocked("git_execution_owner_unverified"))?;
    let uid = if let Some(&owner) = context.archived_clone_owners.get(root) {
        use std::os::unix::fs::MetadataExt;
        // A linked worktree, path alias, conflicting registration or re-owned
        // directory cannot inherit authority from the archived clone.
        let git_dir = root.join(".git");
        let matches =
            repository.root == root && repository.execution_uid == 0 && registered.next().is_none();
        let owned = |path: &Path| {
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == owner)
        };
        (matches
            && root.canonicalize().is_ok_and(|p| p == root)
            && owned(root)
            && owned(&git_dir)
            && std::fs::symlink_metadata(git_dir.join("commondir"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
        .then_some(owner)
    } else {
        Some(repository.execution_uid)
    }
    .filter(|uid| *uid != 0)
    .ok_or_else(|| blocked("git_execution_owner_unverified"))?;
    let mut arguments = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("-C"),
        root.as_os_str().to_owned(),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        OsString::from("core.hooksPath=/dev/null"),
    ];
    arguments.extend(args.iter().map(OsString::from));
    let program = if unsafe { libc::geteuid() } == 0 {
        let gid = crate::systemd::primary_gid(uid)
            .map_err(|_| blocked("git_execution_owner_unverified"))?;
        let mut prefix = vec![
            format!("--reuid={uid}").into(),
            format!("--regid={gid}").into(),
            "--init-groups".into(),
            "--reset-env".into(),
            "--".into(),
            "/usr/bin/git".into(),
        ];
        prefix.extend(arguments);
        arguments = prefix;
        "/usr/bin/setpriv"
    } else {
        if unsafe { libc::geteuid() } != uid {
            return Err(blocked("git_execution_owner_unverified"));
        }
        "/usr/bin/git"
    };
    let remaining = super::registration::remaining(PROBE_TIMEOUT)?;
    let output = match output_limit {
        Some(limit) => run_bounded_with_limit(Path::new(program), &arguments, remaining, limit),
        None => run_bounded(Path::new(program), &arguments, remaining),
    }
    .ok_or_else(|| unavailable("git_observation_unavailable"))?;
    if !output.status.success() || output.truncated {
        return Err(blocked("git_baseline_unverified"));
    }
    Ok((output.stdout, output.stderr))
}

pub(crate) fn processes_reference(paths: &[PathBuf]) -> Result<bool, ProtocolError> {
    processes_reference_with_identities(paths, &BTreeSet::new())
}

fn processes_reference_with_identities(
    paths: &[PathBuf],
    identities: &BTreeSet<(u64, u64)>,
) -> Result<bool, ProtocolError> {
    processes_reference_observing_cwd(paths, identities, &std::collections::BTreeMap::new())
}

pub(crate) fn processes_reference_observing_cwd(
    paths: &[PathBuf],
    identities: &BTreeSet<(u64, u64)>,
    readers: &std::collections::BTreeMap<u32, &Path>,
) -> Result<bool, ProtocolError> {
    processes_reference_in(
        Path::new("/proc"),
        paths,
        identities,
        readers,
        &mut crate::process_stat::ExitChecks::new(super::registration::deadline()),
    )
}

fn processes_reference_in(
    proc_root: &Path,
    paths: &[PathBuf],
    identities: &BTreeSet<(u64, u64)>,
    readers: &std::collections::BTreeMap<u32, &Path>,
    checks: &mut crate::process_stat::ExitChecks,
) -> Result<bool, ProtocolError> {
    let incomplete = |_| {
        super::registration::check_time()
            .err()
            .unwrap_or_else(|| unavailable("process_inventory_incomplete"))
    };
    checks.any_reference(incomplete, |exits| {
        inspect_references(proc_root, paths, identities, readers, exits)
    })
}

fn inspect_references(
    proc_root: &Path,
    paths: &[PathBuf],
    identities: &BTreeSet<(u64, u64)>,
    readers: &std::collections::BTreeMap<u32, &Path>,
    exits: &mut crate::process_stat::ProcessScan<'_>,
) -> Result<bool, ProtocolError> {
    use std::os::unix::fs::MetadataExt;
    if paths.is_empty() && identities.is_empty() {
        return Ok(false);
    }
    #[cfg(target_os = "linux")]
    let mapped = identities
        .iter()
        .map(|(device, inode)| {
            (
                u64::from(libc::major(*device)),
                u64::from(libc::minor(*device)),
                *inode,
            )
        })
        .collect::<BTreeSet<_>>();
    #[cfg(not(target_os = "linux"))]
    let mapped = BTreeSet::<(u64, u64, u64)>::new();
    let entries =
        std::fs::read_dir(proc_root).map_err(|_| unavailable("process_inventory_unavailable"))?;
    let own = std::process::id();
    'process: for entry in entries {
        super::registration::check_time()?;
        let entry = entry.map_err(|_| unavailable("process_inventory_unavailable"))?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let root = entry.path();
        // The leader's handles can disappear while a sibling still has the
        // protected file open. Bind both ends of this scan to one process.
        let Some(start) = exits.live_start_ticks(&root, pid)? else {
            continue;
        };
        let mut links = vec![root.join("cwd"), root.join("exe")];
        match std::fs::read_dir(root.join("fd")) {
            Ok(fd) => {
                for item in fd {
                    match item {
                        Ok(item) => links.push(item.path()),
                        Err(e)
                            if e.kind() == std::io::ErrorKind::NotFound
                                || e.raw_os_error() == Some(libc::ESRCH) =>
                        {
                            exits.confirm_exit(&root, pid, Some(start))?;
                            continue 'process;
                        }
                        Err(_) => return Err(unavailable("process_inventory_incomplete")),
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                exits.confirm_exit(&root, pid, Some(start))?;
                continue;
            }
            Err(_) => return Err(unavailable("process_inventory_incomplete")),
        }
        for link in links {
            if !identities.is_empty() {
                match std::fs::metadata(&link) {
                    Ok(metadata) if identities.contains(&(metadata.dev(), metadata.ino())) => {
                        return Ok(true);
                    }
                    Ok(_) => {}
                    Err(error)
                        if error.raw_os_error() == Some(libc::ESRCH)
                            || matches!(
                                error.kind(),
                                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                            ) => {}
                    Err(_) => return Err(unavailable("process_inventory_incomplete")),
                }
            }
            match std::fs::read_link(&link) {
                Ok(target)
                    if readers.get(&pid).is_some_and(|expected| {
                        link == root.join("cwd") && target == **expected
                    }) => {}
                Ok(target) if paths.iter().any(|p| target == *p || target.starts_with(p)) => {
                    return Ok(true);
                }
                Ok(_) => {}
                // Individual descriptors can close and links may be absent
                // during exec. The group identity and maps still need proof.
                Err(e)
                    if e.raw_os_error() == Some(libc::ESRCH)
                        || matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                        ) => {}
                Err(_) => return Err(unavailable("process_inventory_incomplete")),
            }
        }
        match std::fs::read_to_string(root.join("maps")) {
            Ok(maps) => {
                for line in maps.lines() {
                    if !mapped.is_empty() {
                        let fields = line.split_whitespace().take(5).collect::<Vec<_>>();
                        let device = fields
                            .get(3)
                            .and_then(|s| s.split_once(':'))
                            .ok_or_else(|| unavailable("process_inventory_incomplete"))?;
                        let major = u64::from_str_radix(device.0, 16)
                            .map_err(|_| unavailable("process_inventory_incomplete"))?;
                        let minor = u64::from_str_radix(device.1, 16)
                            .map_err(|_| unavailable("process_inventory_incomplete"))?;
                        let inode = fields
                            .get(4)
                            .and_then(|s| s.parse::<u64>().ok())
                            .ok_or_else(|| unavailable("process_inventory_incomplete"))?;
                        if mapped.contains(&(major, minor, inode)) {
                            return Ok(true);
                        }
                    }
                    if let Some(position) = line.find('/') {
                        let path = Path::new(&line[position..]);
                        if paths.iter().any(|p| path == p || path.starts_with(p)) {
                            return Ok(true);
                        }
                    }
                }
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                exits.confirm_exit(&root, pid, Some(start))?;
                continue;
            }
            Err(_) => return Err(unavailable("process_inventory_incomplete")),
        }
        exits.finish_inspection(&root, pid, start)?;
    }
    super::registration::check_time()?;
    Ok(false)
}
