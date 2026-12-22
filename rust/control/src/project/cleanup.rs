//! The Project Explorer's exact checkout lifecycle bridge. Storage owns every
//! cleanup job and irreversible effect; projects retain intent and history.
use super::*;
use crate::repository;
use crate::storage::lifecycle::{BoundCheckout, CheckoutBinding, IntegrationProof};
use devcoordinator2_api::project::cleanup as removal;
use devcoordinator2_api::storage as storage_api;
use std::path::PathBuf;

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A start or cancellation may already have taken effect when receipt
/// verification fails. Only the original job can establish the outcome.
pub(crate) fn unconfirmed_receipt(error: ProtocolError, job_id: Option<&str>) -> ProtocolError {
    use devcoordinator2_api::recovery::{Action, Guidance, RecoveryOption};
    let mut guidance = Guidance::transient(
        "Checkout removal is unconfirmed. Keep the original plan and do not repeat a start or cancellation.",
        "checkout_removal_unconfirmed",
    );
    guidance.waitable = false;
    let (operation, effect) = if job_id.is_some() {
        (
            "project.checkout.remove.job",
            "Check the same project and job after recovery. Verify fully_removed and the matching receipt_id for each checkout before retiring a branch.",
        )
    } else {
        (
            "storage.history",
            "Page through storage.history without an artifact filter as a trusted local caller or administrator. Match the cleanup job by the original plan_id and caller. Verify that exact job with project.checkout.remove.job. Leave ambiguous results unresolved.",
        )
    };
    guidance.options.push(RecoveryOption {
        id: "inspect-checkout-removal".into(),
        action: Action::Inspect,
        operation: Some(operation.into()),
        effect: effect.into(),
        target: job_id
            .filter(|id| {
                id.strip_prefix("sj")
                    .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .map(str::to_owned),
        cost: None,
        risk: None,
        prerequisites: vec![],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

/// Proof issued only after an exact storage item receipt, path absence and Git
/// metadata absence agree. Remote branch retirement cannot accept a request
/// flag or a deserialized assertion in its place.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedCheckoutRemoval {
    repository_id: String,
    worktree_id: String,
    branch_name: String,
    head_sha: String,
    receipt_id: String,
    approved_unpreserved_git_history: Vec<String>,
}

impl VerifiedCheckoutRemoval {
    pub(crate) fn repository_id(&self) -> &str {
        &self.repository_id
    }
    pub(crate) fn worktree_id(&self) -> &str {
        &self.worktree_id
    }
    pub(crate) fn branch_name(&self) -> &str {
        &self.branch_name
    }
    pub(crate) fn head_sha(&self) -> &str {
        &self.head_sha
    }
    pub(crate) fn receipt_id(&self) -> &str {
        &self.receipt_id
    }
    pub(crate) fn approved_unpreserved_git_history(&self) -> &[String] {
        &self.approved_unpreserved_git_history
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LocalBranchRetirement {
    pub repository_id: String,
    pub branch_name: String,
    pub removed_head_sha: String,
    pub cleanup_receipt_id: String,
    pub receipt_id: String,
}

/// Only a trusted local request can carry an unchanged selection through
/// unrelated edits while the worker is still observing it. This digest is
/// private to the queued request. It cannot authorize execution or approval.
/// The worker recomputes it under the project lock before *first* issuance.
pub(crate) fn local_review_witness(
    connection: &Connection,
    request: &removal::Plan,
    bindings: &[CheckoutBinding],
    paths: &BTreeMap<String, (String, bool)>,
    uid: u32,
) -> Result<Option<String>, DatabaseError> {
    let ids = request
        .targets
        .iter()
        .map(|target| &target.worktree_id)
        .collect::<Vec<_>>();
    let (count, projection) = selection_snapshot(connection, &request.project_id, &ids)?;
    if count != ids.len() as i64 {
        return Ok(None);
    }
    let input = json(&(
        "checkout-local-v1",
        uid,
        request,
        bindings,
        paths,
        projection,
    ))?;
    Ok(Some(crate::storage::hash(input.as_bytes())))
}

fn selection_snapshot(
    connection: &Connection,
    project_id: &str,
    ids: &[&String],
) -> Result<(i64, String), DatabaseError> {
    // Compare configuration and exact operator-owned metadata, leaving out
    // refresh timestamps, estimates and unrelated branches/checkouts. Check
    // both the logical source and the actual Git owner (also for archived clones).
    // project_branches.head may be from a different physical clone.
    connection.query_row(
        "WITH selected AS (
             SELECT c.worktree_id, jsonb_build_array(
                 c.repository_id,c.physical_repository_id,c.absolute_path,c.role,c.protected_role,
                 c.revision,c.lifecycle,c.task_id,c.branch_id,c.branch_name,c.head,c.exists_on_disk,
                 c.dirty,c.registration_state,c.record_json->'deployment_references',
                 b.branch_id,b.revision,b.lifecycle,b.remote_head,b.remote_present,
                 local_observation.head,local_observation.upstream,local_observation.local_present,
                 r.root_path,r.registered_by_uid,r.archived_at,r.merged_into_repository_id,
                 logical.root_path,logical.registered_by_uid,logical.archived_at,logical.merged_into_repository_id,
                 w.repository_id,w.worktree_path,primary_copy.absolute_path,
                 EXISTS(SELECT 1 FROM project_repository_memberships m
                         WHERE m.physical_repository_id=c.physical_repository_id AND m.project_id<>c.project_id),
                 EXISTS(SELECT 1 FROM project_checkouts x
                         WHERE x.absolute_path=c.absolute_path AND x.project_id<>c.project_id)
             ) AS facts
             FROM project_checkouts c
             JOIN project_repository_memberships USING(project_id,repository_id,physical_repository_id)
             JOIN project_sources s USING(project_id,repository_id)
             JOIN repositories r ON r.repository_id=c.physical_repository_id
             JOIN repositories logical ON logical.repository_id=c.repository_id
             LEFT JOIN worktrees w ON w.worktree_id=c.worktree_id
             LEFT JOIN project_checkouts primary_copy ON primary_copy.project_id=c.project_id
                 AND primary_copy.worktree_id=s.primary_checkout_id
             LEFT JOIN project_branches b ON b.project_id=c.project_id AND b.repository_id=c.repository_id
                 AND b.branch_name=c.branch_name
             LEFT JOIN project_branch_observations local_observation
                 ON local_observation.project_id=c.project_id AND local_observation.branch_id=b.branch_id
                 AND local_observation.physical_repository_id=c.physical_repository_id
             WHERE c.project_id=$1 AND c.worktree_id IN (SELECT jsonb_array_elements_text($2::jsonb))
               AND (c.branch_id IS NULL OR c.branch_id=b.branch_id)
         )
         SELECT (SELECT count(*) FROM selected), jsonb_build_array(
             p.name,p.slug,p.created_at,
             (SELECT jsonb_agg(jsonb_build_array(root_id,kind,label,absolute_path) ORDER BY root_id)
                FROM project_roots WHERE project_id=p.project_id),
             (SELECT jsonb_agg(jsonb_build_array(repository_id,name,github_url,default_branch,primary_checkout_id)
                               ORDER BY repository_id) FROM project_sources WHERE project_id=p.project_id),
             (SELECT jsonb_agg(jsonb_build_array(repository_id,physical_repository_id) ORDER BY physical_repository_id)
                FROM project_repository_memberships WHERE project_id=p.project_id),
             (SELECT jsonb_agg(jsonb_build_array(worktree_id,facts) ORDER BY worktree_id) FROM selected)
         )::text FROM projects p WHERE p.project_id=$1",
        params![project_id, json(&ids)?],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    ).map_err(Into::into)
}

/// Bind each selected checkout to the same project settings and ownership
/// facts used for local review. A changed sibling cannot authorize this copy
/// or invalidate a separate group. Keep the comparison private to storage.
pub(crate) fn checkout_witnesses(
    connection: &Connection,
    project_id: &str,
    ids: &[&String],
) -> Result<BTreeMap<String, String>, DatabaseError> {
    let (_, projection) = selection_snapshot(connection, project_id, ids)?;
    let invalid = || DatabaseError::Domain(conflict("project_changed"));
    let mut facts: Vec<serde_json::Value> =
        serde_json::from_str(&projection).map_err(|_| invalid())?;
    let selected = facts.pop().ok_or_else(invalid)?;
    let mut hashes = BTreeMap::new();
    if !selected.is_null() {
        let settings = crate::storage::hash(json(&(project_id, facts))?.as_bytes());
        for row in selected.as_array().ok_or_else(invalid)? {
            let id = row.get(0).and_then(|id| id.as_str()).ok_or_else(invalid)?;
            let digest = crate::storage::hash(json(&(&settings, row))?.as_bytes());
            if hashes.insert(id.to_owned(), digest).is_some() {
                return Err(invalid());
            }
        }
    }
    Ok(hashes)
}

impl ProjectService {
    pub fn checkout_remove_plan(
        &self,
        request: removal::Plan,
        caller: &Caller,
    ) -> Result<removal::ReviewJob, ProtocolError> {
        validate_id(&request.project_id)?;
        if request.targets.is_empty() || request.targets.len() > 200 {
            return Err(invalid("select between 1 and 200 exact checkouts"));
        }
        let scope = self.scope(caller)?;
        if request.include_absolute_paths && !scope.admin {
            return Err(denied(
                "absolute checkout paths require administrator access",
            ));
        }
        let mut seen = BTreeSet::new();
        for target in &request.targets {
            validate_id(&target.worktree_id)?;
            if let Some(id) = &target.retained_ignored_copy {
                if !caller.is_local() || caller.via_edge {
                    return Err(denied("retained copies require a trusted local review"));
                }
                if !crate::storage::lifecycle::valid_copy_id(id) {
                    return Err(invalid(
                        "supply the private copy's 32 lowercase hexadecimal digits, without a path",
                    ));
                }
            }
            if !seen.insert(target.worktree_id.clone()) {
                return Err(invalid("checkout selection contains duplicates"));
            }
        }
        let (bindings,paths,local_witness)=self.database.read_transaction(|connection| {
            connection.execute_batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")?;
            let revision:u64=connection.query_row("SELECT revision FROM projects WHERE project_id=$1",[&request.project_id],|row|row.get(0)).optional()?.ok_or_else(||DatabaseError::Domain(missing("project is not registered")))?;
            if revision!=request.expected_project_revision {return Err(DatabaseError::Domain(conflict("project changed; refresh before removing checkouts")));}
            let roots=connection.prepare("SELECT absolute_path FROM project_roots WHERE project_id=$1 ORDER BY length(absolute_path) DESC,root_id")?.query_map([&request.project_id],|row|row.get::<_,String>(0))?.collect::<crate::database::Result<Vec<_>>>()?.into_iter().map(PathBuf::from).collect::<Vec<_>>();
            let mut bindings=Vec::new();let mut paths=BTreeMap::new();
            for target in &request.targets {
                let binding=connection.query_row("SELECT c.repository_id,c.physical_repository_id,c.absolute_path,c.protected_role,c.lifecycle,c.branch_name,c.task_id,c.revision,r.root_path,p.absolute_path FROM project_checkouts c JOIN repositories r ON r.repository_id=c.physical_repository_id JOIN project_sources s ON s.project_id=c.project_id AND s.repository_id=c.repository_id LEFT JOIN project_checkouts p ON p.project_id=s.project_id AND p.worktree_id=s.primary_checkout_id WHERE c.project_id=$1 AND c.worktree_id=$2",params![request.project_id,target.worktree_id],|row|Ok(CheckoutBinding {
                    retained_ignored_copy:target.retained_ignored_copy.clone(),
                    project_id:request.project_id.clone(),repository_id:row.get(0)?,physical_repository_id:row.get(1)?,path:PathBuf::from(row.get::<_,String>(2)?),protected_role:row.get(3)?,lifecycle:row.get(4)?,branch_name:row.get(5)?,task_id:row.get(6)?,revision:row.get(7)?,canonical_path:PathBuf::from(row.get::<_,String>(8)?),primary_path:PathBuf::from(row.get::<_,Option<String>>(9)?.unwrap_or(row.get::<_,String>(8)?)),worktree_id:target.worktree_id.clone(),
                })).optional()?.ok_or_else(||DatabaseError::Domain(missing("selected checkout is not registered in this project")))?;
                if !scope.edits(&binding.physical_repository_id) {return Err(DatabaseError::Domain(denied("checkout removal requires operator access to every selected source")));}
                if binding.revision!=target.expected_revision {return Err(DatabaseError::Domain(conflict("selected checkout changed; refresh before removing it")));}
                let display=if request.include_absolute_paths {(binding.path.to_string_lossy().into_owned(),true)} else {
                    let relative=roots.iter().find_map(|root|binding.path.strip_prefix(root).ok().filter(|relative|!relative.as_os_str().is_empty()));
                    let path=relative.map(|relative|relative.to_string_lossy().into_owned()).unwrap_or_else(||binding.path.file_name().unwrap_or_default().to_string_lossy().into_owned());
                    (path,false)
                };
                paths.insert(binding.worktree_id.clone(),display);
                bindings.push(binding);
            }
            let local_witness = if caller.is_local() && !caller.via_edge {
                local_review_witness(connection, &request, &bindings, &paths, caller.uid)?
            } else {
                None
            };
            Ok((bindings,paths,local_witness))
        }).map_err(database_error)?;
        let target_count = bindings.len() as u32;
        let review = crate::storage::lifecycle::CheckoutReviewRequest {
            plan: request.clone(),
            bindings,
            paths,
            local_witness,
            progress: removal::ReviewProgress {
                targets_total: target_count,
                ..Default::default()
            },
        };
        let job = self
            .cleanup_storage()?
            .queue_checkout_review(review, caller)?;
        self.checkout_remove_plan_status(
            removal::JobReference {
                project_id: request.project_id,
                job_id: job.job_id,
            },
            caller,
        )
    }

    /// Both pending and complete reviews retain the exact project/source
    /// authorization. A job ID never grants access through a different project.
    pub fn checkout_remove_plan_status(
        &self,
        request: removal::JobReference,
        caller: &Caller,
    ) -> Result<removal::ReviewJob, ProtocolError> {
        let (mut job, review) = self.checkout_authorize_review(&request, caller)?;
        job.populate_recovery();
        let plan = if matches!(job.state, storage_api::JobState::Completed) {
            let stored = self.cleanup_storage()?.stored_plan(
                job.plan_id
                    .as_deref()
                    .ok_or_else(|| invalid("checkout_review_plan_missing"))?,
            )?;
            let data = stored
                .checkout_removal
                .ok_or_else(|| invalid("checkout_review_plan_missing"))?;
            self.checkout_authorize_plan(&request.project_id, &data.public.plan_id, caller, false)?;
            Some(data.public)
        } else {
            None
        };
        let mut progress = review.progress;
        // A live wait is sampled only after authorization. Never persist a
        // sampled wait in the immutable selection or replay it after restart.
        if matches!(
            job.state,
            storage_api::JobState::Queued | storage_api::JobState::Running
        ) {
            let storage = self.cleanup_storage()?;
            progress.wait = storage.checkout_review_wait(&job.job_id)?;
            if matches!(job.state, storage_api::JobState::Queued) {
                progress.phase = Some("queued".into());
                progress.wait.get_or_insert_with(|| removal::ReviewWait {
                    reason: "worker_dispatch".into(),
                    elapsed_ms: storage.now_ms().saturating_sub(job.created_at_ms),
                    resumes_when: "The storage worker picks up this review".into(),
                });
            }
        }
        Ok(removal::ReviewJob {
            project_id: request.project_id,
            job,
            progress,
            plan,
        })
    }

    pub fn checkout_remove_plan_cancel(
        &self,
        request: removal::JobReference,
        caller: &Caller,
    ) -> Result<removal::ReviewJob, ProtocolError> {
        // Authorize the original request before any cancellation write.
        let (job, _) = self.checkout_authorize_review(&request, caller)?;
        if matches!(
            job.state,
            storage_api::JobState::Queued
                | storage_api::JobState::Running
                | storage_api::JobState::Cancelling
        ) {
            self.cleanup_storage()?.cancel(
                storage_api::JobReference {
                    job_id: request.job_id.clone(),
                },
                caller,
            )?;
        }
        self.checkout_remove_plan_status(request, caller)
    }

    fn checkout_authorize_review(
        &self,
        request: &removal::JobReference,
        caller: &Caller,
    ) -> Result<
        (
            storage_api::Job,
            crate::storage::lifecycle::CheckoutReviewRequest,
        ),
        ProtocolError,
    > {
        validate_id(&request.project_id)?;
        validate_id(&request.job_id)?;
        let (job, review) = self.cleanup_storage()?.checkout_review(&request.job_id)?;
        if review.plan.project_id != request.project_id
            || review
                .bindings
                .iter()
                .any(|binding| binding.project_id != request.project_id)
        {
            return Err(missing("checkout review is not registered in this project"));
        }
        let scope = self.scope(caller)?;
        if review.plan.include_absolute_paths && !scope.admin {
            return Err(denied(
                "absolute checkout paths require administrator access",
            ));
        }
        if review.bindings.is_empty()
            || review
                .bindings
                .iter()
                .any(|binding| !scope.edits(&binding.physical_repository_id))
        {
            return Err(denied(
                "checkout review requires operator access to every selected source",
            ));
        }
        self.database.read(|connection| {
            for binding in &review.bindings {
                let member=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_repository_memberships WHERE project_id=$1 AND repository_id=$2 AND physical_repository_id=$3)",params![request.project_id,binding.repository_id,binding.physical_repository_id],|row|row.get::<_,bool>(0))?;
                if !member {return Err(DatabaseError::Domain(missing("checkout review source is no longer registered in this project")));}
            }
            Ok(())
        }).map_err(database_error)?;
        Ok((job, review))
    }

    pub fn checkout_remove_approve(
        &self,
        request: removal::Approve,
        caller: &Caller,
    ) -> Result<removal::ApprovalReceipt, ProtocolError> {
        self.checkout_authorize_plan(&request.project_id, &request.plan_id, caller, true)?;
        self.cleanup_storage()?.checkout_approve(request, caller)
    }

    pub fn checkout_remove_start(
        &self,
        request: removal::Start,
        caller: &Caller,
    ) -> Result<removal::RemovalJob, ProtocolError> {
        self.checkout_authorize_plan(&request.project_id, &request.plan_id, caller, false)?;
        let job = self
            .cleanup_storage()?
            .checkout_start(request.clone(), caller)?;
        self.checkout_remove_job(
            removal::JobReference {
                project_id: request.project_id,
                job_id: job.job_id,
            },
            caller,
        )
    }

    pub fn checkout_remove_job(
        &self,
        request: removal::JobReference,
        caller: &Caller,
    ) -> Result<removal::RemovalJob, ProtocolError> {
        let storage = self.cleanup_storage()?;
        let (job, data) = storage.checkout_job(&request.project_id, &request.job_id)?;
        self.checkout_authorize_plan(&request.project_id, &data.public.plan_id, caller, false)?;
        let absent = storage
            .checkout_absences(&request.project_id, &job, &data.targets)
            .map_err(|error| {
                if error.code == ErrorCode::StorageUnavailable
                    && error.message == "git_observation_unavailable"
                {
                    unconfirmed_receipt(error, Some(&job.job_id))
                } else {
                    error
                }
            })?;
        // Polling a running batch must not advance its own reviewed
        // project revision while another exact item is being checked.
        let terminal = matches!(
            job.state,
            storage_api::JobState::Completed
                | storage_api::JobState::Partial
                | storage_api::JobState::Cancelled
                | storage_api::JobState::Failed
        );
        let mut targets = Vec::new();
        for target in &data.targets {
            let removed = match absent.get(&target.artifact_id) {
                Some(observation) if terminal && !observation.recorded => {
                    let owner = observation.repository.execution_uid;
                    self.checkout_record_removed(target, &job, owner)?
                        || storage.checkout_recorded(&job, target, owner)?
                }
                Some(_) => true,
                None => false,
            };
            let removed = removed && self.checkout_outputs_confirmed(target, &job, terminal)?;
            targets.push(removal::CheckoutResult {
                worktree_id: target.binding.worktree_id.clone(),
                artifact_id: target.artifact_id.clone(),
                fully_removed: removed,
                task_stays_open: target.observed.task_stays_open,
                receipt_id: removed.then(|| format!("{}:{}", job.job_id, target.artifact_id)),
            });
        }
        Ok(removal::RemovalJob {
            project_id: request.project_id,
            plan_id: data.public.plan_id,
            job,
            targets,
        })
    }

    pub fn checkout_remove_cancel(
        &self,
        request: removal::JobReference,
        caller: &Caller,
    ) -> Result<removal::RemovalJob, ProtocolError> {
        let storage = self.cleanup_storage()?;
        let (_, data) = storage.checkout_job(&request.project_id, &request.job_id)?;
        self.checkout_authorize_plan(&request.project_id, &data.public.plan_id, caller, false)?;
        storage.cancel(
            devcoordinator2_api::storage::JobReference {
                job_id: request.job_id.clone(),
            },
            caller,
        )?;
        self.checkout_remove_job(request, caller)
    }

    pub(crate) fn retire_local_checkout_branch(
        &self,
        project_id: &str,
        physical_repository_id: &str,
        branch_name: &str,
        cleanup: &VerifiedCheckoutRemoval,
        caller: &Caller,
    ) -> Result<LocalBranchRetirement, ProtocolError> {
        let scope = self.scope(caller)?;
        if !scope.edits(physical_repository_id) {
            return Err(denied("local branch retirement requires operator access"));
        }
        if cleanup.branch_name() != branch_name {
            return Err(conflict("local cleanup receipt belongs to another branch"));
        }
        let (root,uid,source,remaining)=self.database.read(|connection| {
            let member=connection.query_row("SELECT r.root_path,r.registered_by_uid,m.repository_id FROM project_repository_memberships m JOIN repositories r ON r.repository_id=m.physical_repository_id WHERE m.project_id=$1 AND m.physical_repository_id=$2",params![project_id,physical_repository_id],|row|Ok((PathBuf::from(row.get::<_,String>(0)?),row.get::<_,u32>(1)?,row.get::<_,String>(2)?))).optional()?.ok_or_else(||DatabaseError::Domain(missing("project source is not registered")))?;
            let remaining=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_checkouts WHERE project_id=$1 AND physical_repository_id=$2 AND branch_name=$3 AND exists_on_disk IS DISTINCT FROM false)",params![project_id,physical_repository_id,branch_name],|row|row.get::<_,bool>(0))?;
            Ok((member.0,member.1,member.2,remaining))
        }).map_err(database_error)?;
        if source != cleanup.repository_id() {
            return Err(conflict("local cleanup receipt belongs to another source"));
        }
        if remaining {
            return Err(conflict("other local checkouts still use this branch"));
        }
        if branch_name.is_empty() || branch_name.len() > 512 || branch_name.starts_with('-') {
            return Err(invalid("branch name is invalid"));
        }
        if uid == 0 {
            return Err(denied(
                "Git execution requires the registered nonroot owner",
            ));
        }
        let gid = crate::systemd::primary_gid(uid)
            .map_err(|_| denied("registered Git execution owner is unavailable"))?;
        let owner = Some((uid, gid));
        let reference = format!("refs/heads/{branch_name}");
        if root.exists() {
            let valid = repository::run_git_arguments(
                &root,
                owner,
                &["check-ref-format", &reference],
                GIT_TIMEOUT,
            )
            .map_err(|_| invalid("branch reference cannot be verified"))?;
            if !valid.status.success() {
                return Err(invalid("branch reference is invalid"));
            }
            let worktrees = repository::run_git_arguments(
                &root,
                owner,
                &["worktree", "list", "--porcelain", "-z"],
                GIT_TIMEOUT,
            )
            .map_err(|_| invalid("Git worktree users cannot be verified"))?;
            if !worktrees.status.success() {
                return Err(invalid("Git worktree users cannot be verified"));
            }
            let expected = format!("branch {reference}");
            if worktrees
                .stdout
                .split(|byte| *byte == 0)
                .any(|field| field == expected.as_bytes())
            {
                return Err(conflict("a Git checkout still uses this branch"));
            }
            let head = repository::run_git_arguments(
                &root,
                owner,
                &["rev-parse", "--verify", "--quiet", &reference],
                GIT_TIMEOUT,
            )
            .map_err(|_| invalid("local branch identity cannot be verified"))?;
            if head.status.success() {
                if std::str::from_utf8(&head.stdout).ok().map(str::trim) != Some(cleanup.head_sha())
                {
                    return Err(conflict(
                        "local branch changed after the checkout was removed",
                    ));
                }
                verify_branch_reflog_preserved(
                    &root,
                    owner,
                    &reference,
                    cleanup.head_sha(),
                    cleanup.approved_unpreserved_git_history(),
                )?;
                let result = repository::run_git_arguments(
                    &root,
                    owner,
                    &[
                        "update-ref",
                        "--no-deref",
                        "-d",
                        &reference,
                        cleanup.head_sha(),
                    ],
                    GIT_TIMEOUT,
                )
                .map_err(|_| conflict("local branch retirement is unverified"))?;
                if !result.status.success() {
                    return Err(conflict("local branch changed during retirement"));
                }
            } else if head.status.code() != Some(1) {
                return Err(invalid("local branch identity cannot be verified"));
            }
            let absent = repository::run_git_arguments(
                &root,
                owner,
                &["rev-parse", "--verify", "--quiet", &reference],
                GIT_TIMEOUT,
            )
            .map_err(|_| conflict("local branch retirement is unverified"))?;
            if absent.status.success() || absent.status.code() != Some(1) {
                return Err(conflict("local branch retirement is unverified"));
            }
        } else if cleanup.worktree_id().is_empty() {
            return Err(conflict("clone removal is unverified"));
        }
        let receipt = LocalBranchRetirement {
            repository_id: physical_repository_id.into(),
            branch_name: branch_name.into(),
            removed_head_sha: cleanup.head_sha().into(),
            cleanup_receipt_id: cleanup.receipt_id().into(),
            receipt_id: format!(
                "local-branch-{}",
                crate::storage::hash(
                    format!(
                        "{project_id}:{physical_repository_id}:{reference}:{}:{}",
                        cleanup.head_sha(),
                        cleanup.receipt_id()
                    )
                    .as_bytes()
                )
            ),
        };
        let value = serde_json::to_string(&receipt)
            .map_err(|_| invalid("local branch receipt cannot be stored"))?;
        let actor = caller.actor();
        let now = self.cleanup_storage()?.now_ms();
        self.database.transaction(|connection| {
            connection.execute("INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json) SELECT NULL,'checkout_local_branch_retired',$1,$2,$3 WHERE NOT EXISTS(SELECT 1 FROM storage_changes WHERE kind='checkout_local_branch_retired' AND change_json->>'receipt_id'=$4)",params![actor,now as i64,value,receipt.receipt_id])?;
            Ok(())
        }).map_err(database_error)?;
        Ok(receipt)
    }

    pub(crate) fn verified_checkout_removal(
        &self,
        project_id: &str,
        job_id: &str,
        worktree_id: &str,
    ) -> Result<VerifiedCheckoutRemoval, ProtocolError> {
        let storage = self.cleanup_storage()?;
        let (job, data) = storage.checkout_job(project_id, job_id)?;
        let target = data
            .targets
            .iter()
            .find(|target| target.binding.worktree_id == worktree_id)
            .ok_or_else(|| missing("checkout removal receipt is not for this checkout"))?;
        let absent = storage.checkout_absences(project_id, &job, std::slice::from_ref(target))?;
        if !absent
            .get(&target.artifact_id)
            .is_some_and(|item| item.recorded)
            || !self.checkout_outputs_confirmed(target, &job, true)?
        {
            return Err(conflict("local checkout removal is not verified"));
        }
        Ok(VerifiedCheckoutRemoval {
            repository_id: target.binding.repository_id.clone(),
            worktree_id: worktree_id.into(),
            branch_name: target.observed.branch_name.clone().ok_or_else(|| {
                invalid("detached checkouts do not authorize remote branch retirement")
            })?,
            head_sha: target
                .observed
                .head
                .clone()
                .ok_or_else(|| invalid("checkout head is unavailable"))?,
            receipt_id: format!("{}:{}", job.job_id, target.artifact_id),
            // A cleanup receipt can exist only after checkout_start accepted
            // the exact approval bound to this plan and fingerprint. Carry
            // the reviewed history identifiers into branch retirement so the
            // later ref deletion can accept only this approved loss.
            approved_unpreserved_git_history: target.observed.unpreserved_git_history.clone(),
        })
    }

    /// Only an unforgeable proof returned by the GitHub adapter can establish
    /// squash equivalence; plain branch metadata can never grant it.
    pub(crate) fn record_checkout_integration_from_refresh(
        &self,
        project_id: &str,
        repository_id: &str,
        proof: &github::GithubIntegrationProof,
        actor: &str,
    ) -> Result<(), ProtocolError> {
        if !proof.is_fresh() {
            return Err(conflict("integration evidence expired; refresh it"));
        }
        let (root,uid,url)=self.database.read(|connection|Ok(connection.query_row("SELECT r.root_path,r.registered_by_uid,s.github_url FROM repositories r JOIN project_repository_memberships m ON m.physical_repository_id=r.repository_id JOIN project_sources s ON s.project_id=m.project_id AND s.repository_id=m.repository_id WHERE m.project_id=$1 AND r.repository_id=$2",params![project_id,repository_id],|row|Ok((PathBuf::from(row.get::<_,String>(0)?),row.get::<_,u32>(1)?,row.get::<_,Option<String>>(2)?))).optional()?)).map_err(database_error)?.ok_or_else(||missing("project source is not registered"))?;
        if !url
            .as_deref()
            .and_then(|url| github::GitHubRepository::from_url(url).ok())
            .is_some_and(|source| same_github_source(&source, proof.repository()))
        {
            return Err(conflict(
                "integration evidence belongs to another GitHub source",
            ));
        }
        if uid == 0 {
            return Err(denied(
                "Git execution requires the registered nonroot owner",
            ));
        }
        let gid = crate::systemd::primary_gid(uid)
            .map_err(|_| denied("registered Git execution owner is unavailable"))?;
        let owner = Some((uid, gid));
        let remote = repository::run_git_arguments(
            &root,
            owner,
            &["remote", "get-url", "--", "origin"],
            GIT_TIMEOUT,
        )
        .map_err(|_| invalid("source remote identity is unavailable"))?;
        if !remote.status.success() {
            return Err(invalid("source remote identity is unavailable"));
        }
        let remote_text = std::str::from_utf8(&remote.stdout)
            .map_err(|_| invalid("source remote identity is unavailable"))?
            .trim();
        let remote_source = if let Some(path) = remote_text.strip_prefix("git@github.com:") {
            github::GitHubRepository::from_url(&format!("https://github.com/{path}"))
        } else if let Some(path) = remote_text.strip_prefix("ssh://git@github.com/") {
            github::GitHubRepository::from_url(&format!("https://github.com/{path}"))
        } else {
            github::GitHubRepository::from_url(remote_text)
        }
        .map_err(|_| invalid("source remote does not match the verified GitHub repository"))?;
        if !same_github_source(&remote_source, proof.repository()) {
            return Err(conflict("source remote changed since GitHub verification"));
        }
        let observed = time::OffsetDateTime::parse(
            proof.observed_at(),
            &time::format_description::well_known::Rfc3339,
        )
        .map_err(|_| invalid("integration observation time is invalid"))?;
        let verified_at_ms = u64::try_from(observed.unix_timestamp_nanos() / 1_000_000)
            .map_err(|_| invalid("integration observation time is invalid"))?;
        let now = self.cleanup_storage()?.now_ms();
        if verified_at_ms > now.saturating_add(1_000)
            || now.saturating_sub(verified_at_ms) > crate::storage::SAFETY_FRESH_MS
        {
            return Err(conflict("integration evidence expired; refresh it"));
        }
        let private = IntegrationProof {
            branch_name: proof.branch_name().into(),
            original_head: proof.head_sha().into(),
            merge_commit: proof.merge_commit_sha().into(),
            integration_branch: proof.integration_branch().into(),
            integration_head: proof.integration_head_sha().into(),
            remote_identity: crate::storage::hash(&remote.stdout),
            verified_at_ms,
        };
        let actor = actor.to_owned();
        let repository = repository_id.to_owned();
        let value=serde_json::to_string(&serde_json::json!({"project_id":project_id,"repository_id":repository_id,"branch_name":proof.branch_name(),"proof":private})).map_err(|_|invalid("integration proof cannot be stored"))?;
        self.database.transaction(move |connection| {
            connection.execute("INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json) VALUES(NULL,'checkout_integration_verified',$1,$2,$3)",params![actor,now as i64,value])?;
            connection.execute("INSERT INTO project_events(project_id,repository_id,physical_repository_id,target_id,kind,summary,actor,at) VALUES($1,$2,$3,$4,'integration_verified','The exact feature head is preserved by its verified merge.',$5,$6)",params![project_id,repository,repository_id,proof.branch_name(),actor,timestamp()])?;
            Ok(())
        }).map_err(database_error)
    }

    fn cleanup_storage(&self) -> Result<&StorageService, ProtocolError> {
        self.storage
            .as_ref()
            .ok_or_else(|| invalid("checkout cleanup is unavailable"))
    }

    fn checkout_authorize_plan(
        &self,
        project_id: &str,
        plan_id: &str,
        caller: &Caller,
        admin: bool,
    ) -> Result<(), ProtocolError> {
        validate_id(project_id)?;
        validate_id(plan_id)?;
        let scope = self.scope(caller)?;
        if admin && !scope.admin {
            return Err(denied(
                "checkout loss approval requires administrator access",
            ));
        }
        let plan = self.cleanup_storage()?.stored_plan(plan_id)?;
        let data = plan
            .checkout_removal
            .ok_or_else(|| invalid("plan is not a checkout removal"))?;
        if data.public.project_id != project_id {
            return Err(missing("checkout plan is not registered in this project"));
        }
        if data
            .targets
            .iter()
            .any(|target| !scope.edits(&target.binding.physical_repository_id))
        {
            return Err(denied(
                "checkout removal requires operator access to every selected source",
            ));
        }
        Ok(())
    }

    fn checkout_outputs_confirmed(
        &self,
        target: &BoundCheckout,
        job: &storage_api::Job,
        recorded: bool,
    ) -> Result<bool, ProtocolError> {
        if target.selected_outputs().next().is_none() {
            return Ok(true);
        }
        self.database
            .read(|c| {
                let verified = verified_outputs(c, target, job, recorded)?;
                Ok(verified.len() == target.selected_outputs().count())
            })
            .map_err(database_error)
    }

    fn checkout_record_removed(
        &self,
        target: &BoundCheckout,
        job: &storage_api::Job,
        execution_uid: u32,
    ) -> Result<bool, ProtocolError> {
        let project_id = target.binding.project_id.clone();
        let worktree_id = target.binding.worktree_id.clone();
        let expected_path = target.binding.path.to_string_lossy().into_owned();
        let canonical = target.binding.canonical_path.to_string_lossy().into_owned();
        let revision = target.binding.revision;
        let at = timestamp();
        let actor = format!("storage:{}", job.job_id);
        let repository = target.binding.repository_id.clone();
        let physical = target.binding.physical_repository_id.clone();
        self.database.transaction(move |connection| {
            let changed=connection.execute(
                "UPDATE project_checkouts SET exists_on_disk=false,lifecycle='retired',revision=revision+1,
                    record_json=record_json || jsonb_build_object('exists',false,'lifecycle','retired','can_remove',false,'protection_reasons',jsonb_build_array('already_removed'),'revision',revision+1),
                    updated_at=$1,updated_by=$2 WHERE project_id=$3 AND worktree_id=$4 AND absolute_path=$5
                    AND repository_id=$6 AND physical_repository_id=$7 AND revision=$8
                    AND protected_role IS NULL
                    AND EXISTS (SELECT 1 FROM project_repository_memberships m
                                JOIN repositories r ON r.repository_id=m.physical_repository_id
                                JOIN project_sources s ON s.project_id=m.project_id AND s.repository_id=m.repository_id
                                WHERE m.project_id=$3 AND m.repository_id=$6 AND m.physical_repository_id=$7
                                  AND s.primary_checkout_id IS DISTINCT FROM $4
                                  AND r.root_path=$9 AND r.registered_by_uid=$10)",
                params![at,actor,project_id,worktree_id,expected_path,repository,physical,revision,canonical,execution_uid])?;
            if changed > 0 {
                let verified = verified_outputs(connection, target, job, false)?;
                for output in target.selected_outputs() {
                    if !verified.contains(&output.id) {
                        // A failed or interrupted build removal leaves this
                        // allocation in place until its next measurement.
                        connection.execute("UPDATE project_storage SET allocated_bytes=NULL,measured_at=NULL
                            WHERE project_id=$1 AND worktree_id=$2 AND kind='build' AND artifact_id=$3",
                            params![project_id,worktree_id,output.id])?;
                        continue;
                    }
                    if let Some((id, revision)) = &output.link {
                        let changed = connection.execute(
                            "UPDATE project_checkout_artifacts p SET active=false,revision=p.revision+1,updated_at=$1,updated_by=$2
                             FROM storage_artifacts s
                             WHERE p.project_id=$3 AND p.worktree_id=$4 AND p.artifact_id=$5 AND p.active
                               AND p.association_id=$6 AND p.revision=$7 AND p.ownership='exclusive'
                               AND s.artifact_id=p.artifact_id AND s.removed_at_ms IS NOT NULL
                               AND p.bound_device=s.record_json#>>'{locator,device}'
                               AND p.bound_inode=s.record_json#>>'{locator,inode}'",
                            params![at,actor,project_id,worktree_id,output.id,id,revision])?;
                        if changed != 1 {
                            return Err(conflict("checkout artifact ownership changed").into());
                        }
                    }
                    connection.execute("DELETE FROM project_storage
                        WHERE project_id=$1 AND worktree_id=$2 AND kind='build' AND artifact_id=$3",
                        params![project_id,worktree_id,output.id])?;
                }
                connection.execute("DELETE FROM project_storage WHERE project_id=$1 AND worktree_id=$2 AND kind='source'",
                    params![project_id,worktree_id])?;
                if let Some(key) = &target.common_allocation
                    && target.independent && target.binding.path == target.binding.canonical_path
                    && crate::storage::fs::absent(&target.binding.path.join(".git"))? {
                    connection.execute("DELETE FROM project_storage
                        WHERE project_id=$1 AND physical_repository_id=$2 AND kind='shared' AND accounting_id=$3",
                        params![project_id,physical,key])?;
                }
                connection.execute(
                    "WITH remaining AS MATERIALIZED (
                        SELECT artifact_id,allocated_bytes FROM project_storage
                        WHERE project_id=$1 AND worktree_id=$2 AND kind='build'
                     ), totals AS (
                        SELECT CASE WHEN count(*)=count(allocated_bytes) THEN coalesce(sum(allocated_bytes),0) END AS bytes,
                            coalesce(jsonb_agg(artifact_id ORDER BY artifact_id),'[]'::jsonb) AS ids FROM remaining
                     )
                     UPDATE project_checkouts c SET record_json=c.record_json || jsonb_build_object(
                        'source_bytes',0,'build_bytes',t.bytes,'local_bytes',t.bytes,'artifact_ids',t.ids,
                        'locations',coalesce((
                            SELECT jsonb_agg(location || jsonb_build_object('allocated_bytes',r.allocated_bytes) ORDER BY n)
                            FROM jsonb_array_elements(coalesce(c.record_json->'locations','[]'::jsonb))
                                WITH ORDINALITY AS entry(location,n)
                            JOIN remaining r ON r.artifact_id=location->>'artifact_id'
                        ),'[]'::jsonb))
                     FROM totals t WHERE c.project_id=$1 AND c.worktree_id=$2",
                    params![project_id,worktree_id],
                )?;
                connection.execute("UPDATE projects SET revision=revision+1,updated_at=$1,updated_by=$2 WHERE project_id=$3",params![at,actor,project_id])?;
                connection.execute("INSERT INTO project_events(project_id,repository_id,physical_repository_id,target_id,kind,summary,actor,at) VALUES($1,$2,$3,$4,'checkout_removed','The local checkout and its Git registration were removed; tasks and history were retained.',$5,$6)",params![project_id,repository,physical,worktree_id,actor,at])?;
            }
            Ok(changed > 0)
        }).map_err(database_error)
    }
}

/// A storage observation, a vanished path or a project display row alone
/// cannot authorize retiring a build. Recheck the exact receipt and binding.
fn verified_outputs(
    c: &Connection,
    target: &BoundCheckout,
    job: &storage_api::Job,
    recorded: bool,
) -> Result<BTreeSet<String>, DatabaseError> {
    let mut verified = BTreeSet::new();
    for output in target.selected_outputs() {
        let Some(receipt) = job.receipts.iter().find(|r| {
            r.artifact_id == output.id
                && r.status == "removed"
                && r.removed_at_ms.is_some()
                && (r.code.is_none() || r.code.as_deref() == Some("removed_shared_reference"))
        }) else {
            continue;
        };
        let Some((raw, removed_at)) = c
            .query_row(
                "SELECT record_json,removed_at_ms FROM storage_artifacts
             WHERE artifact_id=$1 AND removed_at_ms IS NOT NULL",
                [&output.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
            )
            .optional()?
        else {
            continue;
        };
        let record: crate::storage::model::Record = from_json(&raw)?;
        if record.artifact.artifact_id != output.id
            || record.artifact.repository_id.as_ref()
                != Some(&target.binding.physical_repository_id)
            || record.locator != output.locator
            || record.artifact.revision <= output.revision
            || record.artifact.removed_at_ms != Some(removed_at)
            || (receipt.removed_at_ms != Some(removed_at)
                && !(output.disposition == removal::ArtifactDisposition::RemoveWithCheckout
                    && receipt.removed_at_ms.is_some_and(|at| removed_at < at)))
            || !crate::storage::fs::absent(output.path()?)?
        {
            continue;
        }
        if recorded && let Some((id,revision)) = &output.link
            && !c.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_checkout_artifacts p
                 JOIN storage_artifacts s USING(artifact_id) WHERE p.project_id=$1 AND p.worktree_id=$2
                 AND p.artifact_id=$3 AND p.association_id=$4 AND p.revision=$5 AND NOT p.active
                 AND p.updated_by=$6 AND p.bound_device=s.record_json#>>'{locator,device}'
                 AND p.bound_inode=s.record_json#>>'{locator,inode}')",
                 params![target.binding.project_id,target.binding.worktree_id,output.id,id,
                    revision.saturating_add(1),format!("storage:{}",job.job_id)],|r|r.get::<_,bool>(0))? {
            continue;
        }
        verified.insert(output.id.clone());
    }
    Ok(verified)
}

/// Deleting a ref also deletes its own reflog. Prove those commits are still
/// reachable through retained refs before the existing compare-and-swap delete.
fn verify_branch_reflog_preserved(
    root: &Path,
    owner: Option<(u32, u32)>,
    reference: &str,
    current_head: &str,
    approved_unpreserved_git_history: &[String],
) -> Result<(), ProtocolError> {
    let observe = |arguments: &[&str]| {
        let result = repository::run_git_arguments_complete(
            root,
            owner,
            arguments,
            GIT_TIMEOUT,
            1024 * 1024,
        )
        .map_err(|_| conflict("local branch history cannot be completely inspected"))?;
        if !result.status.success() || !result.stderr.is_empty() {
            return Err(conflict(
                "local branch history cannot be completely inspected",
            ));
        }
        Ok(result.stdout)
    };
    let reflog_arguments = [
        "--no-optional-locks",
        "-c",
        "core.hooksPath=/dev/null",
        "reflog",
        "show",
        "--format=%H%x00%gD%x00%gs",
        reference,
    ];
    let before = observe(&reflog_arguments)?;
    let log_name = format!("logs/{reference}");
    let location = observe(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        &log_name,
    ])?;
    let location = std::str::from_utf8(&location)
        .map_err(|_| conflict("local branch history cannot be completely inspected"))?
        .trim();
    let log_path = PathBuf::from(location);
    if !log_path.is_absolute() {
        return Err(conflict(
            "local branch history cannot be completely inspected",
        ));
    }
    let read_raw = || -> Result<(Option<String>, Vec<String>), ProtocolError> {
        match std::fs::symlink_metadata(&log_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((None, Vec::new()));
            }
            Err(_) => {
                return Err(conflict(
                    "local branch history cannot be completely inspected",
                ));
            }
            Ok(_) => {}
        }
        let mut cursor = crate::storage::fs::CheckoutIndexCursor::new_reflog(&log_path)
            .map_err(|_| conflict("local branch history cannot be completely inspected"))?;
        let started = std::time::Instant::now();
        loop {
            if cursor.bytes_hashed() > 1024 * 1024 || started.elapsed() > GIT_TIMEOUT {
                return Err(conflict(
                    "local branch history cannot be completely inspected",
                ));
            }
            if let Some(digest) = cursor
                .step(256 * 1024, std::time::Duration::from_millis(25))
                .map_err(|_| conflict("local branch history cannot be completely inspected"))?
            {
                return Ok((digest, cursor.reflog_roots()));
            }
        }
    };
    let (raw_fingerprint, roots) = read_raw()?;
    if raw_fingerprint.is_none() && !before.is_empty() {
        return Err(conflict(
            "local branch history cannot be completely inspected",
        ));
    }
    let mut tips = roots.into_iter().collect::<BTreeSet<_>>();
    tips.insert(current_head.to_owned());
    let exclusion = format!("--exclude={reference}");
    let mut arguments = vec![
        "--no-optional-locks",
        "-c",
        "core.hooksPath=/dev/null",
        "rev-list",
        "--max-count=4097",
    ];
    arguments.extend(tips.iter().map(String::as_str));
    arguments.extend(["--not", &exclusion, "--all"]);
    let unpreserved = observe(&arguments)?;
    if !unpreserved.is_empty() {
        let approved = std::str::from_utf8(&unpreserved)
            .map_err(|_| conflict("local branch history cannot be completely inspected"))?
            .lines()
            .filter(|oid| !oid.is_empty())
            .map(|oid| format!("commit:{oid}"))
            .collect::<Vec<_>>();
        if approved.iter().any(|oid| {
            !approved_unpreserved_git_history
                .iter()
                .any(|allowed| allowed == oid)
        }) {
            return Err(conflict(
                "local branch reflog contains history not preserved by retained refs",
            ));
        }
    }
    if observe(&reflog_arguments)? != before || read_raw()?.0 != raw_fingerprint {
        return Err(conflict("local branch history changed during retirement"));
    }
    Ok(())
}

fn missing(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::RepositoryNotFound, message)
}
fn conflict(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, message)
}

fn same_github_source(left: &github::GitHubRepository, right: &github::GitHubRepository) -> bool {
    left.owner().eq_ignore_ascii_case(right.owner())
        && left.name().eq_ignore_ascii_case(right.name())
}

#[cfg(test)]
mod tests;
