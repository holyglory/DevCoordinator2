//! Project checkout removal is a narrowly authorized use of the storage
//! cleanup engine. It shares jobs, locks, mutation intents and item receipts.
use super::model::Context;
use super::*;
use crate::deployment_state::retained;
use devcoordinator2_api::project::cleanup as checkout;
use serde::{Deserialize, Serialize};

mod outputs;
use outputs::{BoundOutput, OutputPlan};

pub(crate) const CHECKOUT_EFFECT: &str = "Remove the selected local checkout directories and their Git worktree registrations; retain project tasks and their recorded history, deployment data and remote branches.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckoutBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_ignored_copy: Option<String>,
    pub project_id: String,
    pub repository_id: String,
    pub physical_repository_id: String,
    pub worktree_id: String,
    pub revision: u64,
    pub path: std::path::PathBuf,
    pub canonical_path: std::path::PathBuf,
    pub primary_path: std::path::PathBuf,
    pub protected_role: Option<String>,
    pub lifecycle: String,
    pub branch_name: Option<String>,
    pub task_id: Option<String>,
}

pub(crate) fn valid_copy_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IntegrationProof {
    pub branch_name: String,
    pub original_head: String,
    pub merge_commit: String,
    pub integration_branch: String,
    pub integration_head: String,
    pub remote_identity: String,
    pub verified_at_ms: u64,
}

/// Only this exact row can be restored by a removal receipt from the same
/// job. The ordered roster remains bound into the private Git fingerprint.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CheckoutMember {
    pub position: usize,
    pub digest: String,
    /// Symbolic ref destinations must also stay fixed for atomic and
    /// loss-approved requests. Older plans have only the resolved values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<BatchGitProof>,
    #[serde(skip)]
    pub advanced_during_review: bool,
}

/// A separate, optional comparison for safe local batches. Every movable
/// tip has a fixed position and ref name in the digest. Old reviews carry
/// no tips and can therefore only pass the original exact comparison.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BatchGitProof {
    pub fingerprint: String,
    pub tips: Vec<String>,
}

/// A single linked copy does not own the other branches' tips. Bind the
/// private state and the actual preservation decisions independently.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LinkedCheckoutProof {
    pub head: String,
    pub index: String,
    pub status: String,
    pub membership: String,
    /// Only a new loss-free local review can ignore disjoint attached
    /// peers. Keep the original roster too for all other callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_membership: Option<String>,
    #[serde(skip)]
    pub roster_changed_during_review: bool,
    pub history: String,
    pub preservation: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BoundCheckout {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) outputs: Vec<BoundOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) common_allocation: Option<String>,
    pub binding: CheckoutBinding,
    pub artifact_id: String,
    pub device: u64,
    pub inode: u64,
    pub independent: bool,
    pub observed: checkout::CheckoutEffect,
    pub git_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) linked_proof: Option<LinkedCheckoutProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) member: Option<CheckoutMember>,
    pub integration: Option<IntegrationProof>,
    pub expires_at_ms: u64,
    #[serde(default)]
    pub data_loss_approved: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CheckoutPlanData {
    pub public: checkout::RemovalPlan,
    pub targets: Vec<BoundCheckout>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub witnesses: BTreeMap<String, String>,
}

impl CheckoutPlanData {
    // A clean component of a lossy review cannot borrow this rule. Use the
    // original selection, even when revalidating one independent component.
    fn allows_peer_advances(&self, plan: &StoredPlan) -> bool {
        plan.local_uid.is_some()
            && plan.predecessor_id.is_none()
            && !plan.public.automatic
            && !plan.public.atomic
            && !self.public.atomic
            && !self.public.requires_approval
            && !self.targets.is_empty()
            && self.targets.len()
                + self
                    .targets
                    .iter()
                    .map(|t| t.selected_outputs().count())
                    .sum::<usize>()
                == plan.records.len()
            && plan.records.len() == plan.public.items.len()
            && self.targets.iter().enumerate().all(|(index, target)| {
                !target.independent
                    && if self.targets.len() == 1 {
                        target
                            .linked_proof
                            .as_ref()
                            .is_some_and(|p| p.target_membership.is_some())
                    } else {
                        target
                            .member
                            .as_ref()
                            .is_some_and(|m| m.batch.is_some() && m.aliases.is_some())
                    }
                    && plan.disposable(&[index])
            })
    }

    fn finish_batch_review(plan: &mut StoredPlan) -> Result<(), ProtocolError> {
        let data = plan.checkout_removal.as_ref().expect("checked review");
        if !data.allows_peer_advances(plan) {
            // The final target may have revealed a loss or dependency after
            // a peer advanced during an earlier target's content walk.
            let data = plan.checkout_removal.as_mut().expect("checked review");
            for proof in data
                .targets
                .iter_mut()
                .filter_map(|t| t.linked_proof.as_mut())
            {
                if proof.roster_changed_during_review {
                    return Err(blocked("checkout_git_membership_changed"));
                }
                proof.target_membership = None;
            }
            for member in data
                .targets
                .iter_mut()
                .filter_map(|target| target.member.as_mut())
            {
                if member.advanced_during_review {
                    return Err(blocked("checkout_git_changed"));
                }
                member.batch = None;
            }
        }
        Ok(())
    }
}

pub(crate) struct CheckoutAbsence {
    pub recorded: bool,
    pub repository: model::Repository,
}

// Retirement is a storage protection even before inventory publication. Its
// receipt need not advance the project revision or alter the checkout bytes.
fn retained_targets(
    connection: &crate::database::Connection,
    targets: &[BoundCheckout],
) -> Result<BTreeSet<usize>, DatabaseError> {
    let paths = retained::paths(connection)?;
    Ok(targets
        .iter()
        .enumerate()
        .filter_map(|(i, target)| retained::overlaps(&paths, &target.binding.path).then_some(i))
        .collect())
}

fn require_unheld(
    connection: &crate::database::Connection,
    data: &CheckoutPlanData,
) -> Result<(), DatabaseError> {
    if !retained_targets(connection, &data.targets)?.is_empty() {
        return Err(DatabaseError::Domain(blocked("retained_process_data")));
    }
    Ok(())
}

/// Durable review input. The request connection only enqueues this bounded
/// identity set; the worker performs the native Git/filesystem observation and
/// writes the reviewed plan before approval can bind to it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CheckoutReviewRequest {
    pub plan: checkout::Plan,
    pub bindings: Vec<CheckoutBinding>,
    pub paths: BTreeMap<String, (String, bool)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_witness: Option<String>,
    #[serde(default)]
    pub progress: checkout::ReviewProgress,
}

/// The server's private snapshot can change after a pure refresh. Preserve
/// the exact original queue digest, including all submitted and resolved
/// targets and display paths, across refreshes and pre-upgrade retries.
pub(super) fn checkout_review_digest(encoded: &str) -> Result<String, ProtocolError> {
    let mut request: CheckoutReviewRequest = parse(encoded)?;
    request.local_witness = None;
    Ok(hash(json(&request)?.as_bytes()))
}

pub(crate) struct CheckoutReviewCursor {
    job_id: String,
    request: CheckoutReviewRequest,
    context: Context,
    records: Vec<Record>,
    output_plan: OutputPlan,
    targets: Vec<BoundCheckout>,
    current: super::native::CheckoutObservationCursor,
    pub(crate) last_rows: u64,
    pub(crate) last_bytes: u64,
    refreshed_after_walk: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredApproval {
    receipt: checkout::ApprovalReceipt,
    idempotency_key: String,
    request_sha256: String,
    actor: String,
    consent_decision_id: Option<String>,
}

pub(crate) fn checkout_artifact_retention(
    connection: &crate::database::Connection,
    binding: &CheckoutBinding,
) -> Result<(u32, Option<u64>, bool), DatabaseError> {
    let records = crate::project::artifacts::active_records(
        connection,
        &binding.project_id,
        &binding.worktree_id,
    )?;
    let mut external = 0u32;
    let mut bytes = Some(0u64);
    let mut shared_inside = false;
    for record in records {
        let path = match &record.locator {
            Locator::Directory { path, .. } => path,
            Locator::Mount { target, .. } => target,
            _ => {
                return Err(DatabaseError::Domain(blocked(
                    "checkout_artifact_identity_unverified",
                )));
            }
        };
        if path.starts_with(&binding.path) {
            shared_inside|=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_checkout_artifacts a WHERE a.project_id=$1 AND a.worktree_id=$2 AND a.artifact_id=$3 AND a.active AND (a.ownership='shared' OR EXISTS(SELECT 1 FROM project_checkout_artifacts other WHERE other.active AND other.association_id<>a.association_id AND (other.artifact_id=a.artifact_id OR (other.bound_device=a.bound_device AND other.bound_inode=a.bound_inode)))))",crate::database::params![binding.project_id,binding.worktree_id,record.artifact.artifact_id],|row|row.get::<_,bool>(0))?;
        } else {
            external = external.saturating_add(1);
            bytes = bytes.and_then(|total| {
                record
                    .artifact
                    .allocated_bytes
                    .and_then(|size| total.checked_add(size))
            });
        }
    }
    let path = binding.path.to_string_lossy().into_owned();
    shared_inside|=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_checkout_artifacts a JOIN storage_artifacts s ON s.artifact_id=a.artifact_id WHERE a.active AND s.record_json#>>'{artifact,repository_id}'=$1 AND EXISTS(SELECT 1 FROM (VALUES(s.record_json#>>'{locator,path}'),(s.record_json#>>'{locator,target}')) location(path) WHERE path=$2 OR strpos(path,$2||'/')=1 OR strpos($2,path||'/')=1) AND (a.project_id<>$3 OR a.worktree_id<>$4 OR a.ownership='shared' OR EXISTS(SELECT 1 FROM project_checkout_artifacts other WHERE other.active AND other.association_id<>a.association_id AND (other.artifact_id=a.artifact_id OR (other.bound_device=a.bound_device AND other.bound_inode=a.bound_inode)))))",crate::database::params![binding.physical_repository_id,path,binding.project_id,binding.worktree_id],|row|row.get::<_,bool>(0))?;
    Ok((external, bytes, shared_inside))
}

/// Called only inside the registry relocation commit transaction after the
/// operator's same-inode move has been verified. No files, immutable plans,
/// historical item receipts or retained evidence bytes are changed here.
pub(crate) fn relocate_source_paths(
    connection: &crate::database::Connection,
    old: &std::path::Path,
    new: &std::path::Path,
    relocation_id: &str,
    now_ms: u64,
) -> Result<(), DatabaseError> {
    relocate_source_paths_with(connection, old, new, relocation_id, now_ms, None)
}

pub(crate) type DirectoryIdentities = BTreeMap<std::path::PathBuf, (u64, u64)>;

pub(crate) fn validate_copied_source_artifacts(
    connection: &crate::database::Connection,
    old: &std::path::Path,
    source: &DirectoryIdentities,
) -> Result<(), DatabaseError> {
    let mut query=connection.prepare("SELECT a.record_json,p.bound_device,p.bound_inode FROM storage_artifacts a JOIN project_checkout_artifacts p USING(artifact_id) WHERE a.removed_at_ms IS NULL AND p.active AND a.record_json#>>'{locator,type}'='directory' AND (a.record_json#>>'{locator,path}'=$1 OR strpos(a.record_json#>>'{locator,path}',$1||'/')=1) ORDER BY a.artifact_id,p.association_id")?;
    let rows = query
        .query_map([old.to_string_lossy().into_owned()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (value, bound_device, bound_inode) in rows {
        let record: Record = parse(&value).map_err(DatabaseError::Domain)?;
        let Locator::Directory {
            path,
            device,
            inode,
            ..
        } = record.locator
        else {
            return Err(DatabaseError::Domain(blocked(
                "copied_artifact_locator_unverified",
            )));
        };
        if source.get(&path) != Some(&(device, inode))
            || bound_device != device.to_string()
            || bound_inode != inode.to_string()
        {
            return Err(DatabaseError::Domain(blocked(
                "associated_artifact_identity_changed_before_copy",
            )));
        }
    }
    Ok(())
}

pub(crate) fn relocate_copied_source_paths(
    connection: &crate::database::Connection,
    old: &std::path::Path,
    new: &std::path::Path,
    relocation_id: &str,
    now_ms: u64,
    source: &DirectoryIdentities,
    target: &DirectoryIdentities,
) -> Result<(), DatabaseError> {
    validate_copied_source_artifacts(connection, old, source)?;
    relocate_source_paths_with(
        connection,
        old,
        new,
        relocation_id,
        now_ms,
        Some((source, target)),
    )
}

pub(super) fn relocation_fingerprint(
    locator: &Locator,
    relocation_id: &str,
) -> Result<String, ProtocolError> {
    Ok(hash(json(&(locator, relocation_id))?.as_bytes()))
}

#[allow(clippy::too_many_arguments)]
fn relocate_source_paths_with(
    connection: &crate::database::Connection,
    old: &std::path::Path,
    new: &std::path::Path,
    relocation_id: &str,
    now_ms: u64,
    copied: Option<(&DirectoryIdentities, &DirectoryIdentities)>,
) -> Result<(), DatabaseError> {
    let old_text = old
        .to_str()
        .ok_or_else(|| DatabaseError::Domain(invalid("non_utf8_relocation_path")))?;
    // Select records whose stored location actually changes. A shared storage
    // root above the source stays in place and does not make sibling artifacts
    // participants in this move. Admission separately protects overlapping use.
    let mut query=connection.prepare("SELECT record_json FROM storage_artifacts a WHERE removed_at_ms IS NULL AND EXISTS(SELECT 1 FROM (SELECT value FROM (VALUES(a.record_json#>>'{locator,path}'),(a.record_json#>>'{locator,root}'),(a.record_json#>>'{locator,git_root}'),(a.record_json#>>'{locator,worktree}'),(a.record_json#>>'{locator,source}'),(a.record_json#>>'{locator,target}')) p(value) UNION ALL SELECT value FROM jsonb_array_elements_text(a.record_json->'private_aliases')) paths WHERE value=$1 OR strpos(value,$1||'/')=1) ORDER BY artifact_id FOR UPDATE")?;
    let values = query
        .query_map([old_text], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let sequence = next_sequence_in(connection)?;
    for value in values {
        let mut record: Record = parse(&value).map_err(DatabaseError::Domain)?;
        let expected = record.artifact.revision;
        locks::ensure_tree_editable(
            connection,
            &record.resource_key,
            &record.ancestor_keys,
            None,
        )?;
        let ancestors = json(&record.ancestor_keys).map_err(DatabaseError::Domain)?;
        let leased=connection.query_row("WITH related AS (SELECT artifact_id FROM storage_artifacts WHERE removed_at_ms IS NULL AND (artifact_id=$1 OR projection_resource_key=$2 OR projection_resource_key IN(SELECT jsonb_array_elements_text($3::jsonb)) OR projection_ancestors @> jsonb_build_array($2))) SELECT EXISTS(SELECT 1 FROM related r JOIN storage_leases l ON l.projection_artifact_ids @> jsonb_build_array(r.artifact_id) WHERE l.projection_expires_at_ms>$4::bigint)",crate::database::params![record.artifact.artifact_id,record.resource_key,ancestors,now_ms as i64],|row|row.get::<_,bool>(0))?;
        let intent=connection.query_row("SELECT EXISTS(SELECT 1 FROM storage_item_intents i JOIN storage_jobs j USING(job_id) WHERE i.artifact_id=$1 AND j.state IN('queued','running','cancelling'))",[&record.artifact.artifact_id],|row|row.get::<_,bool>(0))?;
        if leased || intent {
            return Err(DatabaseError::Domain(blocked(
                "active_storage_use_blocks_relocation",
            )));
        }
        let mut changed = false;
        let remap = |path: &mut std::path::PathBuf| {
            if let Ok(relative) = path.strip_prefix(old) {
                *path = if relative.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(relative)
                };
                true
            } else {
                false
            }
        };
        match &mut record.locator {
            Locator::Directory {
                path,
                device,
                inode,
                root,
                git_root,
            } => {
                let old_path = path.clone();
                let old_pair = (*device, *inode);
                if let Some((source, target)) = copied
                    && old_path.starts_with(old)
                {
                    if source.get(&old_path) == Some(&old_pair)
                        && let Some(pair) = target.get(&old_path)
                    {
                        *device = pair.0;
                        *inode = pair.1;
                        record.resource_key = format!("fs:{}:{}", pair.0, pair.1);
                        record.artifact.filesystem_id = Some(format!("fs-{}", pair.0));
                        record.artifact.allocated_bytes = None;
                        let updated_at = time::OffsetDateTime::from_unix_timestamp_nanos(
                            i128::from(now_ms) * 1_000_000,
                        )
                        .map_err(|_| DatabaseError::Domain(blocked("relocation_time_invalid")))?
                        .format(&time::format_description::well_known::Rfc3339)
                        .map_err(|_| DatabaseError::Domain(blocked("relocation_time_invalid")))?;
                        connection.execute("UPDATE project_checkout_artifacts SET bound_device=$1,bound_inode=$2,revision=revision+1,updated_at=$3,updated_by=$4 WHERE artifact_id=$5 AND active AND bound_device=$6 AND bound_inode=$7",crate::database::params![pair.0.to_string(),pair.1.to_string(),updated_at,format!("relocation:{relocation_id}"),record.artifact.artifact_id,old_pair.0.to_string(),old_pair.1.to_string()])?;
                    } else {
                        record
                            .blockers
                            .push("source_relocated_identity_unverified".into());
                    }
                }
                changed |= remap(path);
                changed |= remap(root);
                if copied.is_some() && !path.starts_with(&*root) {
                    let declared:Option<String>=connection.query_row("SELECT r.absolute_path FROM project_roots r JOIN repository_relocations m USING(project_id) WHERE m.relocation_id=$1 AND ($2=r.absolute_path OR strpos($2,r.absolute_path||'/')=1) ORDER BY length(r.absolute_path) DESC LIMIT 1",(relocation_id,path.to_string_lossy().into_owned()),|row| row.get(0)).optional()?;
                    *root = declared.map(std::path::PathBuf::from).ok_or_else(|| {
                        DatabaseError::Domain(blocked(
                            "copied_artifact_destination_root_unverified",
                        ))
                    })?;
                }
                if let Some(git) = git_root {
                    changed |= remap(git);
                }
            }
            Locator::Evidence { worktree, .. } => {
                changed |= remap(worktree);
            }
            Locator::Mount { .. } | Locator::Docker { .. } => {
                return Err(DatabaseError::Domain(blocked(
                    "native_consumer_binding_blocks_relocation",
                )));
            }
        }
        for alias in &mut record.private_aliases {
            changed |= remap(alias);
        }
        if !changed {
            continue;
        }
        let mut ancestors = record
            .ancestor_keys
            .iter()
            .filter(|key| !key.starts_with("fs:"))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut ancestry_paths = record.private_aliases.clone();
        if let Locator::Directory { path, .. } = &record.locator {
            ancestry_paths.push(path.clone());
        }
        for path in &ancestry_paths {
            for ancestor in path.ancestors() {
                if let Ok((device, inode)) = fs::identity(ancestor) {
                    let key = format!("fs:{device}:{inode}");
                    if key != record.resource_key {
                        ancestors.insert(key);
                    }
                }
            }
        }
        record.ancestor_keys = ancestors.into_iter().collect();
        record.fingerprint = relocation_fingerprint(&record.locator, relocation_id)
            .map_err(DatabaseError::Domain)?;
        record.artifact.revision = expected
            .checked_add(1)
            .ok_or_else(|| DatabaseError::Domain(conflict("storage_revision_exhausted")))?;
        record.update_sequence = sequence;
        record.artifact.verified_at_ms = None;
        record.artifact.deletable = false;
        record.artifact.automatic_eligible = false;
        record
            .blockers
            .push("source_relocated_revalidation_required".into());
        record.blockers.sort();
        record.blockers.dedup();
        let encoded = json(&record).map_err(DatabaseError::Domain)?;
        let updated=connection.execute("UPDATE storage_artifacts SET record_json=$1,revision=$2,updated_at_ms=$3 WHERE artifact_id=$4 AND revision=$5",crate::database::params![encoded,record.artifact.revision as i64,now_ms as i64,record.artifact.artifact_id,expected as i64])?;
        if updated != 1 {
            return Err(DatabaseError::Domain(conflict("artifact_changed")));
        }
        let event = json(&serde_json::json!({"relocation_id":relocation_id}))
            .map_err(DatabaseError::Domain)?;
        connection.execute("INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json) VALUES($1,'source_paths_relocated',$2,$3,$4)",crate::database::params![record.artifact.artifact_id,format!("relocation:{relocation_id}"),now_ms as i64,event])?;
    }
    Ok(())
}

impl StorageService {
    pub(crate) fn queue_checkout_review(
        &self,
        request: CheckoutReviewRequest,
        caller: &Caller,
    ) -> Result<api::Job, ProtocolError> {
        self.queue(
            "checkout_review",
            &request.plan.idempotency_key,
            &request,
            caller,
            None,
        )
    }

    /// A native review keeps a private bounded cursor in the existing storage
    /// maintenance lane. Only complete observations are committed as a plan.
    pub(crate) fn execute_checkout_review_step(
        &self,
        id: &str,
        cursor: &mut Option<CheckoutReviewCursor>,
        budget: super::native::CheckoutReviewBudget,
    ) -> Result<bool, ProtocolError> {
        if let Some(state) = cursor.as_mut() {
            state.last_rows = 0;
            state.last_bytes = 0;
        }
        let result = self.advance_checkout_review(id, cursor, budget);
        if result.is_err()
            && let Some(state) = cursor.as_mut()
            && state.job_id == id
            && state.current.content_ready()
        {
            // The worker can resume this cursor after contention, even when
            // the failed call was a progress write or a job read.
            state.current.retry_verification();
            state.refreshed_after_walk = false;
        }
        result
    }

    fn advance_checkout_review(
        &self,
        id: &str,
        cursor: &mut Option<CheckoutReviewCursor>,
        budget: super::native::CheckoutReviewBudget,
    ) -> Result<bool, ProtocolError> {
        let (job, request) = self.checkout_review(id)?;
        if matches!(
            job.state,
            api::JobState::Cancelling | api::JobState::Cancelled
        ) {
            if matches!(job.state, api::JobState::Cancelling) {
                self.finish(id, api::JobState::Cancelled, None)?;
            }
            *cursor = None;
            return Ok(true);
        }
        if matches!(job.state, api::JobState::Completed) {
            *cursor = None;
            return Ok(true);
        }
        if !matches!(job.state, api::JobState::Running) {
            return Err(blocked("checkout_review_not_running"));
        }
        if cursor.as_ref().is_some_and(|state| state.job_id != id) {
            return Err(blocked("checkout_review_cursor_mismatch"));
        }
        if cursor.is_none() {
            if request.bindings.is_empty() || request.bindings.len() > MAX_SELECTION {
                return Err(invalid("selection_requires_1_to_200_checkouts"));
            }
            let mut request = request;
            request.progress = checkout::ReviewProgress {
                targets_total: request.bindings.len() as u32,
                phase: Some("checking_owners".into()),
                ..Default::default()
            };
            self.checkout_save_review_progress(id, &request.progress)?;
            let context = self.checkout_review_context(&request)?;
            *cursor = Some(CheckoutReviewCursor {
                job_id: id.into(),
                request,
                context,
                records: Vec::new(),
                output_plan: OutputPlan::default(),
                targets: Vec::new(),
                current: super::native::CheckoutObservationCursor::default(),
                last_rows: 0,
                last_bytes: 0,
                refreshed_after_walk: false,
            });
            return Ok(false);
        }
        let state = cursor.as_mut().expect("checkout review initialized");
        let Some(binding) = state.request.bindings.get(state.targets.len()).cloned() else {
            let plan = self.checkout_store_review(
                &state.request,
                state.records.clone(),
                state.output_plan.clone(),
                state.targets.clone(),
                id,
            )?;
            *cursor = None;
            return Ok(plan.is_some());
        };
        state.context.now_ms = self.now_ms();
        if state.current.content_ready() && !state.refreshed_after_walk {
            state.request.progress.phase = Some("rechecking_owners".into());
            self.checkout_save_review_progress(id, &state.request.progress)?;
            state.context = self.checkout_review_context(&state.request)?;
            state.refreshed_after_walk = true;
        }
        let integration = self.checkout_integration(&binding)?;
        let phase = state.current.phase();
        // Save a phase change before an expensive native step. Its previous
        // phase can already be complete by the time the worker gets a turn.
        let old = state.request.progress.clone();
        if old.phase.as_deref() != Some(phase) || request.progress.phase.as_deref() != Some(phase) {
            state.request.progress.current_worktree_id = Some(binding.worktree_id.clone());
            state.request.progress.phase = Some(phase.into());
            self.checkout_save_review_progress(id, &state.request.progress)?;
        }
        // Count actual work once, even when final probes must be repeated
        // or the last step's progress could not be persisted.
        let prior_commands = state.current.git_commands();
        let prior_entries = state.current.entries_hashed;
        let prior_bytes = state.current.bytes_hashed;
        let observed = self.backend.observe_checkout_step(
            &binding,
            integration,
            &state.context,
            &mut state.current,
            budget,
        );
        state.last_rows = state.current.entries_hashed.saturating_sub(prior_entries);
        state.last_bytes = state.current.bytes_hashed.saturating_sub(prior_bytes);
        state.request.progress.git_commands = old
            .git_commands
            .saturating_add(state.current.git_commands().saturating_sub(prior_commands));
        state.request.progress.entries_hashed = old.entries_hashed.saturating_add(state.last_rows);
        state.request.progress.bytes_hashed = old.bytes_hashed.saturating_add(state.last_bytes);
        let saved = self.checkout_save_review_progress(id, &state.request.progress);
        // A failed progress write must not mask a terminal safety refusal.
        let observed = observed?;
        saved?;
        if state.request.progress.phase != old.phase
            || state.request.progress.git_commands / 128 != old.git_commands / 128
            || state.request.progress.bytes_hashed / (4 * 1024 * 1024)
                != old.bytes_hashed / (4 * 1024 * 1024)
        {
            self.publish(&job, "progress");
        }
        let Some((mut record, mut target)) = observed else {
            return Ok(false);
        };
        let (display_path, absolute) = state
            .request
            .paths
            .get(&binding.worktree_id)
            .ok_or_else(|| invalid("checkout_display_path_missing"))?;
        target.observed.path = display_path.clone();
        target.observed.path_is_absolute = *absolute;
        // An observation cannot silently release an existing pin, lease,
        // or a lock held by a different cleanup operation.
        let current = self.reconcile_matches(&[record.artifact.artifact_id.clone()])?;
        if let Some(old) = current.get(&record.artifact.artifact_id) {
            if old.artifact.removed_at_ms.is_some() {
                return Err(conflict("checkout_identity_previously_removed"));
            }
            record.artifact.protected = old.artifact.protected;
            record.artifact.revision = old.artifact.revision.saturating_add(1);
            record.disposal_approved = old.disposal_approved;
            record.disposal_reason = old.disposal_reason.clone();
            if old.artifact.protected {
                target
                    .observed
                    .protections
                    .push("explicitly_protected".into());
                target.observed.blockers.push("explicitly_protected".into());
            }
        }
        let local_uid = state
            .request
            .local_witness
            .as_ref()
            .and_then(|_| job.actor.strip_prefix("uid:")?.parse().ok());
        // Stage the entire target. A failed write must leave this binding
        // selected, with no outputs or policy revisions from the attempt.
        let outputs =
            self.review_outputs(&mut target, &mut record, local_uid, &state.output_plan)?;
        let mut progress = state.request.progress.clone();
        progress.targets_done = state.targets.len() as u32 + 1;
        progress.current_worktree_id = None;
        progress.phase = Some(
            if progress.targets_done == progress.targets_total {
                "finalizing"
            } else {
                "preparing"
            }
            .into(),
        );
        self.checkout_save_review_progress(id, &progress)?;
        state.request.progress = progress;
        state.output_plan.records.extend(outputs.records);
        state.output_plan.policies.extend(outputs.policies);
        state.records.push(record);
        state.targets.push(target);
        state.current = super::native::CheckoutObservationCursor::default();
        state.refreshed_after_walk = false;
        self.publish(&job, "progress");
        Ok(false)
    }

    pub(crate) fn checkout_review(
        &self,
        id: &str,
    ) -> Result<(api::Job, CheckoutReviewRequest), ProtocolError> {
        let (value, raw) = self
            .database
            .read(|connection| {
                Ok(connection
                    .query_row(
                        "SELECT job_json,request_json FROM storage_jobs WHERE job_id=$1",
                        [id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?)
            })
            .map_err(db_error)?
            .ok_or_else(|| not_found("checkout_review_not_found"))?;
        let job: api::Job = parse(&value)?;
        if job.kind != "checkout_review" {
            return Err(invalid("job_is_not_checkout_review"));
        }
        Ok((job, parse(&raw)?))
    }

    fn checkout_save_review_progress(
        &self,
        id: &str,
        progress: &checkout::ReviewProgress,
    ) -> Result<(), ProtocolError> {
        let mut snapshot = progress.clone();
        snapshot.last_progress_at_ms = Some(self.now_ms());
        let value = json(&snapshot)?;
        self.database.maintenance_transaction(|connection| {
            connection.execute("UPDATE storage_jobs SET request_json=jsonb_set(request_json,'{progress}',$1::jsonb) WHERE job_id=$2 AND state='running'",crate::database::params![value,id])?;
            Ok(())
        }).map_err(db_error)
    }

    // The enqueue revision remains immutable, including on retries and
    // restart. Only before the *first* plan may a trusted local request
    // demonstrate that a newer revision has exactly the same selection.
    fn checkout_issuance_revision(
        connection: &crate::database::Connection,
        request: &CheckoutReviewRequest,
        targets: &[BoundCheckout],
        actor: &str,
        caller_uid: u32,
    ) -> Result<u64, DatabaseError> {
        let submitted = request.plan.expected_project_revision;
        // Hold the project revision through publication. All configuration
        // and selection facts are compared in one statement under this lock.
        // Leave storage writes at READ COMMITTED so unrelated writers can
        // advance the shared scan sequence without serialization failures.
        let current = connection.query_row(
            "SELECT revision FROM projects WHERE project_id=$1 FOR SHARE",
            [&request.plan.project_id],
            |row| row.get::<_, u64>(0),
        )?;
        if current == submitted {
            return Ok(current);
        }
        let changed = || DatabaseError::Domain(conflict("project_changed"));
        let Some(expected) = &request.local_witness else {
            // Console, edge and legacy requests keep their original binding.
            // A stale plan cannot be approved or started.
            return Ok(submitted);
        };
        if current < submitted
            || actor != format!("uid:{caller_uid}")
            || targets.len() != request.bindings.len()
            || targets.len() != request.plan.targets.len()
            || crate::project::cleanup::local_review_witness(
                connection,
                &request.plan,
                &request.bindings,
                &request.paths,
                caller_uid,
            )?
            .as_ref()
                != Some(expected)
        {
            return Err(changed());
        }
        for (binding, target) in request.bindings.iter().zip(targets) {
            let effect = &target.observed;
            if binding != &target.binding
                || binding.branch_name != effect.branch_name
                || Self::checkout_integration_in(connection, binding)? != target.integration
                || target.require_inventory(connection).is_err()
            {
                return Err(changed());
            }
        }
        Ok(current)
    }

    pub(super) fn checkout_build_review(
        project_id: &str,
        atomic: bool,
        project_revision: u64,
        records: &[Record],
        mut targets: Vec<BoundCheckout>,
        local_uid: Option<u32>,
        now: u64,
    ) -> Result<(StoredPlan, checkout::RemovalPlan), ProtocolError> {
        let expires = now.saturating_add(SAFETY_FRESH_MS);
        for target in &mut targets {
            target.expires_at_ms = expires;
        }
        let mut effects = targets
            .iter()
            .map(|t| t.observed.clone())
            .collect::<Vec<_>>();
        let mut ready = false;
        let reviewed = targets
            .iter()
            .all(|target| target.independent || target.member.is_some());
        let count = targets.len();
        let bound_count: usize = targets.iter().map(|t| t.selected_outputs().count()).sum();
        if records.len() != count + bound_count
            || records.len() > MAX_PLAN_ITEMS
            || records
                .iter()
                .map(|r| &r.artifact.artifact_id)
                .collect::<BTreeSet<_>>()
                .len()
                != records.len()
            || targets
                .iter()
                .zip(records)
                .any(|(t, r)| t.artifact_id != r.artifact.artifact_id)
        {
            return Err(conflict("checkout_plan_changed"));
        }
        for mut group in cleanup::groups(records, atomic, reviewed, &targets) {
            // Source records are first. Their public blockers already include
            // every output in their connected removal group.
            group.retain(|i| *i < count);
            if group.is_empty() {
                return Err(conflict("checkout_plan_changed"));
            }
            if group.iter().any(|i| !effects[*i].blockers.is_empty()) {
                for i in group {
                    if effects[i].blockers.is_empty() {
                        effects[i].blockers.push(cleanup::held_code(atomic).into());
                    }
                }
            } else if group
                .iter()
                .all(|i| effects[*i].possible_data_loss.is_empty())
            {
                ready = true;
            }
        }
        effects.sort_by(|a, b| a.worktree_id.cmp(&b.worktree_id));
        let requires_approval = effects
            .iter()
            .any(|target| !target.possible_data_loss.is_empty());
        let blockers = effects
            .iter()
            .flat_map(|target| target.blockers.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let total = effects
            .iter()
            .filter(|target| target.blockers.is_empty())
            .try_fold(0u64, |sum, target| {
                target
                    .estimated_reclaimable_bytes
                    .and_then(|bytes| sum.checked_add(bytes))
            });
        let external = effects
            .iter()
            .flat_map(|t| &t.artifacts)
            .filter(|a| a.disposition == checkout::ArtifactDisposition::Remove)
            .map(|a| a.artifact_id.as_str())
            .collect::<Vec<_>>();
        let mut effect = CHECKOUT_EFFECT.to_owned();
        if !external.is_empty() {
            effect.push_str(&format!(
                " Removing these copies also removes their exclusive build outputs ({}).",
                external.join(", ")
            ));
        }
        let fingerprint = hash(
            json(&(
                project_id,
                project_revision,
                &effects,
                atomic,
                &effect,
                targets.iter().flat_map(|t| &t.outputs).collect::<Vec<_>>(),
            ))?
            .as_bytes(),
        );
        let public = checkout::RemovalPlan {
            project_id: project_id.to_owned(),
            project_revision,
            plan_id: new_id("sp")?,
            fingerprint,
            created_at_ms: now,
            expires_at_ms: expires,
            targets: effects,
            blockers: blockers.clone(),
            requires_approval,
            ready,
            atomic,
            estimated_reclaimable_bytes: total,
            effect,
        };
        if json(&public)?.len() > 190 * 1024 {
            return Err(invalid("checkout_plan_too_large_select_fewer_targets"));
        }
        let mut plan = StoredPlan {
            public: api::CleanupPlan {
                plan_id: public.plan_id.clone(),
                created_at_ms: now,
                expires_at_ms: expires,
                ready: ready || blockers.is_empty(),
                atomic,
                automatic: false,
                includes_persistent_data: true,
                reclaimable_bytes: total.unwrap_or(0),
                items: records
                    .iter()
                    .zip(&targets)
                    .map(|(record, target)| api::PlanItem {
                        artifact_id: record.artifact.artifact_id.clone(),
                        revision: record.artifact.revision,
                        name: record.artifact.name.clone(),
                        kind: record.artifact.kind,
                        effect: record.artifact.effect,
                        allocated_bytes: record.artifact.allocated_bytes,
                        blockers: public
                            .targets
                            .iter()
                            .find(|t| t.worktree_id == target.binding.worktree_id)
                            .expect("reviewed checkout")
                            .blockers
                            .clone(),
                        requires_revalidation: false,
                    })
                    .collect(),
            },
            records: records.to_vec(),
            policies: BTreeMap::new(),
            local_uid,
            storage_witnesses: BTreeMap::new(),
            predecessor_id: None,
            checkout_removal: Some(CheckoutPlanData {
                public: public.clone(),
                targets,
                witnesses: BTreeMap::new(),
            }),
        };
        for record in &records[count..] {
            let a = &record.artifact;
            let output = public
                .targets
                .iter()
                .flat_map(|target| &target.artifacts)
                .find(|o| {
                    o.artifact_id == a.artifact_id
                        && o.disposition != checkout::ArtifactDisposition::Retain
                })
                .ok_or_else(|| conflict("checkout_plan_changed"))?;
            plan.public.items.push(api::PlanItem {
                artifact_id: a.artifact_id.clone(),
                revision: a.revision,
                name: a.name.clone(),
                kind: a.kind,
                effect: a.effect,
                allocated_bytes: a.allocated_bytes,
                blockers: output.blockers.clone(),
                requires_revalidation: false,
            });
        }
        Ok((plan, public))
    }

    fn checkout_store_review(
        &self,
        request: &CheckoutReviewRequest,
        mut records: Vec<Record>,
        output_plan: OutputPlan,
        mut targets: Vec<BoundCheckout>,
        job_id: &str,
    ) -> Result<Option<checkout::RemovalPlan>, ProtocolError> {
        let now = self.now_ms();
        let issued = self.database.transaction(move |connection| {
            let (raw,uid)=connection.query_row("SELECT job_json,caller_uid FROM storage_jobs WHERE job_id=$1 FOR UPDATE",[job_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,u32>(1)?)))?;
            let mut job:api::Job=parse(&raw).map_err(DatabaseError::Domain)?;
            if matches!(job.state,api::JobState::Cancelling|api::JobState::Cancelled) {return Ok(None);}
            if !matches!(job.state,api::JobState::Running) || job.plan_id.is_some() {return Err(DatabaseError::Domain(blocked("checkout_review_not_running")));}
            let actor = &job.actor;
            let revision = Self::checkout_issuance_revision(connection, request, &targets, actor, uid)?;
            // A long review may have observed individual targets before a
            // concurrent retirement committed. Never advertise those as ready.
            for i in retained_targets(connection, &targets)? {
                for reasons in [&mut targets[i].observed.blockers, &mut records[i].blockers] {
                    if !reasons.iter().any(|r| r == "retained_process_data") {
                        reasons.push("retained_process_data".into());
                    }
                }
            }
            let local_uid = (request.local_witness.is_some() && actor == &format!("uid:{uid}")).then_some(uid);
            let atomic = request.plan.atomic.unwrap_or(local_uid.is_none());
            let all = records.iter().chain(&output_plan.records).cloned().collect::<Vec<_>>();
            let (mut plan, public) = Self::checkout_build_review(&request.plan.project_id, atomic, revision, &all, targets, local_uid, now).map_err(DatabaseError::Domain)?;
            plan.policies = output_plan.policies;
            if !output_plan.records.is_empty() {
                plan.storage_witnesses = plan.ownership_witnesses(connection)?;
            }
            if local_uid.is_some() {
                let ids = request.plan.targets.iter().map(|target| &target.worktree_id).collect::<Vec<_>>();
                let witnesses = crate::project::cleanup::checkout_witnesses(connection, &request.plan.project_id, &ids)?;
                if witnesses.len() != ids.len() {
                    return Err(DatabaseError::Domain(conflict("project_changed")));
                }
                plan.checkout_removal.as_mut().expect("checked review").witnesses = witnesses;
            }
            CheckoutPlanData::finish_batch_review(&mut plan).map_err(DatabaseError::Domain)?;
            let value = json(&plan).map_err(DatabaseError::Domain)?;
            for mut record in records {
                locks::ensure_tree_editable(connection,&record.resource_key,&record.ancestor_keys,None)?;
                record.update_sequence=next_sequence(connection)?;
                let encoded=json(&record).map_err(DatabaseError::Domain)?;
                connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,removed_at_ms,record_json,updated_at_ms) VALUES($1,$2,$3,$4,NULL,$5,$6) ON CONFLICT(artifact_id) DO UPDATE SET record_json=excluded.record_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms WHERE storage_artifacts.revision=$7 AND storage_artifacts.removed_at_ms IS NULL",crate::database::params![record.artifact.artifact_id,record.artifact.repository_id,atom(record.artifact.kind),record.artifact.revision as i64,encoded,now as i64,record.artifact.revision.saturating_sub(1) as i64])?;
                let saved:i64=connection.query_row("SELECT revision FROM storage_artifacts WHERE artifact_id=$1",[&record.artifact.artifact_id],|row|row.get(0))?;
                if saved as u64!=record.artifact.revision {
                    return Err(DatabaseError::Domain(conflict("artifact_changed")));
                }
            }
            connection.execute("INSERT INTO storage_plans(plan_id,plan_json,created_at_ms,actor) VALUES($1,$2,$3,$4)",crate::database::params![plan.public.plan_id,value,now as i64,actor])?;
            change(connection,None,"checkout_removal_planned",actor,now,&json(&plan.checkout_removal.as_ref().map(|data|(&data.public.project_id,&data.public.plan_id,&data.public.fingerprint))).map_err(DatabaseError::Domain)?)?;
            job.plan_id=Some(plan.public.plan_id.clone());
            job.state=api::JobState::Completed;
            job.completed_at_ms=Some(now);
            let mut completed=request.progress.clone();completed.current_worktree_id=None;completed.phase=Some("completed".into());completed.last_progress_at_ms=Some(now);
            connection.execute("UPDATE storage_jobs SET state='completed',job_json=$1,request_json=jsonb_set(request_json,'{progress}',$2::jsonb) WHERE job_id=$3",crate::database::params![json(&job).map_err(DatabaseError::Domain)?,json(&completed).map_err(DatabaseError::Domain)?,job_id])?;
            Ok(Some(public))
        }).map_err(db_error)?;
        if issued.is_some() {
            self.publish(&self.job(job_id)?, "finished");
        } else {
            self.finish(job_id, api::JobState::Cancelled, None)?;
        }
        Ok(issued)
    }

    /// Recheck the revision at the actual approval or start write. The
    /// caller checks for an existing same-key result before taking this
    /// lock, and checks expiry again after all its locks are acquired.
    pub(super) fn lock_checkout_project(
        connection: &crate::database::Connection,
        plan: &checkout::RemovalPlan,
    ) -> Result<(), DatabaseError> {
        let revision = connection
            .query_row(
                "SELECT revision FROM projects WHERE project_id=$1 FOR UPDATE",
                [&plan.project_id],
                |row| row.get::<_, u64>(0),
            )
            .optional()?;
        if revision != Some(plan.project_revision) {
            return Err(DatabaseError::Domain(conflict("project_changed")));
        }
        Ok(())
    }

    /// A trusted start may enqueue a comparison, never a new approval.
    /// Require at least one unchanged disposable component for an advanced
    /// revision. The worker repeats this comparison for each component.
    pub(super) fn checkout_start_revision(
        connection: &crate::database::Connection,
        plan: &StoredPlan,
        refresh: bool,
        approved: bool,
    ) -> Result<(), DatabaseError> {
        let data = plan.checkout_removal.as_ref().expect("checkout start");
        let revision = connection
            .query_row(
                "SELECT revision FROM projects WHERE project_id=$1 FOR UPDATE",
                [&data.public.project_id],
                |row| row.get::<_, u64>(0),
            )
            .optional()?
            .ok_or_else(|| DatabaseError::Domain(conflict("project_changed")))?;
        let held = retained_targets(connection, &data.targets)?;
        if !held.is_empty()
            && (approved
                || plan.public.atomic
                || !plan.groups(false).iter().any(|group| {
                    group.iter().all(|i| {
                        !held.contains(i)
                            && plan.public.items[*i].blockers.is_empty()
                            && data
                                .targets
                                .get(*i)
                                .is_none_or(|t| t.observed.possible_data_loss.is_empty())
                    })
                }))
        {
            return Err(DatabaseError::Domain(blocked("retained_process_data")));
        }
        if revision == data.public.project_revision {
            return Ok(());
        }
        if refresh && revision > data.public.project_revision {
            let mut changed = Self::changed_checkouts(connection, data)?;
            changed.extend(held);
            for group in plan.groups(plan.public.atomic) {
                if plan.disposable(&group) && group.iter().all(|i| !changed.contains(i)) {
                    return Ok(());
                }
            }
        }
        Err(DatabaseError::Domain(conflict("project_changed")))
    }

    fn changed_checkouts(
        connection: &crate::database::Connection,
        data: &CheckoutPlanData,
    ) -> Result<BTreeSet<usize>, DatabaseError> {
        let ids = data
            .targets
            .iter()
            .map(|t| &t.binding.worktree_id)
            .collect::<Vec<_>>();
        let witnesses =
            crate::project::cleanup::checkout_witnesses(connection, &data.public.project_id, &ids)?;
        let mut changed = BTreeSet::new();
        for (i, target) in data.targets.iter().enumerate() {
            let id = &target.binding.worktree_id;
            if !data.witnesses.contains_key(id)
                || witnesses.get(id) != data.witnesses.get(id)
                || Self::checkout_integration_in(connection, &target.binding)? != target.integration
            {
                changed.insert(i);
            }
        }
        Ok(changed)
    }

    pub(super) fn checkout_execution_revision(
        connection: &crate::database::Connection,
        data: &CheckoutPlanData,
        refresh: bool,
    ) -> Result<u64, DatabaseError> {
        let revision = connection.query_row(
            "SELECT revision FROM projects WHERE project_id=$1 FOR SHARE",
            [&data.public.project_id],
            |row| row.get::<_, u64>(0),
        )?;
        require_unheld(connection, data)?;
        if revision < data.public.project_revision
            || (revision != data.public.project_revision && !refresh)
            || (!data.witnesses.is_empty()
                && !Self::changed_checkouts(connection, data)?.is_empty())
        {
            return Err(DatabaseError::Domain(conflict("project_changed")));
        }
        Ok(revision)
    }

    pub(crate) fn checkout_approve(
        &self,
        request: checkout::Approve,
        caller: &Caller,
    ) -> Result<checkout::ApprovalReceipt, ProtocolError> {
        text(&request.idempotency_key, 128)?;
        let digest = hash(json(&request)?.as_bytes());
        if let Some(prior) =
            self.checkout_prior_approval(&caller.actor(), &request.idempotency_key)?
        {
            if prior.request_sha256 != digest {
                return Err(conflict("idempotency_key_reused"));
            }
            return Ok(prior.receipt);
        }
        let plan = self.stored_plan(&request.plan_id)?;
        let data =
            self.checkout_validate_request(&plan, &request.project_id, &request.fingerprint, None)?;
        self.checkout_validate_records(&plan, data)?;
        let consent_source = self.checkout_consent(caller, &request, data)?;
        let mut approval = StoredApproval {
            receipt: checkout::ApprovalReceipt {
                receipt_id: String::new(),
                project_id: request.project_id.clone(),
                plan_id: request.plan_id.clone(),
                fingerprint: request.fingerprint.clone(),
                approved_at_ms: 0,
                expires_at_ms: data.public.expires_at_ms,
                effect: data.public.effect.clone(),
                consent_decision_id: request.consent_decision_id.clone(),
                user_consent_source: consent_source,
            },
            idempotency_key: request.idempotency_key.clone(),
            request_sha256: digest.clone(),
            actor: caller.actor(),
            consent_decision_id: request.consent_decision_id,
        };
        self.database.transaction(move |connection| {
            connection.query_row("SELECT pg_advisory_xact_lock(hashtextextended($1,0))",[format!("checkout-approval:{}:{}",approval.actor,approval.idempotency_key)],|_|Ok(()))?;
            let prior=connection.query_row("SELECT change_json FROM storage_changes WHERE kind='checkout_loss_approved' AND actor=$1 AND change_json->>'idempotency_key'=$2 ORDER BY sequence LIMIT 1",crate::database::params![approval.actor,approval.idempotency_key],|row|row.get::<_,String>(0)).optional()?;
            if let Some(prior)=prior {
                let prior:StoredApproval=parse(&prior).map_err(DatabaseError::Domain)?;
                if prior.request_sha256!=digest { return Err(DatabaseError::Domain(conflict("idempotency_key_reused"))); }
                return Ok(prior.receipt);
            }
            Self::lock_checkout_project(connection, &data.public)?;
            require_unheld(connection, data)?;
            let now = self.now_ms();
            if now > data.public.expires_at_ms {
                return Err(DatabaseError::Domain(conflict("plan_expired")));
            }
            approval.receipt.approved_at_ms = now;
            let sequence:i64=connection.query_row("INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json) VALUES(NULL,'checkout_loss_approved',$1,$2,'{}') RETURNING sequence",crate::database::params![approval.actor,now as i64],|row|row.get(0))?;
            approval.receipt.receipt_id=format!("ca{sequence}");
            connection.execute("UPDATE storage_changes SET change_json=$1 WHERE sequence=$2",crate::database::params![json(&approval).map_err(DatabaseError::Domain)?,sequence])?;
            Ok(approval.receipt)
        }).map_err(db_error)
    }

    pub(crate) fn checkout_start(
        &self,
        request: checkout::Start,
        caller: &Caller,
    ) -> Result<api::Job, ProtocolError> {
        let digest = hash(json(&request)?.as_bytes());
        let actor = caller.actor();
        let key = request.idempotency_key.clone();
        let prior=self.database.read(move |connection| {
            Ok(connection.query_row("SELECT job_json,request_sha256 FROM storage_jobs WHERE actor=$1 AND kind='cleanup' AND idempotency_key=$2",crate::database::params![actor,key],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).optional()?)
        }).map_err(db_error)?;
        if let Some((value, old_digest)) = prior {
            if digest != old_digest {
                return Err(conflict("idempotency_key_reused"));
            }
            return parse(&value);
        }
        let plan = self.stored_plan(&request.plan_id)?;
        let data = self.checkout_validate_request(
            &plan,
            &request.project_id,
            &request.fingerprint,
            request.approval_receipt_id.is_none().then_some(caller),
        )?;
        self.checkout_approval_for_start(data, &request, false)?;
        if request.approval_receipt_id.is_some() || !plan.independent_groups() {
            self.checkout_validate_records(&plan, data)?;
        }
        self.queue(
            "cleanup",
            &request.idempotency_key,
            &request,
            caller,
            Some(request.plan_id.clone()),
        )
    }

    pub(crate) fn checkout_job(
        &self,
        project_id: &str,
        job_id: &str,
    ) -> Result<(api::Job, CheckoutPlanData), ProtocolError> {
        let job = self.job(job_id)?;
        let plan = self.stored_plan(
            job.plan_id
                .as_deref()
                .ok_or_else(|| invalid("checkout_plan_missing"))?,
        )?;
        let data = plan
            .checkout_removal
            .ok_or_else(|| invalid("job_is_not_checkout_removal"))?;
        if data.public.project_id != project_id {
            return Err(not_found("checkout_job_not_found"));
        }
        Ok((job, data))
    }

    fn checkout_review_context(
        &self,
        request: &CheckoutReviewRequest,
    ) -> Result<Context, ProtocolError> {
        let bindings = &request.bindings;
        let mut context = self.context_for_checkouts(bindings)?;
        context.checkout_peer_advances =
            request.local_witness.is_some() && request.plan.atomic != Some(true);
        for binding in bindings {
            if bindings.len() > 1 {
                context.checkout_selection.insert(binding.path.clone());
            }
            self.bind_archived_clone_owner(&mut context, binding)?;
        }
        Ok(context)
    }

    /// Legacy independent clones can have an administrator registration. Only the
    /// exact reviewed checkout may borrow the recorded owner of its merge target.
    fn bind_archived_clone_owner(
        &self,
        context: &mut Context,
        binding: &CheckoutBinding,
    ) -> Result<(), ProtocolError> {
        if binding.path != binding.canonical_path
            || binding.repository_id == binding.physical_repository_id
            || !context.repositories.iter().any(|repository| {
                repository.id == binding.physical_repository_id
                    && repository.root == binding.path
                    && repository.execution_uid == 0
            })
        {
            return Ok(());
        }
        let owner = self.database.read(|connection| {
            Ok(connection.query_row(
                "SELECT logical.registered_by_uid
                 FROM project_checkouts c
                 JOIN project_repository_memberships m USING(project_id,repository_id,physical_repository_id)
                 JOIN repositories physical ON physical.repository_id=c.physical_repository_id
                 JOIN repositories logical ON logical.repository_id=physical.merged_into_repository_id
                 JOIN worktrees w ON w.worktree_id=c.worktree_id AND w.repository_id=physical.repository_id
                 WHERE c.project_id=$1 AND c.worktree_id=$2 AND c.repository_id=$3 AND c.physical_repository_id=$4
                   AND c.absolute_path=$5 AND c.revision=$6 AND c.role='clone' AND c.protected_role IS NULL
                   AND physical.root_path=c.absolute_path AND w.worktree_path=c.absolute_path
                   AND physical.registered_by_uid=0 AND physical.archived_at IS NOT NULL
                   AND logical.repository_id=c.repository_id AND logical.archived_at IS NULL AND logical.registered_by_uid>0
                   AND NOT EXISTS (SELECT 1 FROM project_repository_memberships other
                                   WHERE other.physical_repository_id=m.physical_repository_id AND other.project_id<>m.project_id)
                   AND NOT EXISTS (SELECT 1 FROM project_checkouts other
                                   WHERE other.absolute_path=c.absolute_path AND other.project_id<>c.project_id)",
                crate::database::params![binding.project_id, binding.worktree_id, binding.repository_id,
                    binding.physical_repository_id, binding.path.to_string_lossy().into_owned(), binding.revision],
                |row| row.get::<_, u32>(0),
            ).optional()?)
        }).map_err(db_error)?;
        if let Some(uid) = owner {
            context
                .archived_clone_owners
                .insert(binding.path.clone(), uid);
        }
        Ok(())
    }

    /// Resolve only the owners of the selected removals. Independent clones
    /// need no Git command after removal, so no archived-owner delegation is
    /// granted here. No host inventory or prior request supplies this proof.
    pub(crate) fn checkout_absences(
        &self,
        project_id: &str,
        job: &api::Job,
        targets: &[BoundCheckout],
    ) -> Result<BTreeMap<String, CheckoutAbsence>, ProtocolError> {
        let mut candidates = self.checkout_candidates(project_id, job, targets)?;
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let mut repositories = BTreeMap::new();
        let mut eligible = Vec::new();
        for target in targets {
            if let Some(item) = candidates.get(&target.artifact_id) {
                repositories
                    .entry(&item.repository.id)
                    .or_insert_with(|| item.repository.clone());
                eligible.push(target);
            }
        }
        let context = Context {
            repositories: repositories.into_values().collect(),
            ..Context::default()
        };
        let absent = self.backend.absent_checkouts(&eligible, &context)?;
        candidates.retain(|id, _| absent.contains(id));
        Ok(candidates)
    }

    /// A concurrent writer may already have finalized a live absence from
    /// the current request. Recheck the exact same durable evidence.
    pub(crate) fn checkout_recorded(
        &self,
        job: &api::Job,
        target: &BoundCheckout,
        execution_uid: u32,
    ) -> Result<bool, ProtocolError> {
        Ok(self
            .checkout_candidates(
                &target.binding.project_id,
                job,
                std::slice::from_ref(target),
            )?
            .get(&target.artifact_id)
            .is_some_and(|item| item.recorded && item.repository.execution_uid == execution_uid))
    }

    /// Refresh can observe a missing directory without retiring the checkout
    /// or settling its nested artifacts. Only this job's transaction records
    /// the matching event. Changed bindings never inherit that event.
    fn checkout_candidates(
        &self,
        project_id: &str,
        job: &api::Job,
        targets: &[BoundCheckout],
    ) -> Result<BTreeMap<String, CheckoutAbsence>, ProtocolError> {
        let receipts = job
            .receipts
            .iter()
            .filter(|item| {
                item.status == "removed" && item.code.is_none() && item.removed_at_ms.is_some()
            })
            .map(|item| (item.artifact_id.as_str(), item.removed_at_ms))
            .collect::<BTreeMap<_, _>>();
        let mut selected = BTreeMap::new();
        for target in targets {
            let id = target.artifact_id.as_str();
            if receipts.contains_key(id) && selected.insert(id, target).is_some() {
                return Err(conflict("checkout_plan_changed"));
            }
        }
        if selected.is_empty() {
            return Ok(BTreeMap::new());
        }
        let bindings = selected
            .iter()
            .map(|(id, t)| (*id, &t.binding))
            .collect::<BTreeMap<_, _>>();
        let input = json(&bindings)?;
        let rows = self.database.read(|connection| {
            let mut query = connection.prepare(
                "WITH completed AS MATERIALIZED (
                    SELECT DISTINCT repository_id, physical_repository_id, target_id FROM project_events
                    WHERE project_id=$2 AND kind='checkout_removed' AND actor=$3
                 )
                 SELECT t.id, a.record_json, r.registered_by_uid, r.display_name,
                        done.target_id IS NOT NULL
                 FROM jsonb_each($1::jsonb) t(id, binding)
                 LEFT JOIN storage_artifacts a ON a.artifact_id=t.id
                 LEFT JOIN project_checkouts c ON c.project_id=$2 AND c.project_id=t.binding->>'project_id'
                   AND c.worktree_id=t.binding->>'worktree_id'
                   AND c.repository_id=t.binding->>'repository_id'
                   AND c.physical_repository_id=t.binding->>'physical_repository_id'
                   AND c.absolute_path=t.binding->>'path' AND c.protected_role IS NULL
                 LEFT JOIN project_repository_memberships m
                   ON m.project_id=c.project_id AND m.repository_id=c.repository_id
                   AND m.physical_repository_id=c.physical_repository_id
                 LEFT JOIN completed done ON done.repository_id=c.repository_id
                   AND done.physical_repository_id=c.physical_repository_id AND done.target_id=c.worktree_id
                 LEFT JOIN repositories r ON r.repository_id=m.physical_repository_id
                   AND r.root_path=t.binding->>'canonical_path'
                   AND ((done.target_id IS NULL AND c.revision=(t.binding->>'revision')::bigint)
                     OR (done.target_id IS NOT NULL AND c.exists_on_disk IS FALSE AND c.lifecycle='retired'
                         AND NOT EXISTS (
                             SELECT 1 FROM project_checkout_artifacts p JOIN storage_artifacts n USING(artifact_id)
                             WHERE p.project_id=c.project_id AND p.worktree_id=c.worktree_id AND p.active
                               AND EXISTS (SELECT 1 FROM (VALUES(n.record_json#>>'{locator,path}'),(n.record_json#>>'{locator,target}')) location(path)
                                           WHERE path=c.absolute_path OR starts_with(path,c.absolute_path||'/')))))
                   AND NOT EXISTS (SELECT 1 FROM project_sources s WHERE s.project_id=c.project_id
                                   AND s.repository_id=c.repository_id AND s.primary_checkout_id=c.worktree_id)
                   AND NOT EXISTS (SELECT 1 FROM worktrees w WHERE w.worktree_path=r.root_path
                                   AND w.repository_id<>r.repository_id)",
            )?;
            Ok(query.query_map(crate::database::params![input,project_id,format!("storage:{}",job.job_id)], |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<u32>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
            )))?.collect::<Result<Vec<_>, _>>()?)
        }).map_err(db_error)?;
        let mut result = BTreeMap::new();
        for (id, value, uid, name, recorded) in rows {
            let record: Record = parse(&value.ok_or_else(|| not_found("artifact_not_found"))?)?;
            let (Some(execution_uid), Some(name)) = (uid, name) else {
                continue;
            };
            let target = selected[id.as_str()];
            let binding = &target.binding;
            if record.artifact.artifact_id != id
                || record.artifact.repository_id.as_ref() != Some(&binding.physical_repository_id)
                || record.artifact.removed_at_ms != receipts[id.as_str()]
                || !matches!(&record.locator, Locator::Directory {path, device, inode, ..}
                    if path == &binding.path && (*device, *inode) == (target.device, target.inode))
            {
                continue;
            }
            let repository = model::Repository {
                id: binding.physical_repository_id.clone(),
                root: binding.canonical_path.clone(),
                name,
                execution_uid,
            };
            result.insert(
                id,
                CheckoutAbsence {
                    recorded,
                    repository,
                },
            );
        }
        Ok(result)
    }

    pub(super) fn checkout_job_context(
        &self,
        plan: &StoredPlan,
        group: &StoredPlan,
        job: &api::Job,
        artifact_id: &str,
        context: &mut Context,
    ) -> Result<(), ProtocolError> {
        let Some(data) = &plan.checkout_removal else {
            return Ok(());
        };
        // Include all pre-intent and post-intent validation in the elapsed
        // time checked at the last reversible step.
        context.checkout_sampled_at = Some(std::time::Instant::now());
        context.now_ms = self.now_ms();
        let job_id = job.job_id.clone();
        let (request, uid, local) = self
            .database
            .read(move |connection| {
                Ok(connection.query_row(
                    "SELECT request_json - 'local_revalidation', caller_uid,
                        request_json @> '{\"local_revalidation\":true}'
                     FROM storage_jobs WHERE job_id=$1",
                    [job_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, bool>(2)?,
                        ))
                    },
                )?)
            })
            .map_err(db_error)?;
        let request: checkout::Start = parse(&request)?;
        if request.plan_id != plan.public.plan_id
            || job.plan_id.as_ref() != Some(&request.plan_id)
            || request.project_id != data.public.project_id
            || request.fingerprint != data.public.fingerprint
        {
            return Err(conflict("checkout_plan_changed"));
        }
        // Historical authorization may explain an already-started effect
        // after a crash. Native validation still enforces plan expiry before
        // any new file deletion; only exact absent-path Git repair can resume.
        let approved = self.checkout_approval_for_start(data, &request, true)?;
        // Check the actual starter as well as the original reviewing caller.
        context.checkout_peer_advances = local
            && plan.local_uid == Some(uid)
            && job.actor == format!("uid:{uid}")
            && !group.public.atomic
            && !approved
            && request.approval_receipt_id.is_none()
            && data.allows_peer_advances(plan);
        let parent = data
            .output(artifact_id)
            .map_or(artifact_id, |(t, _)| t.artifact_id.as_str());
        let current = data
            .targets
            .iter()
            .position(|target| target.artifact_id == parent)
            .ok_or_else(|| conflict("checkout_plan_changed"))?;
        let binding = &data.targets[current].binding;
        // Always preserve the complete original roster, including blocked
        // and already removed siblings. Only the exact checked group can
        // carry a separately verified deadline for its current target.
        let checked = group
            .checkout_removal
            .as_ref()
            .and_then(|scope| scope.targets.iter().find(|t| t.artifact_id == parent))
            .ok_or_else(|| conflict("checkout_plan_changed"))?;
        if checked.binding != *binding
            || checked.observed != data.targets[current].observed
            || checked.outputs != data.targets[current].outputs
            || (approved && checked.expires_at_ms != data.targets[current].expires_at_ms)
        {
            return Err(conflict("checkout_plan_changed"));
        }
        for (index, target) in data.targets.iter().enumerate() {
            if target.member.is_some() && !target.independent {
                context
                    .checkout_selection
                    .insert(target.binding.path.clone());
                // A contended earlier group may finish after a later sibling.
                // Only this job's prior verified receipt can account for an
                // absent registration. Native checks still require exact absence.
                if index != current
                    && target.binding.physical_repository_id == binding.physical_repository_id
                    && target.binding.canonical_path == binding.canonical_path
                    && job.receipts.iter().any(|receipt| {
                        receipt.artifact_id == target.artifact_id
                            && receipt.status == "removed"
                            && receipt.code.is_none()
                            && receipt.removed_at_ms.is_some()
                    })
                {
                    context.checkout_removed.insert(target.artifact_id.clone());
                }
            }
            self.bind_archived_clone_owner(context, &target.binding)?;
            let mut target = target.clone();
            if index == current {
                target.expires_at_ms = checked.expires_at_ms;
            }
            target.data_loss_approved = approved;
            context
                .checkout_removals
                .insert(target.artifact_id.clone(), target);
        }
        Ok(())
    }

    fn checkout_validate_request<'a>(
        &self,
        plan: &'a StoredPlan,
        project_id: &str,
        fingerprint: &str,
        start_without_receipt: Option<&Caller>,
    ) -> Result<&'a CheckoutPlanData, ProtocolError> {
        let data = plan
            .checkout_removal
            .as_ref()
            .ok_or_else(|| invalid("plan_is_not_checkout_removal"))?;
        if data.public.project_id != project_id
            || data.public.fingerprint != fingerprint
            || plan.predecessor_id.is_some()
        {
            return Err(conflict("checkout_plan_changed"));
        }
        let refresh = start_without_receipt.is_some_and(|caller| plan.can_refresh(caller));
        if !refresh && self.now_ms() > data.public.expires_at_ms {
            return Err(conflict("plan_expired"));
        }
        let independent =
            start_without_receipt.is_some() && data.public.ready && !data.public.atomic;
        if !data.public.blockers.is_empty() && !independent {
            return Err(blocked("plan_has_blockers"));
        }
        let project = project_id.to_owned();
        let revision = self
            .database
            .read(move |connection| {
                Ok(connection
                    .query_row(
                        "SELECT revision FROM projects WHERE project_id=$1",
                        [project],
                        |row| row.get::<_, u64>(0),
                    )
                    .optional()?)
            })
            .map_err(db_error)?;
        if !refresh && revision != Some(data.public.project_revision) {
            return Err(conflict("project_changed"));
        }
        Ok(data)
    }

    /// Request handling binds the immutable reviewed plan and current registry
    /// metadata. Native content/use verification belongs to the admitted worker
    /// immediately before deletion, including after an approval is recorded.
    fn checkout_validate_records(
        &self,
        plan: &StoredPlan,
        data: &CheckoutPlanData,
    ) -> Result<(), ProtocolError> {
        self.database.read(|connection| {
            plan.require_owners(connection)?;
            for target in &data.targets {
                if !target.outputs.is_empty() {
                    target.require_inventory(connection)?;
                }
                let binding=&target.binding;
                let matches=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2 AND repository_id=$3 AND physical_repository_id=$4 AND absolute_path=$5 AND revision=$6 AND protected_role IS NOT DISTINCT FROM $7)",crate::database::params![binding.project_id,binding.worktree_id,binding.repository_id,binding.physical_repository_id,binding.path.to_string_lossy().into_owned(),binding.revision,binding.protected_role],|row|row.get::<_,bool>(0))?;
                if !matches {return Err(DatabaseError::Domain(conflict("checkout_binding_changed")));}
            }
            Ok(())
        }).map_err(db_error)?;
        for original in &plan.records {
            let current = self.record(&original.artifact.artifact_id)?;
            if original.artifact.revision != current.artifact.revision
                || original.fingerprint != current.fingerprint
                || original.resource_key != current.resource_key
                || current.artifact.protected
            {
                return Err(conflict("artifact_changed"));
            }
        }
        Ok(())
    }

    fn checkout_approval_for_start(
        &self,
        data: &CheckoutPlanData,
        request: &checkout::Start,
        recovery: bool,
    ) -> Result<bool, ProtocolError> {
        if !data.public.requires_approval {
            if request.approval_receipt_id.is_some() {
                return Err(conflict("approval_receipt_target_changed"));
            }
            return Ok(false);
        }
        if request.approval_receipt_id.is_none() && data.public.ready && !data.public.atomic {
            return Ok(false);
        }
        let id = request
            .approval_receipt_id
            .as_deref()
            .ok_or_else(|| blocked("exact_data_loss_approval_required"))?;
        let sequence = id
            .strip_prefix("ca")
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| invalid("approval_receipt_invalid"))?;
        let value=self.database.read(move |connection|Ok(connection.query_row("SELECT change_json FROM storage_changes WHERE sequence=$1 AND kind='checkout_loss_approved'",[sequence],|row|row.get::<_,String>(0)).optional()?)).map_err(db_error)?.ok_or_else(||blocked("approval_receipt_not_found"))?;
        let approval: StoredApproval = parse(&value)?;
        if approval.receipt.project_id != request.project_id
            || approval.receipt.plan_id != request.plan_id
            || approval.receipt.fingerprint != request.fingerprint
            || approval.receipt.effect != data.public.effect
        {
            return Err(conflict("approval_receipt_target_changed"));
        }
        if !recovery && self.now_ms() > approval.receipt.expires_at_ms {
            return Err(conflict("approval_receipt_expired"));
        }
        Ok(true)
    }

    fn checkout_prior_approval(
        &self,
        actor: &str,
        key: &str,
    ) -> Result<Option<StoredApproval>, ProtocolError> {
        let actor = actor.to_owned();
        let key = key.to_owned();
        let value=self.database.read(move |connection|Ok(connection.query_row("SELECT change_json FROM storage_changes WHERE kind='checkout_loss_approved' AND actor=$1 AND change_json->>'idempotency_key'=$2 ORDER BY sequence LIMIT 1",crate::database::params![actor,key],|row|row.get::<_,String>(0)).optional()?)).map_err(db_error)?;
        value.map(|value| parse(&value)).transpose()
    }

    fn checkout_consent(
        &self,
        caller: &Caller,
        request: &checkout::Approve,
        data: &CheckoutPlanData,
    ) -> Result<Option<String>, ProtocolError> {
        // Security assumptions grant authenticated Console administrators the
        // action itself. Local agent identity is never substituted for a human.
        if caller.via_edge && caller.identity.is_some() {
            let identity = caller.identity.clone().unwrap_or_default();
            let administrator = self
                .database
                .read(move |connection| {
                    Ok(connection
                        .query_row(
                            "SELECT administrator FROM users WHERE email=$1",
                            [identity],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .is_some_and(|value| value != 0))
                })
                .map_err(db_error)?;
            if administrator {
                return Ok(None);
            }
            return Err(ProtocolError::new(
                devcoordinator2_api::ErrorCode::PermissionDenied,
                "checkout loss approval requires Console administrator",
            ));
        }
        let decision = request
            .consent_decision_id
            .clone()
            .ok_or_else(|| blocked("recorded_human_consent_required"))?;
        // Same-owner agents may record the actual user's exact instruction.
        // The structured citation is trusted provenance, not an assertion that
        // this server independently authenticated a foreign chat message.
        let project = data.public.project_id.clone();
        let plan = request.plan_id.clone();
        let fingerprint = request.fingerprint.clone();
        let note=self.database.read(move |connection| {
            Ok(connection.query_row("SELECT d.technical_note FROM decisions d JOIN project_repository_memberships m ON m.physical_repository_id=d.repository_id WHERE m.project_id=$1 AND d.decision_id=$2 AND d.superseded_by IS NULL",crate::database::params![project,decision],|row|row.get::<_,Option<String>>(0)).optional()?.flatten())
        }).map_err(db_error)?.and_then(|note|serde_json::from_str::<serde_json::Value>(&note).ok()).ok_or_else(||blocked("recorded_human_consent_not_bound_to_plan"))?;
        let source = note
            .get("user_consent_source")
            .and_then(serde_json::Value::as_str)
            .filter(|source| {
                !source.is_empty()
                    && source.len() <= 512
                    && source.contains(':')
                    && !source.chars().any(char::is_whitespace)
            });
        if note.get("kind").and_then(serde_json::Value::as_str)
            != Some("project_checkout_data_loss_consent")
            || note.get("project_id").and_then(serde_json::Value::as_str)
                != Some(data.public.project_id.as_str())
            || note.get("plan_id").and_then(serde_json::Value::as_str) != Some(plan.as_str())
            || note.get("fingerprint").and_then(serde_json::Value::as_str)
                != Some(fingerprint.as_str())
            || note.get("effect").and_then(serde_json::Value::as_str)
                != Some(data.public.effect.as_str())
            || source.is_none()
        {
            return Err(blocked("recorded_human_consent_not_bound_to_plan"));
        }
        Ok(source.map(str::to_owned))
    }

    fn checkout_integration(
        &self,
        binding: &CheckoutBinding,
    ) -> Result<Option<IntegrationProof>, ProtocolError> {
        self.database
            .read(|connection| Self::checkout_integration_in(connection, binding))
            .map_err(db_error)
    }

    fn checkout_integration_in(
        connection: &crate::database::Connection,
        binding: &CheckoutBinding,
    ) -> Result<Option<IntegrationProof>, DatabaseError> {
        let value = connection
            .query_row(
                "SELECT change_json->>'proof' FROM storage_changes
             WHERE kind='checkout_integration_verified' AND change_json->>'repository_id'=$1
               AND change_json->>'branch_name'=$2 ORDER BY sequence DESC LIMIT 1",
                crate::database::params![binding.physical_repository_id, binding.branch_name],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        value
            .map(|value| parse(&value))
            .transpose()
            .map_err(DatabaseError::Domain)
    }
}
