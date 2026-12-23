//! Fresh Git and filesystem observations for exact checkout removal. All
//! deletion continues through HostBackend and the storage job's native locks.
use super::*;
use crate::database::OptionalExtension;
use crate::repository::{GIT_AUDIT_OUTPUT_LIMIT, PROCESS_OUTPUT_CAP};
use crate::storage::checkout_sources::SourceScope;
use crate::storage::db_error;
use crate::storage::lifecycle::{
    BoundCheckout, CheckoutBinding, CheckoutMember, IntegrationProof, LinkedCheckoutProof,
};
use devcoordinator2_api::project::cleanup::{CheckoutEffect, RetainedIgnored};

mod batch;
mod committed_sources;
mod interrupted_logs;
mod preserved_ignored;
mod retired_database_descriptor;
mod single;
mod terminal_current;

#[derive(Clone)]
struct GitState {
    branch: Option<String>,
    head: String,
    upstream: Option<String>,
    independent: bool,
    dirty: bool,
    untracked: u64,
    ignored: u64,
    ignored_names: Vec<u8>,
    retained: Option<RetainedIgnored>,
    stashes: u64,
    reflog_entries: u64,
    unpreserved_history: Vec<String>,
    refs: u64,
    unpublished: Vec<String>,
    remote_recoverable: bool,
    fingerprint: String,
    linked_proof: Option<LinkedCheckoutProof>,
    member: Option<CheckoutMember>,
    merge_commit: Option<String>,
    locked: bool,
    source_scope: SourceScope,
}

impl GitState {
    fn verify_aliases(&self, reviewed: Option<&CheckoutMember>) -> Result<(), ProtocolError> {
        if let Some(expected) = reviewed.and_then(|member| member.aliases.as_ref())
            && self
                .member
                .as_ref()
                .and_then(|member| member.aliases.as_ref())
                != Some(expected)
        {
            return Err(blocked("checkout_git_changed"));
        }
        Ok(())
    }

    fn verify(
        &self,
        fingerprint: &str,
        proof: Option<&LinkedCheckoutProof>,
        allow_peer_changes: bool,
    ) -> Result<(), ProtocolError> {
        // Independent clones, ordinary batch observations and plans issued
        // before scoped proofs were introduced retain their exact comparison.
        let Some(expected) = proof else {
            return if self.fingerprint == fingerprint {
                Ok(())
            } else {
                Err(blocked("checkout_git_changed"))
            };
        };
        let actual = self
            .linked_proof
            .as_ref()
            .ok_or_else(|| blocked("checkout_git_membership_changed"))?;
        // An older plan or a different caller cannot opt into a narrower
        // comparison. Never fall back to a weaker check if a scope was lost.
        let membership = match &expected.target_membership {
            Some(scope) if allow_peer_changes => (scope, actual.target_membership.as_ref()),
            _ => (&expected.membership, Some(&actual.membership)),
        };
        for (old, new, code) in [
            (&expected.head, &actual.head, "checkout_git_head_changed"),
            (&expected.index, &actual.index, "checkout_git_index_changed"),
            (
                &expected.status,
                &actual.status,
                "checkout_git_status_changed",
            ),
            (
                &expected.history,
                &actual.history,
                "checkout_git_history_changed",
            ),
            (
                &expected.preservation,
                &actual.preservation,
                "checkout_git_preservation_changed",
            ),
        ] {
            if old != new {
                return Err(blocked(code));
            }
        }
        if Some(membership.0) != membership.1 {
            return Err(blocked("checkout_git_membership_changed"));
        }
        Ok(())
    }
}

/// Cached responses are private observation state and never leave the review.
type GitProbeKey = (PathBuf, Vec<String>, bool);
type GitProbeResult = Result<(Vec<u8>, Vec<u8>), (devcoordinator2_api::ErrorCode, String, String)>;
/// Maximum fresh work within one checkout-review permit. An individual Git
/// command retains its existing process timeout. Check the deadline between
/// commands so one expensive command yields before the next one starts.
#[derive(Clone, Copy)]
pub struct CheckoutReviewBudget {
    pub entries: usize,
    pub bytes: usize,
    pub elapsed: Duration,
    pub git_operations: usize,
}

impl Default for CheckoutReviewBudget {
    fn default() -> Self {
        Self {
            entries: 8192,
            bytes: 64 * 1024 * 1024,
            elapsed: Duration::from_millis(250),
            git_operations: 32,
        }
    }
}

#[derive(Default)]
struct GitProbe {
    results: std::collections::BTreeMap<GitProbeKey, GitProbeResult>,
    integration_tip_missing: bool,
    source_proofs: committed_sources::Proofs,
    files: std::collections::BTreeMap<PathBuf, fs::CheckoutIndexCursor>,
    file_results: std::collections::BTreeMap<PathBuf, Option<String>>,
    slice: GitSlice,
}

struct GitSlice {
    budget: CheckoutReviewBudget,
    deadline: std::time::Instant,
    operations: usize,
    bytes: usize,
}

impl Default for GitSlice {
    fn default() -> Self {
        Self::new(CheckoutReviewBudget::default())
    }
}

impl GitSlice {
    fn new(budget: CheckoutReviewBudget) -> Self {
        Self {
            deadline: std::time::Instant::now() + budget.elapsed,
            budget,
            operations: 0,
            bytes: 0,
        }
    }

    fn take_operation(&mut self) -> Result<(), ProtocolError> {
        if self.operations >= self.budget.git_operations
            || self.bytes >= self.budget.bytes
            || (self.operations > 0 && std::time::Instant::now() >= self.deadline)
        {
            return Err(blocked(GIT_PENDING));
        }
        self.operations += 1;
        Ok(())
    }
}
const GIT_PENDING: &str = "checkout_git_observation_pending";
impl GitProbe {
    fn read(
        &mut self,
        path: &Path,
        args: &[&str],
        context: &Context,
        worktrees: bool,
    ) -> Result<(Vec<u8>, Vec<u8>), ProtocolError> {
        let key = (
            path.to_path_buf(),
            args.iter().map(|s| (*s).to_owned()).collect(),
            worktrees,
        );
        if let Some(result) = self.results.get(&key) {
            return match result {
                Ok(bytes) => Ok(bytes.clone()),
                Err((code, message, detail)) => {
                    Err(ProtocolError::new(*code, message.clone()).with_detail(detail.clone()))
                }
            };
        }
        self.slice.take_operation()?;
        // Only complete inventories scale with repository contents. Identity
        // and ancestry probes retain the generic bound, with overflow rejected.
        let limit = if worktrees {
            WORKTREE_LIST_OUTPUT_LIMIT
        } else if matches!(
            args,
            INDEX_FLAGS
                | ["ls-files", "--stage", "-z"]
                | [
                    "--no-replace-objects",
                    "ls-tree",
                    "-r",
                    "-z",
                    "--full-tree",
                    _
                ]
                | ["status", "--porcelain=v1", "-z", "--untracked-files=all"]
                | [
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z"
                ]
                | [
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)"
                        | "--format=%(refname)%00%(objectname)%00%(symref)",
                    "refs/"
                ]
                | ["stash", "list", "--format=%H"]
                | ["reflog", "show", "--all", "--format=%H%x00%gD%x00%gs"]
                | ["reflog", "show", "--format=%H%x00%gD%x00%gs", "HEAD"]
                | [
                    "fsck",
                    "--full",
                    "--unreachable",
                    "--no-reflogs",
                    "--no-dangling",
                    "--no-progress"
                ]
                | ["ls-remote", "--heads", "--tags", "--", "origin"]
        ) {
            GIT_AUDIT_OUTPUT_LIMIT
        } else {
            PROCESS_OUTPUT_CAP
        };
        let result = git_bytes_with_stderr_limit(path, args, context, Some(limit));
        self.results.insert(
            key,
            match &result {
                Ok(bytes) => Ok(bytes.clone()),
                Err(error) => Err((error.code, error.message.clone(), error.detail.clone())),
            },
        );
        result
    }
    fn bytes(
        &mut self,
        path: &Path,
        args: &[&str],
        context: &Context,
    ) -> Result<Vec<u8>, ProtocolError> {
        self.read(path, args, context, false).map(|(out, _)| out)
    }
    fn optional(
        &mut self,
        path: &Path,
        args: &[&str],
        context: &Context,
    ) -> Result<Option<Vec<u8>>, ProtocolError> {
        match self.bytes(path, args, context) {
            Err(error) if error.message == GIT_PENDING => Err(error),
            result => Ok(result.ok()),
        }
    }
    fn string(
        &mut self,
        path: &Path,
        args: &[&str],
        context: &Context,
    ) -> Result<String, ProtocolError> {
        String::from_utf8(self.bytes(path, args, context)?)
            .map(|value| value.trim().to_owned())
            .map_err(|_| blocked("checkout_git_unverified"))
    }
    fn observed(
        &mut self,
        path: &Path,
        args: &[&str],
        context: &Context,
        incomplete: &str,
    ) -> Result<Vec<u8>, ProtocolError> {
        let (stdout, stderr) = self.read(path, args, context, false)?;
        if !stderr.is_empty() {
            return Err(blocked(incomplete));
        }
        Ok(stdout)
    }
    fn index(&mut self, path: &Path) -> Result<Option<String>, ProtocolError> {
        self.file_fingerprint(path, false)
    }
    fn reflog(&mut self, path: &Path) -> Result<Option<String>, ProtocolError> {
        self.file_fingerprint(path, true)
    }
    fn file_fingerprint(
        &mut self,
        path: &Path,
        reflog: bool,
    ) -> Result<Option<String>, ProtocolError> {
        if let Some(result) = self.file_results.get(path) {
            return Ok(result.clone());
        }
        self.slice.take_operation()?;
        if let std::collections::btree_map::Entry::Vacant(entry) = self.files.entry(path.to_owned())
        {
            entry.insert(if reflog {
                fs::CheckoutIndexCursor::new_reflog(path)?
            } else {
                fs::CheckoutIndexCursor::new(path)?
            });
        }
        let cursor = self
            .files
            .get_mut(path)
            .expect("private Git file cursor initialized");
        let before = cursor.bytes_hashed();
        let result = cursor.step(
            self.slice.budget.bytes.saturating_sub(self.slice.bytes),
            self.slice
                .deadline
                .saturating_duration_since(std::time::Instant::now())
                .max(Duration::from_millis(1)),
        )?;
        self.slice.bytes += cursor.bytes_hashed().saturating_sub(before) as usize;
        match result {
            Some(result) => {
                self.file_results.insert(path.to_owned(), result.clone());
                Ok(result)
            }
            None => Err(blocked(GIT_PENDING)),
        }
    }
    fn bytes_hashed(&self) -> u64 {
        self.files.values().fold(0u64, |total, file| {
            total.saturating_add(file.bytes_hashed())
        })
    }
    fn step(
        &mut self,
        binding: &CheckoutBinding,
        integration: Option<&IntegrationProof>,
        context: &Context,
        budget: CheckoutReviewBudget,
    ) -> Result<Option<GitState>, ProtocolError> {
        self.slice = GitSlice::new(budget);
        match git_state_probed(binding, integration, context, self) {
            Err(error) if error.message == GIT_PENDING => Ok(None),
            result => result.map(Some),
        }
    }
}

/// Ephemeral handles and digest state are deliberately not restored after a
/// daemon restart. A recovered durable review starts observation again and
/// cannot publish a partial proof acquired before the interruption.
#[derive(Default)]
pub struct CheckoutObservationCursor {
    git_before: GitProbe,
    before: Option<GitState>,
    snapshot: Option<fs::CheckoutSnapshotCursor>,
    content: Option<fs::CheckoutSnapshot>,
    manual_losses: BTreeSet<&'static str>,
    retained: Option<RetainedIgnored>,
    rechecking: bool,
    git_after: GitProbe,
    pub(crate) entries_hashed: u64,
    pub(crate) bytes_hashed: u64,
}
impl CheckoutObservationCursor {
    pub(crate) fn content_ready(&self) -> bool {
        self.content.is_some()
    }

    /// A retry must compare against the original Git and content proof.
    /// Discard only the final Git cache. The walk checks the same names,
    /// identities and timestamps again without rehashing source bytes.
    pub(crate) fn retry_verification(&mut self) {
        let walk = self.snapshot.as_ref().expect("completed checkout walk");
        self.content = None;
        self.git_after = GitProbe::default();
        self.bytes_hashed = self
            .git_before
            .bytes_hashed()
            .saturating_add(walk.progress().1);
        self.rechecking = true;
    }

    pub(crate) fn phase(&self) -> &'static str {
        if self.before.is_none() {
            "git_history"
        } else if self.content.is_none() {
            "contents"
        } else {
            "git_recheck"
        }
    }

    pub(crate) fn git_commands(&self) -> u64 {
        // A replay of an already cached observation consumes no Git command.
        [&self.git_before, &self.git_after]
            .into_iter()
            .map(|probe| (probe.results.len() + probe.source_proofs.len()) as u64)
            .sum()
    }
}

impl HostBackend {
    pub(super) fn observe_checkout_target(
        &self,
        binding: &CheckoutBinding,
        integration: Option<IntegrationProof>,
        context: &Context,
    ) -> Result<(Record, BoundCheckout), ProtocolError> {
        let mut cursor = CheckoutObservationCursor::default();
        loop {
            if let Some(result) = self.observe_checkout_target_step(
                binding,
                integration.clone(),
                context,
                &mut cursor,
                CheckoutReviewBudget::default(),
            )? {
                return Ok(result);
            }
        }
    }

    pub(super) fn observe_checkout_target_step(
        &self,
        binding: &CheckoutBinding,
        integration: Option<IntegrationProof>,
        context: &Context,
        cursor: &mut CheckoutObservationCursor,
        budget: CheckoutReviewBudget,
    ) -> Result<Option<(Record, BoundCheckout)>, ProtocolError> {
        validate_path(&binding.path, &self.config, false, &self.database)?;
        self.checkout_binding_current(binding)?;
        if cursor.before.is_none() {
            cursor.before =
                cursor
                    .git_before
                    .step(binding, integration.as_ref(), context, budget)?;
            cursor.bytes_hashed = cursor.git_before.bytes_hashed();
            return Ok(None);
        }
        if cursor.content.is_none() {
            if cursor.snapshot.is_none() {
                let mut scope = cursor
                    .before
                    .as_ref()
                    .expect("checkout git observed")
                    .source_scope
                    .clone();
                self.include_terminal_current(&mut scope, binding, context)?;
                self.include_reviewed_checkout_data(&mut scope, binding, context, true)?;
                if binding.retained_ignored_copy.is_some() {
                    let before = cursor.before.as_ref().expect("checkout Git observed");
                    cursor.retained =
                        self.retained_ignored(binding, context, &before.ignored_names, &mut scope);
                }
                cursor.manual_losses = scope.manual_losses.clone();
                cursor.snapshot = Some(fs::CheckoutSnapshotCursor::with_sources(
                    &binding.path,
                    scope,
                )?);
            }
            let walk = cursor
                .snapshot
                .as_mut()
                .expect("checkout snapshot initialized");
            // Reopen the tree only after validating its path and binding on
            // this turn, and keep the usual maintenance budget for every pass.
            if cursor.rechecking {
                walk.recheck_metadata()?;
            }
            cursor.content = walk.step(budget.entries, budget.bytes, budget.elapsed)?;
            let (entries, bytes, _) = walk.progress();
            cursor.entries_hashed = entries;
            cursor.bytes_hashed = cursor.git_before.bytes_hashed().saturating_add(bytes);
            return Ok(None);
        }
        let state = cursor
            .git_after
            .step(binding, integration.as_ref(), context, budget)?;
        cursor.bytes_hashed = cursor
            .git_before
            .bytes_hashed()
            .saturating_add(cursor.snapshot.as_ref().map_or(0, |walk| walk.progress().1))
            .saturating_add(cursor.git_after.bytes_hashed());
        let Some(mut state) = state else {
            return Ok(None);
        };
        let before = cursor.before.as_ref().expect("checkout git observed");
        state.verify_aliases(before.member.as_ref())?;
        if let Some(expected) = before
            .member
            .as_ref()
            .and_then(|member| member.batch.as_ref())
        {
            // Reuse the current slice and its command cache. If ancestry
            // needs another permit the original content proof stays intact.
            let member = state
                .member
                .as_mut()
                .ok_or_else(|| blocked("checkout_git_changed"))?;
            match batch::verify(
                expected,
                member.batch.as_ref(),
                &binding.path,
                context,
                Some(&mut cursor.git_after),
            ) {
                Err(error) if error.message == GIT_PENDING => return Ok(None),
                result => result?,
            }
            member.advanced_during_review = before.fingerprint != state.fingerprint;
        } else {
            state.verify(
                &before.fingerprint,
                before.linked_proof.as_ref(),
                context.checkout_peer_advances,
            )?;
            if let (Some(old), Some(new)) = (&before.linked_proof, &mut state.linked_proof) {
                new.roster_changed_during_review = old.membership != new.membership;
                if old.target_membership.is_none() {
                    new.target_membership = None;
                }
            }
        }
        // A recovery copy is outside the tree covered by the metadata pass.
        if cursor.rechecking
            && let Some(expected) = &cursor.retained
            && self
                .retained_ignored(
                    binding,
                    context,
                    &state.ignored_names,
                    &mut SourceScope::default(),
                )
                .as_ref()
                != Some(expected)
        {
            return Err(blocked("checkout_retained_copy_changed"));
        }
        // Keep the proof intact through every fallible step, including
        // reconciliation and progress writes by the calling service.
        state
            .source_scope
            .manual_losses
            .clone_from(&cursor.manual_losses);
        state.retained.clone_from(&cursor.retained);
        let snapshot = cursor.content.as_ref().expect("checkout content observed");
        let identity = fs::identity(&binding.path)?;
        if identity != (snapshot.measurement.device, snapshot.measurement.inode) {
            return Err(blocked("identity_changed"));
        }
        self.checkout_binding_current(binding)?;
        let result =
            self.checkout_record(binding, integration, context, state, snapshot, identity)?;
        Ok(Some(result))
    }

    fn checkout_record(
        &self,
        binding: &CheckoutBinding,
        integration: Option<IntegrationProof>,
        context: &Context,
        state: GitState,
        snapshot: &fs::CheckoutSnapshot,
        identity: (u64, u64),
    ) -> Result<(Record, BoundCheckout), ProtocolError> {
        let mut record = self.candidate(
            api::Kind::Worktree,
            api::Effect::SourceWorktree,
            binding
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Locator::Directory {
                path: binding.path.clone(),
                device: identity.0,
                inode: identity.1,
                root: binding.path.clone(),
                git_root: Some(binding.canonical_path.clone()),
            },
            context,
        )?;
        record.resource_key = format!("fs:{}:{}", identity.0, identity.1);
        record.artifact.filesystem_id = Some(format!("fs-{}", identity.0));
        record.artifact.allocated_bytes = Some(snapshot.measurement.bytes);
        record.last_activity_signature = format!(
            "{}:{}:{}",
            snapshot.measurement.newest_modified_ns,
            snapshot.measurement.bytes,
            snapshot.measurement.entries
        );
        record.private_aliases.push(binding.path.clone());
        record.artifact.ownership = "recognized".into();
        if let Err(error) = self.validate_mount_consumers(&record, context, &[]) {
            record.blockers.push(error.message);
        }
        record.artifact.repository_id = Some(binding.physical_repository_id.clone());
        record.artifact.repository_name = context
            .repositories
            .iter()
            .find(|repository| repository.id == binding.physical_repository_id)
            .map(|repository| repository.name.clone());
        record.blockers.retain(|blocker| {
            !matches!(
                blocker.as_str(),
                "dirty_worktree"
                    | "unique_worktree_commits"
                    | "git_baseline_unverified"
                    | "unreviewed_ignored_files"
                    | "canonical_checkout"
            )
        });
        record.ancestor_keys = binding
            .path
            .ancestors()
            .skip(1)
            .filter_map(|ancestor| {
                fs::identity(ancestor)
                    .ok()
                    .map(|(device, inode)| format!("fs:{device}:{inode}"))
            })
            .collect();
        let active_uses = checkout_uses(&binding.path, &record, context)?;
        let mut protections = Vec::new();
        if let Some(role) = &binding.protected_role {
            protections.push(format!("protected_{role}_checkout"));
        }
        if binding.path == binding.primary_path
            || binding.path == crate::repository::canonical_source_root()
        {
            protections.push("canonical_checkout".into());
        }
        if snapshot.protected {
            protections.push("protected_source_or_credentials".into());
        }
        if state.locked {
            protections.push("locked_worktree".into());
        }
        if context.protected_resources.contains(&record.resource_key)
            || context.protected_ancestors.contains(&record.resource_key)
            || record
                .ancestor_keys
                .iter()
                .any(|key| context.protected_resources.contains(key))
        {
            protections.push("protected_shared_data".into());
        }
        let mut losses = state
            .source_scope
            .manual_losses
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        if state.dirty {
            losses.push("uncommitted_changes".into());
        }
        if state.untracked > 0 {
            losses.push("untracked_files".into());
        }
        let ignored_files = state.ignored + snapshot.opaque_log_files;
        let retained = state
            .retained
            .filter(|p| p.files == ignored_files && !snapshot.protected);
        if binding.retained_ignored_copy.is_some() && retained.is_none() {
            protections.push("checkout_retained_copy_unverified".into());
        }
        if ignored_files > 0 && retained.is_none() {
            losses.push("ignored_files".into());
        }
        if !state.remote_recoverable {
            losses.push("remote_recoverability_unverified".into());
        }
        if !state.unpreserved_history.is_empty() {
            losses.push("unpreserved_local_history".into());
        }
        if state.independent
            && state.stashes > 0
            && state
                .unpublished
                .iter()
                .any(|name| name.starts_with("stash@"))
        {
            losses.push("unpublished_stash_entries".into());
        }
        if state.independent && !state.unpublished.is_empty() {
            losses.push("unpublished_local_refs".into());
        }
        let mut blockers = active_uses
            .iter()
            .chain(&protections)
            .cloned()
            .collect::<Vec<_>>();
        if snapshot.nested_git {
            blockers.push("nested_repository".into());
        }
        blockers.extend(
            record
                .blockers
                .iter()
                .filter(|blocker| blocker.as_str() != "disposal_not_authorized")
                .cloned(),
        );
        blockers.sort();
        blockers.dedup();
        let observed = CheckoutEffect {
            worktree_id: binding.worktree_id.clone(),
            repository_id: binding.repository_id.clone(),
            revision: binding.revision,
            path: String::new(),
            path_is_absolute: false,
            branch_name: state.branch,
            head: Some(state.head),
            upstream: state.upstream,
            independent_clone: state.independent,
            dirty: state.dirty,
            untracked_files: state.untracked,
            ignored_files,
            retained_ignored: retained,
            stash_entries: state.stashes,
            reflog_entries: state.reflog_entries,
            unpreserved_git_history: state.unpreserved_history,
            local_refs: state.refs,
            unpublished_refs: state.unpublished,
            nested_repositories: snapshot.nested_git,
            remote_recoverable: state.remote_recoverable,
            integration_merge_commit: state.merge_commit,
            active_uses,
            protections,
            possible_data_loss: losses,
            blockers,
            estimated_reclaimable_bytes: record.artifact.allocated_bytes,
            content_fingerprint: snapshot.fingerprint.clone(),
            artifacts: Vec::new(),
            retained_external_artifacts: 0,
            retained_external_bytes: Some(0),
            task_stays_open: binding.task_id.is_some()
                || !matches!(
                    binding.lifecycle.as_str(),
                    "merged" | "abandoned" | "retired"
                ),
        };
        let target = BoundCheckout {
            outputs: Vec::new(),
            common_allocation: if state.independent && binding.path == binding.canonical_path {
                fs::identity(&binding.path.join(".git"))
                    .ok()
                    .map(|(dev, ino)| format!("shared-git-{dev:x}-{ino:x}"))
            } else {
                None
            },
            binding: binding.clone(),
            artifact_id: record.artifact.artifact_id.clone(),
            device: identity.0,
            inode: identity.1,
            independent: state.independent,
            observed,
            git_fingerprint: state.fingerprint,
            linked_proof: state.linked_proof,
            member: state.member,
            integration,
            expires_at_ms: context.now_ms + super::super::SAFETY_FRESH_MS,
            data_loss_approved: false,
        };
        Ok((record, target))
    }

    pub(super) fn validate_checkout_target(
        &self,
        record: &Record,
        target: &BoundCheckout,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        self.validate_checkout_source_scope(record, target, context)
            .map(|_| ())
    }

    fn validate_checkout_source_scope(
        &self,
        record: &Record,
        target: &BoundCheckout,
        context: &Context,
    ) -> Result<SourceScope, ProtocolError> {
        let binding = &target.binding;
        if context.now_ms > target.expires_at_ms {
            return Err(blocked("plan_expired"));
        }
        if !target.observed.blockers.is_empty() {
            return Err(blocked("checkout_has_protected_or_active_uses"));
        }
        if binding.path == binding.primary_path
            || binding.path == crate::repository::canonical_source_root()
            || binding.protected_role.is_some()
        {
            return Err(blocked("canonical_checkout"));
        }
        self.checkout_binding_current(binding)?;
        if !matches!(crate::test_logs::active_run_id(&binding.path), Ok(None)) {
            return Err(blocked("checkout_active_use"));
        }
        self.database
            .read(|connection| target.require_inventory(connection))
            .map_err(db_error)?;
        if fs::identity(&binding.path)? != (target.device, target.inode) {
            return Err(blocked("identity_changed"));
        }
        if let Some(key) = &target.common_allocation {
            let (dev, ino) = fs::identity(&binding.path.join(".git"))?;
            if key != &format!("shared-git-{dev:x}-{ino:x}") {
                return Err(blocked("identity_changed"));
            }
        }
        let mut state = git_state(target, context)?;
        self.include_terminal_current(&mut state.source_scope, binding, context)?;
        self.include_reviewed_checkout_data(&mut state.source_scope, binding, context, false)?;
        if binding.retained_ignored_copy.is_some() {
            let fresh = self.retained_ignored(
                binding,
                context,
                &state.ignored_names,
                &mut state.source_scope,
            );
            if fresh.is_none() || fresh != target.observed.retained_ignored {
                return Err(blocked("checkout_retained_copy_changed"));
            }
        }
        if state.source_scope.manual_losses.iter().any(|name| {
            !target
                .observed
                .possible_data_loss
                .iter()
                .any(|item| item == name)
        }) {
            return Err(blocked("checkout_contents_changed"));
        }
        if state.independent != target.independent {
            return Err(blocked("checkout_git_changed"));
        }
        state.verify_aliases(target.member.as_ref())?;
        if context.checkout_peer_advances
            && let Some(expected) = target
                .member
                .as_ref()
                .and_then(|member| member.batch.as_ref())
        {
            batch::verify(
                expected,
                state
                    .member
                    .as_ref()
                    .and_then(|member| member.batch.as_ref()),
                &binding.path,
                context,
                None,
            )?;
        } else {
            state.verify(
                &target.git_fingerprint,
                target.linked_proof.as_ref(),
                context.checkout_peer_advances,
            )?;
        }
        let snapshot =
            fs::checkout_snapshot_with_sources(&binding.path, state.source_scope.clone())?;
        if snapshot.fingerprint != target.observed.content_fingerprint {
            return Err(blocked("checkout_contents_changed"));
        }
        if snapshot.protected {
            return Err(blocked("protected_source_or_credentials"));
        }
        if snapshot.nested_git {
            return Err(blocked("nested_repository"));
        }
        if !checkout_uses(&binding.path, record, context)?.is_empty() {
            return Err(blocked("checkout_active_use"));
        }
        // A long source walk can outlast the first check. Require the exact
        // same independent files again before allowing any filesystem effect.
        if let Some(expected) = &target.observed.retained_ignored {
            let mut proof = SourceScope::default();
            if self
                .retained_ignored(binding, context, &state.ignored_names, &mut proof)
                .as_ref()
                != Some(expected)
            {
                return Err(blocked("checkout_retained_copy_changed"));
            }
        }
        if !target.observed.possible_data_loss.is_empty() && !target.data_loss_approved {
            return Err(blocked("exact_data_loss_approval_required"));
        }
        Ok(state.source_scope)
    }

    pub(super) fn remove_checkout_target(
        &self,
        record: &Record,
        target: &BoundCheckout,
        context: &Context,
        job_id: &str,
        attempted: &mut bool,
    ) -> Result<(), ProtocolError> {
        let started = context
            .checkout_sampled_at
            .ok_or_else(|| blocked("plan_expired"))?;
        #[cfg(test)]
        checkout_step(target, CheckoutStep::FinalCheck);
        let sources = self.validate_checkout_source_scope(record, target, context)?;
        let running = self
            .database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT state='running' FROM storage_jobs WHERE job_id=$1",
                        [job_id],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(crate::database::DatabaseError::from)
            })
            .map_err(db_error)?;
        if !running {
            return Err(blocked("cleanup_cancelled"));
        }
        if context
            .now_ms
            .saturating_add(started.elapsed().as_millis() as u64)
            > target.expires_at_ms
        {
            return Err(blocked("plan_expired"));
        }
        // The existing nofollow, inode-bound storage deletion engine removes
        // files. Git then removes only the exact worktree registration. Using
        // Git alone for file deletion would lose the path-replacement guard.
        fs::remove_checkout_tree(
            &target.binding.path,
            (target.device, target.inode),
            &sources,
            attempted,
        )?;
        #[cfg(test)]
        checkout_step(target, CheckoutStep::FilesRemoved);
        if !target.independent {
            let path = target
                .binding
                .path
                .to_str()
                .ok_or_else(|| blocked("non_utf8_path"))?;
            git_bytes(
                &target.binding.canonical_path,
                &["worktree", "remove", "--", path],
                context,
            )
            .map_err(|_| unavailable("worktree_removal_failed"))?;
        }
        if !self.checkout_absent(target, context)? {
            return Err(blocked("checkout_removal_unverified"));
        }
        Ok(())
    }

    fn checkout_binding_current(&self, binding: &CheckoutBinding) -> Result<(), ProtocolError> {
        let binding = binding.clone();
        let repository_id = binding.physical_repository_id.clone();
        let relocating=self.database.read(move|connection| {
            Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_relocations WHERE repository_id=$1 AND state IN ('prepared','verified'))",[repository_id],|row|row.get::<_,bool>(0))?)
        }).map_err(db_error)?;
        if relocating {
            return Err(blocked("checkout_relocation_pending"));
        }
        let current=self.database.read(move |connection| {
            Ok(connection.query_row("SELECT c.absolute_path,c.physical_repository_id,c.revision,c.protected_role,r.root_path,p.absolute_path,COALESCE((c.record_json->'protection_reasons') @> jsonb_build_array($3::text),false) FROM project_checkouts c JOIN repositories r ON r.repository_id=c.physical_repository_id JOIN project_sources s ON s.project_id=c.project_id AND s.repository_id=c.repository_id LEFT JOIN project_checkouts p ON p.project_id=s.project_id AND p.worktree_id=s.primary_checkout_id WHERE c.project_id=$1 AND c.worktree_id=$2",crate::database::params![binding.project_id,binding.worktree_id,crate::project::INCOMPLETE_INVENTORY],|row|Ok((PathBuf::from(row.get::<_,String>(0)?),row.get::<_,String>(1)?,row.get::<_,u64>(2)?,row.get::<_,Option<String>>(3)?,PathBuf::from(row.get::<_,String>(4)?),row.get::<_,Option<String>>(5)?.map(PathBuf::from),row.get::<_,bool>(6)?))).optional()?)
        }).map_err(db_error)?;
        let Some((path, physical, revision, protected, canonical, primary, incomplete)) = current
        else {
            return Err(blocked("checkout_membership_changed"));
        };
        if incomplete {
            return Err(blocked(crate::project::INCOMPLETE_INVENTORY));
        }
        if path != binding.path
            || physical != binding.physical_repository_id
            || revision != binding.revision
            || protected != binding.protected_role
            || canonical != binding.canonical_path
            || primary.is_some_and(|primary| primary != binding.primary_path)
        {
            return Err(blocked("checkout_membership_changed"));
        }
        Ok(())
    }

    pub(super) fn checkout_absent(
        &self,
        target: &BoundCheckout,
        context: &Context,
    ) -> Result<bool, ProtocolError> {
        Ok(self
            .absent_checkouts(&[target], context)?
            .contains(&target.artifact_id))
    }

    pub(super) fn resume_checkout_target(
        &self,
        target: &BoundCheckout,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        if !fs::absent(&target.binding.path)? {
            return Err(blocked("checkout_partial_removal_requires_replan"));
        }
        if target.independent {
            return Ok(());
        }
        if self.checkout_absent(target, context)? {
            return Ok(());
        }
        // Git accepts a missing exact worktree and removes its own registration;
        // prune is deliberately avoided because it acts on unrelated worktrees.
        git_bytes(
            &target.binding.canonical_path,
            &[
                "worktree",
                "remove",
                "--",
                target
                    .binding
                    .path
                    .to_str()
                    .ok_or_else(|| blocked("non_utf8_path"))?,
            ],
            context,
        )?;
        if !self.checkout_absent(target, context)? {
            return Err(blocked("checkout_git_registration_remains"));
        }
        Ok(())
    }
}

fn checkout_uses(
    path: &Path,
    record: &Record,
    context: &Context,
) -> Result<Vec<String>, ProtocolError> {
    let mut uses = Vec::new();
    if crate::deployment_state::retained::overlaps(&context.retained_process_data, path) {
        uses.push("retained_process_data".into());
    } else if context
        .current_paths
        .iter()
        .any(|current| current.starts_with(path) || path.starts_with(current))
    {
        uses.push("current_or_rollback_deployment".into());
    }
    if context
        .active_worktrees
        .iter()
        .any(|current| current.starts_with(path) || path.starts_with(current))
    {
        uses.push("active_test_or_worktree".into());
    }
    if context
        .leased_artifacts
        .contains(&record.artifact.artifact_id)
        || context.leased_resources.contains(&record.resource_key)
        || context.leased_ancestors.contains(&record.resource_key)
        || record
            .ancestor_keys
            .iter()
            .any(|key| context.leased_resources.contains(key))
    {
        uses.push("active_lease".into());
    }
    if processes_reference(&[path.into()])? {
        uses.push("active_process".into());
    }
    if fs::mount_targets()?
        .iter()
        .any(|mount| mount == path || mount.starts_with(path))
    {
        uses.push("mounted_path".into());
    }
    Ok(uses)
}

fn git_state(target: &BoundCheckout, context: &Context) -> Result<GitState, ProtocolError> {
    let mut probe = GitProbe::default();
    let mut resample = context.checkout_peer_advances
        && target.observed.integration_merge_commit.is_some()
        && target.member.as_ref().is_some_and(|m| m.batch.is_some());
    loop {
        if let Some(state) = probe.step(
            &target.binding,
            target.integration.as_ref(),
            context,
            CheckoutReviewBudget::default(),
        )? {
            #[cfg(test)]
            checkout_step(target, CheckoutStep::GitObserved);
            // A push can be advertised before a concurrent fetch installs
            // its objects. Discard that entire mixed observation once. No
            // fetch, new authority, changed comparison or extra lifetime.
            if resample && probe.integration_tip_missing && !state.dirty && !state.locked {
                resample = false;
                probe = GitProbe::default();
                continue;
            }
            return Ok(state);
        }
    }
}

struct ReviewedRoster {
    exact: Vec<u8>,
    member: CheckoutMember,
    batch: Option<batch::Roster>,
    single: Option<single::Roster>,
}

/// Bind each NUL-delimited Git worktree record, its observed directory
/// identity and the order of the records. At execution only a
/// committed removal in this same job may supply an absent record. Reinserting
/// its reviewed digest must reproduce the target's entire original roster.
fn reviewed_roster(
    binding: &CheckoutBinding,
    mut listing: &[u8],
    context: &Context,
) -> Result<ReviewedRoster, ProtocolError> {
    use std::os::unix::ffi::OsStrExt;
    let path = binding.path.as_path();
    let mut paths = BTreeSet::new();
    let mut rows = Vec::new();
    let mut selected = None;
    let mut batch = context
        .checkout_selection
        .contains(path)
        .then(|| batch::Roster::for_selection(context.checkout_selection.len()));
    let mut single = if batch.is_none() && context.checkout_peer_advances {
        Some(single::Roster::new(binding)?)
    } else {
        None
    };
    while !listing.is_empty() {
        let end = listing
            .windows(2)
            .position(|pair| pair == b"\0\0")
            .ok_or_else(|| blocked("worktree_membership_changed"))?
            + 2;
        let (row, rest) = listing.split_at(end);
        listing = rest;
        let name = row
            .split(|byte| *byte == 0)
            .next()
            .and_then(|field| field.strip_prefix(b"worktree "))
            .ok_or_else(|| blocked("worktree_membership_changed"))?;
        let member = Path::new(std::ffi::OsStr::from_bytes(name));
        if !member.is_absolute() || !paths.insert(member) {
            return Err(blocked("worktree_membership_changed"));
        }
        let identity = fs::identity(member).ok();
        // Another checked-out branch may advance during a long review.
        // Preserve the single-checkout proof and the original exact batch
        // comparison. The optional batch proof is collected separately.
        let digest = if context.checkout_selection.is_empty()
            && member != path
            && row
                .split(|b| *b == 0)
                .any(|field| field.starts_with(b"branch refs/heads/"))
        {
            let fields = row
                .split(|b| *b == 0)
                .filter(|field| !field.starts_with(b"HEAD "))
                .collect::<Vec<_>>();
            hash(json(&(fields, identity))?.as_bytes())
        } else {
            hash(json(&(row, identity))?.as_bytes())
        };
        if member == path {
            if identity.is_none() {
                return Err(blocked("identity_changed"));
            }
            selected = Some(CheckoutMember {
                position: rows.len(),
                digest: digest.clone(),
                aliases: None,
                batch: None,
                advanced_during_review: false,
            });
        }
        if let Some(batch) = &mut batch {
            batch.push(
                row,
                identity,
                !context.checkout_selection.contains(member),
                &digest,
            )?;
        }
        if let Some(scope) = &mut single {
            scope.push(binding, member, row, identity, &digest);
        }
        rows.push(digest);
    }
    let mut removed = std::collections::BTreeMap::new();
    for id in &context.checkout_removed {
        let target = context
            .checkout_removals
            .get(id)
            .ok_or_else(|| blocked("checkout_git_changed"))?;
        let proof = target
            .member
            .as_ref()
            .ok_or_else(|| blocked("checkout_git_changed"))?;
        if paths.contains(target.binding.path.as_path())
            || !fs::absent(&target.binding.path)?
            || removed.insert(proof.position, &proof.digest).is_some()
        {
            return Err(blocked("checkout_git_changed"));
        }
    }
    for (position, digest) in removed {
        if position > rows.len() {
            return Err(blocked("checkout_git_changed"));
        }
        rows.insert(position, digest.clone());
        if let Some(batch) = &mut batch {
            batch.rows.insert(position, digest.clone());
        }
    }
    let selected = selected.ok_or_else(|| blocked("worktree_membership_changed"))?;
    Ok(ReviewedRoster {
        exact: json(&rows)?.into_bytes(),
        member: selected,
        batch,
        single,
    })
}

fn git_state_probed(
    binding: &CheckoutBinding,
    integration: Option<&IntegrationProof>,
    context: &Context,
    probe: &mut GitProbe,
) -> Result<GitState, ProtocolError> {
    let path = &binding.path;
    if !std::fs::symlink_metadata(path.join(".git"))
        .is_ok_and(|metadata| !metadata.file_type().is_symlink())
    {
        return Err(blocked("checkout_git_identity_unverified"));
    }
    let head = probe.string(path, &["rev-parse", "--verify", "HEAD"], context)?;
    if !oid(&head) {
        return Err(blocked("checkout_head_unverified"));
    }
    let branch = probe.string(path, &["rev-parse", "--abbrev-ref", "HEAD"], context)?;
    let branch = (branch != "HEAD").then_some(branch);
    let upstream = probe.optional(
        path,
        &["rev-parse", "--symbolic-full-name", "@{upstream}"],
        context,
    )?;
    let upstream = upstream
        .map(|bytes| {
            String::from_utf8(bytes)
                .map(|text| text.trim().to_owned())
                .map_err(|_| blocked("checkout_git_unverified"))
        })
        .transpose()?;
    let common = probe.string(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        context,
    )?;
    let git_dir = probe.string(
        path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
        context,
    )?;
    let index = probe.string(
        path,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        context,
    )?;
    if !Path::new(&index).starts_with(&git_dir) {
        return Err(blocked("checkout_index_outside_git_directory"));
    }
    let index_fingerprint = probe.index(Path::new(&index))?;
    let staged = probe.observed(
        path,
        &["ls-files", "--stage", "-z"],
        context,
        "checkout_index_unverified",
    )?;
    let mut opaque_log_owner = None;
    let common_identity = fs::identity(Path::new(&common))?;
    let owner_identity = fs::identity(&binding.canonical_path)?;
    let independent = common == git_dir
        && std::fs::symlink_metadata(path.join(".git")).is_ok_and(|metadata| metadata.is_dir());
    let mut private_reflog_roots = Vec::new();
    let private_head_log = if independent {
        None
    } else {
        let log = Path::new(&git_dir).join("logs/HEAD");
        match std::fs::symlink_metadata(&log) {
            Ok(_) => {
                let digest = probe.reflog(&log)?;
                private_reflog_roots = probe
                    .files
                    .get(&log)
                    .map(fs::CheckoutIndexCursor::reflog_roots)
                    .unwrap_or_default();
                digest
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(blocked("checkout_reflogs_unverified")),
        }
    };
    let (membership, warnings) = probe.read(
        path,
        &["worktree", "list", "--porcelain", "-z"],
        context,
        true,
    )?;
    if !warnings.is_empty() {
        return Err(blocked("worktree_membership_changed"));
    }
    use std::os::unix::ffi::OsStrExt;
    let mut selected_member = false;
    let mut locked = false;
    let mut other_member_exists = false;
    // Pre-upgrade plans fingerprinted all other heads. Keep comparing that
    // exact list, but never trust a selected sibling for history survival.
    // Any newly unpreserved commit changes the reviewed fingerprint.
    let legacy_paths = context
        .checkout_removals
        .values()
        .filter(|target| target.member.is_none())
        .map(|target| target.binding.path.as_path())
        .collect::<BTreeSet<_>>();
    let mut legacy_sibling = false;
    let mut retained_path = path.as_path();
    let mut recovery_heads = Vec::new();
    let mut retained_worktree_heads = Vec::new();
    for field in membership.split(|byte| *byte == 0) {
        if let Some(member) = field.strip_prefix(b"worktree ") {
            selected_member = member == path.as_os_str().as_bytes();
            let member_path = Path::new(std::ffi::OsStr::from_bytes(member));
            retained_path = member_path;
            legacy_sibling = legacy_paths.contains(member_path);
            other_member_exists = !selected_member
                && !context.checkout_selection.contains(member_path)
                && fs::identity(member_path).is_ok();
        } else if let Some(head) = field.strip_prefix(b"HEAD ") {
            let head = std::str::from_utf8(head)
                .map_err(|_| blocked("checkout_worktree_history_unverified"))?;
            if !oid(head) {
                return Err(blocked("checkout_worktree_history_unverified"));
            }
            if other_member_exists {
                retained_worktree_heads.push(head.to_owned());
                if !legacy_sibling {
                    recovery_heads.push((retained_path.to_owned(), head.to_owned()));
                }
            }
        } else if selected_member && (field == b"locked" || field.starts_with(b"locked ")) {
            locked = true;
        }
    }
    if independent {
        if membership
            .split(|byte| *byte == 0)
            .filter(|field| field.starts_with(b"worktree "))
            .count()
            != 1
        {
            return Err(blocked("clone_has_linked_worktrees"));
        }
    } else {
        let canonical_common = probe.string(
            &binding.canonical_path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            context,
        )?;
        if canonical_common != common {
            return Err(blocked("worktree_membership_changed"));
        }
        use std::os::unix::ffi::OsStrExt;
        if !membership
            .split(|byte| *byte == 0)
            .any(|field| field.strip_prefix(b"worktree ") == Some(path.as_os_str().as_bytes()))
        {
            return Err(blocked("worktree_membership_changed"));
        }
    }
    // Keep the original raw comparison for pre-upgrade plans. New batches
    // can account for their own completed steps.
    let (linked_roster, mut single) = if !independent
        && context.checkout_selection.is_empty()
        && context.checkout_removals.len() <= 1
    {
        let roster = reviewed_roster(binding, &membership, context)?;
        (Some(roster.exact), roster.single)
    } else {
        (None, None)
    };
    let (membership, mut member, mut batch) =
        if !independent && context.checkout_selection.contains(path) {
            let roster = reviewed_roster(binding, &membership, context)?;
            (roster.exact, Some(roster.member), roster.batch)
        } else {
            (membership, None, None)
        };
    let status = probe.observed(
        path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        context,
        "checkout_status_unverified",
    )?;
    let dirty = !status.is_empty();
    let untracked = status
        .split(|byte| *byte == 0)
        .filter(|field| field.starts_with(b"?? "))
        .count() as u64;
    let (mut ignored, warning) = probe.read(
        path,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
        context,
        false,
    )?;
    let ignored_count = ignored
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .count() as u64;
    if !warning.is_empty() {
        const LOGS: &[u8] = b".devcoordinator/test/logs/";
        let within_logs = |path: &[u8]| path == &LOGS[..LOGS.len() - 1] || path.starts_with(LOGS);
        if warning != b"warning: could not open directory '.devcoordinator/test/logs/': Permission denied\n"
            || ignored.split(|b| *b == 0).any(within_logs)
            || staged.split(|b| *b == 0).any(|entry| {
                entry.iter().position(|b| *b == b'\t').is_some_and(|tab| within_logs(&entry[tab + 1..]))
            })
        {
            return Err(blocked("ignored_files_unverified"));
        }
        // An excluded directory cannot re-include children through a nested
        // ignore file. Git must confirm that the opaque directory is excluded.
        let excluded = probe.observed(
            path,
            &[
                "check-ignore",
                "--no-index",
                "--",
                ".devcoordinator/test/logs/",
            ],
            context,
            "ignored_files_unverified",
        )?;
        if excluded != b".devcoordinator/test/logs/\n" {
            return Err(blocked("ignored_files_unverified"));
        }
        opaque_log_owner = Some(
            context
                .repositories
                .iter()
                .find(|r| r.id == binding.physical_repository_id && r.execution_uid != 0)
                .ok_or_else(|| blocked("ignored_files_unverified"))?
                .execution_uid,
        );
        // Bind the need for the descriptor-based supplement across both Git
        // observations. A directory sentinel cannot be a reported file.
        ignored.extend_from_slice(LOGS);
        ignored.push(0);
    }
    let refs = probe.observed(
        path,
        &[
            "for-each-ref",
            if batch.is_some() || single.is_some() {
                "--format=%(refname)%00%(objectname)%00%(symref)"
            } else {
                "--format=%(refname)%00%(objectname)"
            },
            "refs/",
        ],
        context,
        "checkout_refs_unverified",
    )?;
    let refs = match batch
        .as_mut()
        .or_else(|| single.as_mut().map(|s| &mut s.refs))
    {
        Some(batch) => batch.bind_aliases(&refs)?,
        None => refs,
    };
    if let (Some(member), Some(batch)) = (&mut member, &batch) {
        member.aliases = Some(batch.alias_digest()?);
    }
    let mut local = Vec::new();
    for row in refs
        .split(|byte| *byte == b'\n')
        .filter(|row| !row.is_empty())
    {
        let mut fields = row.split(|byte| *byte == 0);
        let name = String::from_utf8(fields.next().unwrap_or_default().to_vec())
            .map_err(|_| blocked("checkout_refs_unverified"))?;
        let hash = String::from_utf8(fields.next().unwrap_or_default().to_vec())
            .map_err(|_| blocked("checkout_refs_unverified"))?;
        if !oid(&hash) || fields.next().is_some() {
            return Err(blocked("checkout_refs_unverified"));
        }
        local.push((name, hash));
    }
    let stash = probe.observed(
        path,
        &["stash", "list", "--format=%H"],
        context,
        "checkout_stashes_unverified",
    )?;
    let local_ref_count = local.len() as u64;
    let stash_heads =
        String::from_utf8(stash.clone()).map_err(|_| blocked("checkout_stashes_unverified"))?;
    let mut stashes = 0;
    for (index, hash) in stash_heads.lines().enumerate() {
        if !oid(hash) {
            return Err(blocked("checkout_stashes_unverified"));
        }
        local.push((format!("stash@{{{index}}}"), hash.into()));
        stashes += 1;
    }
    let reflog = probe.observed(
        path,
        if independent {
            &["reflog", "show", "--all", "--format=%H%x00%gD%x00%gs"]
        } else {
            &["reflog", "show", "--format=%H%x00%gD%x00%gs", "HEAD"]
        },
        context,
        "checkout_reflogs_unverified",
    )?;
    let mut reflog_heads = private_reflog_roots
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    let mut reflog_entries = 0u64;
    for row in reflog
        .split(|byte| *byte == b'\n')
        .filter(|row| !row.is_empty())
    {
        let fields = row.splitn(3, |byte| *byte == 0).collect::<Vec<_>>();
        if fields.len() != 3 {
            return Err(blocked("checkout_reflogs_unverified"));
        }
        let entry =
            std::str::from_utf8(fields[0]).map_err(|_| blocked("checkout_reflogs_unverified"))?;
        if !oid(entry) {
            return Err(blocked("checkout_reflogs_unverified"));
        }
        reflog_entries = reflog_entries.saturating_add(1);
        reflog_heads.insert(entry.to_owned());
    }
    // This runs only in the admitted maintenance lane, with the native Git
    // runner's hard time/output caps. Any incomplete/corrupt object inspection
    // fails review; it cannot be waived as uncertain remote recoverability.
    let unreachable = if independent {
        probe.observed(
            path,
            &[
                "fsck",
                "--full",
                "--unreachable",
                "--no-reflogs",
                "--no-dangling",
                "--no-progress",
            ],
            context,
            "checkout_objects_unverified",
        )?
    } else {
        Vec::new()
    };
    let remote_url = probe.optional(path, &["remote", "get-url", "--", "origin"], context)?;
    let remote = probe.optional(
        path,
        &["ls-remote", "--heads", "--tags", "--", "origin"],
        context,
    )?;
    let mut remote_heads = remote_ancestry_roots(remote.as_deref().unwrap_or_default())?;
    remote_heads.sort_unstable();
    remote_heads.dedup();
    let remote_roots = AncestryRoots::observe(probe, path, &remote_heads, context)?;
    let mut merge_commit = None;
    let mut integrated = false;
    if let (Some(proof), Some(url), Some(branch)) =
        (integration, remote_url.as_ref(), branch.as_ref())
        && proof.original_head == head
        && proof.branch_name == *branch
        && proof.remote_identity == hash(url)
    {
        let expected = format!("refs/heads/{}", proof.integration_branch);
        if let Some(bytes) = &remote {
            for line in String::from_utf8_lossy(bytes).lines() {
                let fields = line.split_whitespace().collect::<Vec<_>>();
                if fields.len() != 2 || fields[1] != expected {
                    continue;
                }
                let tip = fields[0];
                integrated = tip == proof.integration_head
                    || probe
                        .optional(
                            path,
                            &[
                                "--no-replace-objects",
                                "merge-base",
                                "--is-ancestor",
                                &proof.merge_commit,
                                tip,
                            ],
                            context,
                        )?
                        .is_some();
                probe.integration_tip_missing = !integrated
                    && remote_roots
                        .commits
                        .binary_search_by(|oid| oid.as_str().cmp(tip))
                        .is_err();
                break;
            }
        }
        if integrated {
            merge_commit = Some(proof.merge_commit.clone());
        }
    }
    let published = reachable(probe, path, &head, &remote_roots, context)?;
    let remote_recoverable = published || integrated;
    let mut unpublished = Vec::new();
    if independent {
        for (name, hash) in &local {
            let approved_original = integrated && hash == &head;
            if !approved_original && !reachable(probe, path, hash, &remote_roots, context)? {
                unpublished.push(name.clone());
            }
        }
    }
    if let Some(scope) = &single {
        // A disjoint attached branch may advance between worktree list and
        // for-each-ref. Only the current ref inventory supplies its recovery
        // root. Never count the stale tip as another retained copy.
        recovery_heads.retain(|(path, _)| !scope.attached.contains(path));
    }
    let mut preservation_roots = if independent {
        remote_heads.clone()
    } else {
        local
            .iter()
            .map(|(_, oid)| oid.clone())
            .chain(recovery_heads.into_iter().map(|(_, head)| head))
            .collect::<Vec<_>>()
    };
    if integrated {
        preservation_roots.push(head.clone());
    }
    preservation_roots.sort();
    preservation_roots.dedup();
    let preservation_roots = AncestryRoots::observe(probe, path, &preservation_roots, context)?;
    let mut unpreserved_history = std::collections::BTreeSet::new();
    for entry in reflog_heads {
        if !reachable(probe, path, &entry, &preservation_roots, context)? {
            unpreserved_history.insert(format!("commit:{entry}"));
        }
    }
    let mut unreachable_objects = std::collections::BTreeSet::new();
    for row in std::str::from_utf8(&unreachable)
        .map_err(|_| blocked("checkout_objects_unverified"))?
        .lines()
    {
        let fields = row.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 3
            || fields[0] != "unreachable"
            || !matches!(fields[1], "commit" | "tree" | "blob" | "tag")
            || !oid(fields[2])
        {
            return Err(blocked("checkout_objects_unverified"));
        }
        unreachable_objects.insert(format!("{}:{}", fields[1], fields[2]));
        if fields[1] != "commit"
            || !reachable(probe, path, fields[2], &preservation_roots, context)?
        {
            unpreserved_history.insert(format!("{}:{}", fields[1], fields[2]));
        }
    }
    let unpreserved_history = unpreserved_history.into_iter().collect::<Vec<_>>();
    let remote_recoverable = remote_recoverable
        && (!independent || unpublished.is_empty())
        && unpreserved_history.is_empty();
    let mut source_scope = committed_sources::observe(
        path,
        &head,
        &staged,
        published && remote_recoverable,
        context,
        probe,
    )?;
    let flags = probe.observed(path, INDEX_FLAGS, context, "checkout_index_unverified")?;
    if index_needs_review(&flags, Some(&source_scope)) {
        source_scope.manual_losses.insert("masked_tracked_files");
    }
    source_scope.opaque_log_owner = opaque_log_owner;
    let private_state = |roster: &[u8]| -> Result<LinkedCheckoutProof, ProtocolError> {
        // Preserve the selected local, tracking and remote refs exactly.
        // Every other tip still participates in the reachability checks
        // above. Losing the last recovery root changes the proof.
        let selected = branch.as_ref().map(|name| format!("refs/heads/{name}"));
        let selected_local = local
            .iter()
            .filter(|(name, _)| Some(name) == selected.as_ref() || Some(name) == upstream.as_ref())
            .collect::<Vec<_>>();
        let selected_remote = remote.as_deref().map(|listing| {
            listing
                .split(|b| *b == b'\n')
                .filter(|line| {
                    selected.as_ref().is_some_and(|name| {
                        line.split(|b| b.is_ascii_whitespace()).next_back() == Some(name.as_bytes())
                    })
                })
                .collect::<Vec<_>>()
        });
        Ok(LinkedCheckoutProof {
            head: hash(
                json(&(
                    &branch,
                    &head,
                    &upstream,
                    &selected_local,
                    &common,
                    common_identity,
                    owner_identity,
                    &git_dir,
                ))?
                .as_bytes(),
            ),
            index: hash(json(&(&index, &index_fingerprint, hash(&staged)))?.as_bytes()),
            status: hash(json(&(hash(&status), hash(&ignored)))?.as_bytes()),
            membership: hash(json(&(&roster, locked))?.as_bytes()),
            target_membership: None,
            roster_changed_during_review: false,
            history: hash(json(&(&private_head_log, hash(&reflog), hash(&stash)))?.as_bytes()),
            preservation: hash(
                json(&(
                    &remote_url,
                    selected_remote,
                    integrated,
                    &merge_commit,
                    remote_recoverable,
                    &unpreserved_history,
                ))?
                .as_bytes(),
            ),
        })
    };
    let mut linked_proof = linked_roster.as_deref().map(private_state).transpose()?;
    if let (Some(proof), Some(scope)) = (&mut linked_proof, single) {
        proof.target_membership = scope.digest(
            binding,
            &git_dir,
            &common,
            &head,
            branch.as_deref(),
            &local,
            &flags,
            probe,
        )?;
    }
    if let (Some(member), Some(batch)) = (&mut member, batch)
        && context.checkout_peer_advances
        && remote_recoverable
        && !dirty
        && !locked
    {
        member.batch = batch.proof(
            &local,
            remote.as_deref(),
            branch.as_deref(),
            upstream.as_deref(),
            |roster| {
                Ok(hash(
                    json(&(private_state(roster)?, published, hash(&flags)))?.as_bytes(),
                ))
            },
        )?;
    }
    let fingerprint = hash(
        json(&(
            branch.clone(),
            &head,
            &upstream,
            (&common, common_identity, owner_identity),
            &git_dir,
            (&index, &index_fingerprint, &staged, &private_head_log),
            &status,
            &ignored,
            (&refs, &membership, &retained_worktree_heads),
            (&stash, &reflog, &unreachable_objects, &unpreserved_history),
            &remote_url,
            &remote,
            integrated,
            locked,
        ))?
        .as_bytes(),
    );
    Ok(GitState {
        branch,
        head,
        upstream,
        independent,
        dirty,
        untracked,
        ignored: ignored_count,
        ignored_names: if binding.retained_ignored_copy.is_some() {
            ignored
        } else {
            Vec::new()
        },
        retained: None,
        stashes,
        reflog_entries,
        unpreserved_history,
        refs: local_ref_count,
        unpublished,
        remote_recoverable,
        fingerprint,
        linked_proof,
        member,
        merge_commit,
        locked,
        source_scope,
    })
}

struct AncestryRoots<'a> {
    advertised: &'a [String],
    commits: Vec<String>,
}

impl<'a> AncestryRoots<'a> {
    fn observe(
        probe: &mut GitProbe,
        path: &Path,
        advertised: &'a [String],
        context: &Context,
    ) -> Result<Self, ProtocolError> {
        // Filter absent objects once per observed root set, before testing
        // any private history. An advertised but unavailable tip supplies
        // no ancestry proof. Direct matches still cover non-commit refs.
        let mut commits = BTreeSet::new();
        for batch in advertised.chunks(256) {
            let mut args = vec!["rev-list", "--no-walk=unsorted", "--ignore-missing"];
            args.extend(batch.iter().map(String::as_str));
            args.push("--");
            let output = probe.observed(path, &args, context, "checkout_ancestry_unverified")?;
            for commit in std::str::from_utf8(&output)
                .map_err(|_| blocked("checkout_ancestry_unverified"))?
                .lines()
            {
                if !oid(commit) {
                    return Err(blocked("checkout_ancestry_unverified"));
                }
                commits.insert(commit.to_string());
            }
        }
        Ok(Self {
            advertised,
            commits: commits.into_iter().collect(),
        })
    }
}

fn reachable(
    probe: &mut GitProbe,
    path: &Path,
    hash: &str,
    roots: &AncestryRoots<'_>,
    context: &Context,
) -> Result<bool, ProtocolError> {
    const ROOTS_PER_PROBE: usize = 32;
    if roots
        .advertised
        .binary_search_by(|root| root.as_str().cmp(hash))
        .is_ok()
    {
        return Ok(true);
    }
    let commit = format!("{hash}^{{commit}}");
    // Keep each command short enough for one maintenance step. Excluding the
    // roots leaves no commits exactly when at least one contains this commit.
    for batch in roots.commits.chunks(ROOTS_PER_PROBE) {
        let mut args = vec!["rev-list", "--max-count=1", &commit, "--not"];
        args.extend(batch.iter().map(String::as_str));
        args.push("--");
        match probe.observed(path, &args, context, "checkout_ancestry_unverified") {
            Ok(output) if output.is_empty() => return Ok(true),
            Err(error) if error.message == GIT_PENDING => return Err(error),
            _ => {}
        }
    }
    Ok(false)
}

fn remote_ancestry_roots(bytes: &[u8]) -> Result<Vec<String>, ProtocolError> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next(), fields.next()) {
                (Some(hash), Some(name), None)
                    if oid(hash)
                        && (name.starts_with("refs/heads/") || name.starts_with("refs/tags/")) =>
                {
                    Ok(hash.to_owned())
                }
                _ => Err(blocked("remote_refs_unverified")),
            }
        })
        .collect()
}

#[test]
fn malformed_advertised_ancestry_roots_keep_the_review_unverified() {
    let good = "a".repeat(40);
    for invalid in ["f".repeat(39), "z".repeat(40)] {
        let listing = format!("{good}\trefs/heads/main\n{invalid}\trefs/tags/other\n");
        assert_eq!(
            remote_ancestry_roots(listing.as_bytes())
                .unwrap_err()
                .message,
            "remote_refs_unverified"
        );
    }
}

fn oid(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
