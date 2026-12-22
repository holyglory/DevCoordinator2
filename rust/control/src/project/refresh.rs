//! Resumable refresh units run only on the existing Coordinator maintenance lane.
use super::*;
mod branches;
mod checkouts;
mod installer;
#[cfg(test)]
mod inventory_tests;
use crate::maintenance::{Budget, JobResult, JobStatus};
use crate::repository::{GIT_AUDIT_OUTPUT_LIMIT, run_git_arguments, run_git_arguments_complete};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const INVENTORY_MOVED: &str = "Local Git inventory changed repeatedly";
const REMOTE_LIMIT: &str = "GitHub branch inventory exceeds its 8 MiB metadata budget";
const REMOTE_MOVED: &str = "GitHub branch pages changed during inspection";
const MAX_FAILURES: usize = 32;
const REF_BYTES_LIMIT: &str = "Local Git branch output exceeds 8 MiB";
const WORKTREE_BYTES_LIMIT: &str = "Local Git worktree output exceeds 1 MiB";
const INCOMPLETE_GIT: &str = "Git reported incomplete branch or worktree data";
const HISTORY_LIMIT: &str = "Local history exceeds 4,096 additional missing checkouts";
const GENERATIONS_LIMIT: &str = "Deployment inventory exceeds 4,096 generations";
const INVENTORY_CHECK_THRESHOLD: usize = 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(3);
const GIT_TIMED_OUT: &str = "Git observation timed out";
const GIT_BUDGET_EXHAUSTED: &str = "refresh step reached its time budget";
const MAX_CHECKOUTS: usize = 4096;
const MAX_COMMITS: usize = 200;
// Amortize admission and source identity checks for short observations.
// Always yield after a slow row and reserve a full native status budget.
const CHECKOUT_BATCH: usize = 16;
const CHECKOUT_SLICE: Duration = Duration::from_millis(500);
const HEAD_CHANGED: &str = "checkout head changed during inspection";
const ABSENT_FROM_GIT: &str = "checkout is absent from Git inventory";
const BARE_STAGE: &str = "bare-store accounting";
const PARTIAL_REFRESH: &str =
    "Source refresh incomplete. Retry project.refresh with a new request key";
// The live index only narrows candidates. Recheck the complete owner and
// locator path, including unbound outputs with no recorded ancestor keys.
// In byte order '/' precedes '0'. The inclusive upper bound also covers
// prefixes truncated before the separator. Active links are independent of
// location and removal, so a stale external binding still gets inspected.
pub(super) const CHECKOUT_STORAGE: &str = r#"
    WITH members AS MATERIALIZED (
        (SELECT artifact_id FROM project_checkout_artifacts
         WHERE project_id=$2 AND worktree_id=$3 AND active LIMIT 4097)
        UNION
        (SELECT artifact_id FROM storage_artifacts
         WHERE removed_at_ms IS NULL AND kind='worktree'
           AND left(projection_repository_id,128) COLLATE "C"=left($1::text,128)
           AND projection_repository_id=$1
           AND left(COALESCE(record_json#>>'{locator,path}',record_json#>>'{locator,target}'),256) COLLATE "C"=left($4::text,256)
           AND COALESCE(record_json#>>'{locator,path}',record_json#>>'{locator,target}')=$4
         LIMIT 4097)
        UNION
        (SELECT artifact_id FROM storage_artifacts
         WHERE removed_at_ms IS NULL AND kind IN ('build_output','dependency_cache')
           AND left(projection_repository_id,128) COLLATE "C"=left($1::text,128)
           AND projection_repository_id=$1
           AND left(COALESCE(record_json#>>'{locator,path}',record_json#>>'{locator,target}'),256) COLLATE "C"
               BETWEEN left($4::text||'/',256) AND left($4::text||'0',256)
           AND starts_with(COALESCE(record_json#>>'{locator,path}',record_json#>>'{locator,target}'),$4||'/')
         LIMIT 4097)
        LIMIT 4097
    )
    SELECT s.artifact_id,s.record_json::text,b.bound_device,b.bound_inode
    FROM members m JOIN storage_artifacts s USING(artifact_id)
    LEFT JOIN project_checkout_artifacts b ON b.artifact_id=m.artifact_id
        AND b.project_id=$2 AND b.worktree_id=$3 AND b.active
    ORDER BY s.artifact_id"#;
// A large inventory gets a second, independent read on another maintenance
// turn. Save only its identity, never an unpublished list of names or paths.
#[derive(Serialize, Deserialize)]
struct InventoryCheck {
    physical: String,
    observation: [u8; 32],
    changed_once: bool,
}

// A timeout does not count as a complete read. Keep its allowance separate
// from the digest, which may change between successful reads of one clone.
#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
enum InventoryRetry {
    #[default]
    Available,
    Pending,
    Used,
}

impl RefreshCursor {
    fn verify_inventory(
        &mut self,
        physical: &Physical,
        heads: &[u8],
        worktrees: &[u8],
    ) -> Result<bool, ProtocolError> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for bytes in [
            physical.source.as_bytes(),
            physical.path.as_os_str().as_encoded_bytes(),
            heads,
            worktrees,
        ] {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        }
        let observation: [u8; 32] = digest.finalize().into();
        let prior = self.inventory_check.take();
        if let Some(ref check) = prior {
            if check.physical != physical.id {
                return Err(conflict());
            }
            if check.observation == observation {
                return Ok(true);
            }
            if check.changed_once {
                return Err(ProtocolError::new(
                    ErrorCode::ConfigurationConflict,
                    INVENTORY_MOVED,
                ));
            }
        }
        self.inventory_check = Some(InventoryCheck {
            physical: physical.id.clone(),
            observation,
            changed_once: prior.is_some(),
        });
        Ok(false)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct RefreshCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inventory_check: Option<InventoryCheck>,
    #[serde(default)]
    inventory_retry: InventoryRetry,
    // Keep the original cursor at the first unfinished physical source.
    // A resumed legacy job can publish later inventories without losing its path.
    physical: usize,
    stage: String,
    after: String,
    #[serde(default)]
    progress: api::RefreshProgress,
    #[serde(default)]
    failed_inventories: BTreeSet<usize>,
    #[serde(default)]
    retry_checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bare_targets: Vec<String>,
    #[serde(default)]
    bare_index: usize,
    remote_source: usize,
    remote_cursor: Option<String>,
    #[serde(default)]
    remote_pages: Option<branches::RemotePages>,
    remote_after: String,
    had_error: bool,
    #[serde(default)]
    failed_sources: BTreeSet<String>,
    #[serde(default)]
    failure_details: BTreeMap<String, String>,
    #[serde(default)]
    first_failure: Option<String>,
    #[serde(default)]
    remote_branch_observations: BTreeMap<String, RemoteBranchObservation>,
    #[serde(default)]
    observations_initialized: bool,
}

impl RefreshCursor {
    fn next_inventory(&mut self, total: usize) -> usize {
        // Previously a job completed every checkout before moving to the
        // next inventory. A status cursor has already published this one.
        let legacy = self
            .physical
            .saturating_add(usize::from(self.stage == "status"));
        let next = (self.progress.inventories_processed as usize)
            .max(legacy)
            .min(total);
        self.progress.repositories_total = total as u32;
        self.progress.inventories_processed = next as u32;
        next
    }

    fn next_checkout_source(&mut self) {
        while self.failed_inventories.remove(&self.physical) {
            self.physical += 1;
        }
        self.stage = if self.physical < self.progress.inventories_processed as usize {
            "status".into()
        } else {
            String::new()
        };
    }

    fn finish_checkout_source(&mut self) {
        self.physical += 1;
        self.after.clear();
        self.retry_checkout = None;
        self.next_checkout_source();
    }

    fn checkpoint(&mut self, finished: bool, now: &str) {
        use api::RefreshPhase;
        self.progress.phase = if finished {
            RefreshPhase::Complete
        } else if self.inventory_retry == InventoryRetry::Pending {
            RefreshPhase::Retry
        } else if self.progress.inventories_processed < self.progress.repositories_total {
            RefreshPhase::Inventory
        } else if self.retry_checkout.is_some() {
            RefreshPhase::Retry
        } else if self.stage == "status" || self.bare_index < self.bare_targets.len() {
            RefreshPhase::Checkouts
        } else if self.stage == "pull_requests" {
            RefreshPhase::GithubPullRequests
        } else {
            RefreshPhase::GithubBranches
        };
        self.progress.incomplete = self.had_error;
        self.progress.last_progress_at = Some(now.into());
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct RemoteBranchObservation {
    github_url: String,
    job_id: String,
    state: String,
    last_success: Option<String>,
}
struct Pending {
    id: String,
    project: String,
    physical: Vec<String>,
    remote: bool,
    actor: String,
    cursor: RefreshCursor,
}
impl Pending {
    // Project jobs are scoped to all authorized physical repositories.
    // Shared logical sources must not disclose a sibling clone's identifiers.
    fn fail(
        &mut self,
        source: Option<&str>,
        target: &str,
        checkout: Option<&str>,
        stage: &str,
        error: &ProtocolError,
    ) {
        let recovery = match error.message.as_str() {
            // Fixed diagnostics only. Never copy arbitrary Git output into a status.
            REMOTE_MOVED | REMOTE_LIMIT | REF_BYTES_LIMIT | WORKTREE_BYTES_LIMIT
            | HISTORY_LIMIT | GENERATIONS_LIMIT | INCOMPLETE_GIT | INVENTORY_MOVED => {
                &error.message
            }
            _ => match error.code {
                _ if stage == "installer source inspection" => {
                    "Verify the private source with the installer and retain it"
                }
                _ if stage == BARE_STAGE => {
                    "Check the bare store, checkout owner and original lookup path"
                }
                ErrorCode::PermissionDenied if stage.starts_with("GitHub") => "Check GitHub access",
                ErrorCode::PermissionDenied => "Check owner access",
                ErrorCode::ConfigurationConflict if error.message == HEAD_CHANGED => {
                    "Check the current branch and commit"
                }
                ErrorCode::ConfigurationConflict | ErrorCode::RepositoryNotFound => {
                    "Verify repository and checkout registration"
                }
                ErrorCode::Busy | ErrorCode::WorktreeBusy => "Check for contention or timeouts",
                ErrorCode::ParamsInvalid => "Check the inventory format and size limits",
                _ if stage.starts_with("GitHub") => "Check GitHub access and availability",
                _ => "Check local Git and storage availability",
            },
        };
        let detail = format!(
            "{stage} failed. {recovery}, then retry project.refresh with a new request key"
        );
        let progress = &mut self.cursor.progress;
        if progress.failures.len() < MAX_FAILURES {
            progress.failures.push(api::RefreshFailure {
                repository_id: source.map(str::to_owned),
                physical_repository_id: (!stage.starts_with("GitHub") && stage != BARE_STAGE)
                    .then(|| target.into()),
                worktree_id: checkout.map(str::to_owned),
                stage: stage.into(),
                reason: recovery.to_owned(),
            });
        } else {
            progress.further_failures = progress.further_failures.saturating_add(1);
        }
        let target =
            checkout.map_or_else(|| target.to_owned(), |id| format!("{target} checkout {id}"));
        self.cursor.had_error = true;
        self.cursor
            .first_failure
            .get_or_insert_with(|| format!("{target} {detail}"));
        if let Some(source) = source {
            self.cursor.failed_sources.insert(source.into());
            self.cursor
                .failure_details
                .entry(source.into())
                .or_insert(detail);
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct CommitRequest {
    pub branch: String,
    pub head: String,
    pub offset: u32,
}
#[derive(Clone)]
struct Physical {
    id: String,
    source: String,
    path: PathBuf,
    uid: u32,
    module: Option<crate::repository::relocation::cohort::ProjectModule>,
}
#[derive(Debug, Clone, Default)]
struct Worktree {
    path: String,
    head: Option<String>,
    branch: Option<String>,
    locked: bool,
    prunable: bool,
    bare: bool,
}
#[derive(Debug)]
struct LocalBranch {
    name: String,
    head: String,
    upstream: Option<String>,
}
impl ProjectService {
    // The existing maintenance lease persists only the rotation position.
    // Each job owns its independent observation cursor and request aliases.
    pub(crate) fn refresh_checkpoint(&self) -> Option<String> {
        self.last_refresh_project
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn set_refresh_checkpoint(&self, project: Option<String>) {
        *self
            .last_refresh_project
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = project;
    }

    pub fn refresh_step(&self, budget: &mut Budget) -> JobResult {
        let result = self.refresh_one(budget);
        match result {
            Ok(rows) => JobResult {
                status: JobStatus::Complete,
                rows,
                bytes: budget.bytes(),
            },
            Err(_) => JobResult {
                status: JobStatus::Retry {
                    reason: "project_refresh_unavailable".into(),
                },
                rows: 0,
                bytes: 0,
            },
        }
    }
    fn refresh_one(&self, budget: &mut Budget) -> Result<u64, ProtocolError> {
        if budget.exhausted() {
            return Ok(0);
        }
        if self.run_retirement_job(budget)? {
            return Ok(1);
        }
        if self.run_commit_job(budget)? {
            return Ok(1);
        }
        // Choose one head per project before skipping locked rows, so a lock
        // can never start a second refresh of the same observations. Start
        // FIFO, then visit the next project in ID order, wrapping at the end.
        const NEXT_REFRESH: &str = "
            WITH heads AS (
                SELECT DISTINCT ON (project_id) job_id
                FROM project_jobs WHERE kind='refresh' AND state IN ('queued','running')
                ORDER BY project_id, (state='running') DESC, queued_at, job_id
            )
            SELECT j.job_id, j.project_id, j.authorized_repositories::text, j.include_remote, j.actor, j.cursor
            FROM heads JOIN project_jobs j USING (job_id)
            WHERE j.kind='refresh' AND j.state IN ('queued','running')
            ORDER BY j.project_id <= $1, CASE WHEN $1 IS NOT NULL THEN j.project_id END,
                     j.queued_at, j.job_id
            LIMIT 1 FOR UPDATE OF j SKIP LOCKED";
        let pending = self.database.transaction(|c| {
            let row = c.query_row(NEXT_REFRESH, params![self.refresh_checkpoint()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            }).optional()?;
            // Yield even on retry, without advancing the failing job's scan.
            self.set_refresh_checkpoint(row.as_ref().map(|(_, project, ..)| project.clone()));
            let Some((id, project, physical, remote, actor, cursor)) = row else {
                return Ok(None);
            };
            c.execute(
                "UPDATE project_jobs SET state='running',started_at=coalesce(started_at,$2),revision=revision+1 WHERE job_id=$1",
                params![id, timestamp()],
            )?;
            Ok(Some(Pending {
                id,
                project,
                physical: from_json(&physical)?,
                remote,
                actor,
                cursor: cursor.as_deref().map(from_json).transpose()?.unwrap_or_default(),
            }))
        }).map_err(database_error)?;
        let Some(mut p) = pending else {
            return Ok(0);
        };
        if p.remote && !p.cursor.observations_initialized {
            // Admission copies known evidence without claiming a new attempt.
            // Worker start gives this attempt its identity and pending state.
            let sources = self.remote_sources(&p)?;
            initialize_remote_projection(&self.database, &p, &sources)?;
            for (source, url) in sources {
                if let Some(github_url) = url
                    && let Some(observation) = p.cursor.remote_branch_observations.get_mut(&source)
                    && observation.github_url == github_url
                {
                    observation.job_id = p.id.clone();
                    observation.state = "refreshing".into();
                }
            }
            p.cursor.observations_initialized = true;
        }
        // Publish only complete, independently verified Git inventories.
        // Per-copy work starts only after all authorized sources had a turn.
        let next = p.cursor.next_inventory(p.physical.len());
        let inventory = next < p.physical.len();
        let index = if inventory { next } else { p.cursor.physical };
        let target = p.physical.get(index).cloned();
        let mut stage = "source registration";
        let mut source = None;
        let rows_before = budget.rows();
        let attempt = (|| -> Result<bool, ProtocolError> {
            if let Some(id) = &target {
                let physical = self.physical(&p.project, id)?;
                source = Some(physical.source.clone());
                self.verify_physical(&physical)?;
                if inventory {
                    stage = "Git branch and checkout inventory";
                    self.refresh_inventory(&mut p, &physical, budget)?;
                } else {
                    stage = "checkout status and storage";
                    return self.refresh_checkouts(&mut p, &physical, budget);
                }
            } else if let Some(id) = p.cursor.bare_targets.get(p.cursor.bare_index).cloned() {
                if budget.exhausted() {
                    return Ok(false);
                }
                // This observation has no repository identity. Continue other
                // observations, keeping a failed member's last known facts.
                if let Err(error) = super::bare_worktrees::refresh(
                    &self.database,
                    &p.project,
                    &id,
                    budget.remaining(),
                ) {
                    p.fail(None, "Linked checkout", None, BARE_STAGE, &error);
                }
                p.cursor.bare_index += 1;
            } else if p.remote {
                stage = if p.cursor.stage == "pull_requests" {
                    "GitHub pull requests"
                } else {
                    "GitHub branches"
                };
                self.refresh_remote(&mut p, budget)?;
            }
            Ok(true)
        })();
        if matches!(attempt, Ok(false)) {
            // No inspection began before yielding. Preserve the last durable
            // progress time and the exact cursor for the next worker visit.
            self.wake.notify_one();
            return Ok(0);
        }
        let sources = self.remote_sources(&p)?;
        // A failed identity check can end a pending retry before Git runs.
        let inventory_done = inventory
            && (attempt.is_err()
                || (p.cursor.inventory_check.is_none()
                    && p.cursor.inventory_retry != InventoryRetry::Pending));
        let failed_listing = inventory && attempt.is_err();
        if let Err(error) = attempt {
            if let Some(id) = &target {
                if source.is_none() {
                    source = self.database.read(|c| c.query_row("SELECT repository_id FROM project_repository_memberships WHERE project_id=$1 AND physical_repository_id=$2", params![p.project,id], |r|r.get::<_,String>(0)).optional().map_err(DatabaseError::from)).map_err(database_error)?;
                }
                p.fail(source.as_deref(), id, None, stage, &error);
                if inventory {
                    p.cursor.failed_inventories.insert(index);
                } else {
                    p.cursor.finish_checkout_source();
                }
            } else if let Some((source, url)) = sources.get(p.cursor.remote_source) {
                p.fail(Some(source), source, None, stage, &error);
                if p.cursor.stage != "pull_requests"
                    && let Some(url) = url
                {
                    if let Some(observation) = p.cursor.remote_branch_observations.get_mut(source) {
                        observation.state = "failed".into();
                    }
                    self.database.transaction(|c| {
                        c.execute("UPDATE project_sources SET github_observation_job_id=$3,github_observation_state='failed',github_observation_url=$4 WHERE project_id=$1 AND repository_id=$2",params![p.project,source,p.id,url])?;
                        Ok(())
                    }).map_err(database_error)?;
                }
            }
            if target.is_none() {
                p.cursor.remote_source += 1;
                p.cursor.remote_pages = None;
                p.cursor.remote_cursor = None;
                p.cursor.remote_after.clear();
                p.cursor.stage.clear();
            }
        }
        if inventory_done {
            p.cursor.inventory_check = None;
            p.cursor.inventory_retry = InventoryRetry::Available;
            p.cursor.progress.inventories_processed += 1;
            p.cursor.next_checkout_source();
        }
        let finished = p.cursor.physical >= p.physical.len()
            && p.cursor.bare_index >= p.cursor.bare_targets.len()
            && (!p.remote || p.cursor.remote_source >= sources.len());
        let now = timestamp();
        p.cursor.checkpoint(finished, &now);
        let terminal_error = (finished && p.cursor.had_error)
            .then(|| p.cursor.first_failure.as_deref().unwrap_or(PARTIAL_REFRESH));
        self.database.transaction(|c|{
            // Retain every observation, including the last known head, while
            // withdrawing removal eligibility only for this failed clone.
            // A complete listing rebuilds its live rows and their holds.
            if failed_listing && let Some(id) = &target {
                c.execute(
                    "UPDATE project_checkouts SET record_json=record_json || jsonb_build_object(
                       'can_remove',false,'protection_reasons',
                       (record_json->'protection_reasons') || jsonb_build_array($3::text))
                     WHERE project_id=$1 AND physical_repository_id=$2
                       AND lifecycle <> 'retired'
                       AND jsonb_typeof(record_json->'protection_reasons')='array'
                       AND NOT (record_json->'protection_reasons') @> jsonb_build_array($3::text)",
                    params![p.project,id,super::INCOMPLETE_INVENTORY],
                )?;
                observed(c,&p.project,&p.actor,&now)?;
            }
            // Admission may attach another request while Git/HTTP work is in
            // flight. Preserve those durable aliases from the current row,
            // not the worker's earlier cursor snapshot.
            c.execute("UPDATE project_jobs SET cursor=jsonb_set($2::jsonb,'{refresh_request_aliases}',coalesce(cursor::jsonb->'refresh_request_aliases','[]'::jsonb))::text,state=$3,finished_at=$4,error=coalesce(error,$5),revision=revision+1 WHERE job_id=$1",params![p.id,json(&p.cursor)?,if finished {if p.cursor.had_error{"partial"}else{"succeeded"}}else{"running"},finished.then_some(now.clone()),terminal_error])?;
            if finished {
                for (source,_) in &sources {
                    if p.cursor.failed_sources.contains(source){
                        // Only an attempted remote branch observation may
                        // mark the independently cached GitHub facts failed.
                        let error=p.cursor.failure_details.get(source).map(String::as_str).unwrap_or(PARTIAL_REFRESH);
                        c.execute("UPDATE project_sources SET refresh_state='failed',error=$3 WHERE project_id=$1 AND repository_id=$2",params![p.project,source,error])?;
                    }
                    else {c.execute("UPDATE project_sources SET last_success=$3,error=NULL WHERE project_id=$1 AND repository_id=$2",params![p.project,source,now])?;}
                }
                if !p.cursor.had_error {
                    c.execute("UPDATE projects SET refreshed_at=$2 WHERE project_id=$1",params![p.project,now])?;
                }
                observed(c,&p.project,&p.actor,&now)?;
                event(c,&p.project,None,None,None,"project.refreshed",if p.cursor.had_error{"Refresh finished with unavailable source observations"}else{"Project source observations were refreshed"},&p.actor,&now)?;
                c.execute("DELETE FROM project_remote_observations WHERE job_id=$1",[&p.id])?;
            }
            Ok(())
        }).map_err(database_error)?;
        if budget.rows() == rows_before {
            budget.consume(1, 0);
        }
        if !finished {
            self.wake.notify_one();
        } else {
            self.publish_change(
                &p.project,
                if p.cursor.had_error {
                    "project.refresh.failed"
                } else {
                    "project.refreshed"
                },
            );
        }
        Ok(1)
    }
    fn physical(&self, project: &str, id: &str) -> Result<Physical, ProtocolError> {
        let mut physical = self.database.read(|c|{ensure_not_relocating(c,&[id.to_owned()])?;c.query_row("SELECT r.repository_id,m.repository_id,r.root_path,r.registered_by_uid FROM project_repository_memberships m JOIN repositories r ON r.repository_id=m.physical_repository_id WHERE m.project_id=$1 AND m.physical_repository_id=$2",params![project,id],|r|Ok(Physical{id:r.get(0)?,source:r.get(1)?,path:PathBuf::from(r.get::<_,String>(2)?),uid:r.get(3)?,module:None})).optional()?.ok_or_else(not_found_db)}).map_err(database_error)?;
        physical.module = self.registry.project_module(id)?;
        physical.uid = crate::repository::relocation::verification_uid(
            &self.database,
            &physical.id,
            &physical.path,
            physical.uid,
            None,
        )?;
        Ok(physical)
    }
    fn verify_physical(&self, physical: &Physical) -> Result<(), ProtocolError> {
        if physical.uid == 0 {
            return Err(denied("a registered non-root source owner is required"));
        }
        let gid = crate::systemd::primary_gid(physical.uid)
            .map_err(|_| denied("registered source owner is unavailable"))?;
        // Registration verifies/binds the native identity, preserving existing
        // IDs. It also adopts a real primary checkout when only a linked one
        // had previously been registered. A reused path cannot bypass it.
        let current = if let Some(module) = &physical.module {
            module.checkout(&physical.path)?
        } else {
            self.registry.register(&physical.path, physical.uid, gid)?
        };
        if current.repository_id != physical.id {
            return Err(ProtocolError::new(
                ErrorCode::ConfigurationConflict,
                "the registered physical source identity changed",
            ));
        }
        Ok(())
    }
    fn refresh_inventory(
        &self,
        p: &mut Pending,
        physical: &Physical,
        budget: &mut Budget,
    ) -> Result<(), ProtocolError> {
        let limit = if p.cursor.inventory_retry == InventoryRetry::Pending {
            p.cursor.inventory_retry = InventoryRetry::Used;
            GIT_TIMEOUT * 2
        } else {
            GIT_TIMEOUT
        };
        // Retry only the two Git reads. A later turn starts from registration
        // and repeats both commands without persisting an incomplete listing.
        let mut read = |args: &[&str]| match git_with_limit(physical, args, budget, limit) {
            Err(error)
                if p.cursor.inventory_retry == InventoryRetry::Available
                    && error.code == ErrorCode::Busy
                    && matches!(error.message.as_str(), GIT_TIMED_OUT | GIT_BUDGET_EXHAUSTED) =>
            {
                p.cursor.inventory_retry = InventoryRetry::Pending;
                p.cursor.progress.inspection_retries += 1;
                Ok(None)
            }
            result => result.map(Some),
        };
        let Some(checkout_bytes) = read(&["worktree", "list", "--porcelain", "-z"])? else {
            return Ok(());
        };
        let mut worktrees = parse_worktrees(&checkout_bytes)?;
        if let Some(module) = &physical.module {
            for worktree in &mut worktrees {
                module.canonicalize_main(&mut worktree.path)?;
            }
        }
        let Some(branch_bytes) = read(&[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(upstream:short)%00",
            "refs/heads/",
        ])?
        else {
            return Ok(());
        };
        let refs = parse_refs(&branch_bytes)?;
        // The two commands can straddle a commit. Never publish conflicting
        // checkout and branch heads, even if a mismatched pair repeats.
        let consistent = matching_heads(&refs, &worktrees)?;
        if p.cursor.inventory_check.is_some()
            || !consistent
            || refs.len() + worktrees.len() > INVENTORY_CHECK_THRESHOLD
        {
            if !p
                .cursor
                .verify_inventory(physical, &branch_bytes, &checkout_bytes)?
            {
                return Ok(());
            }
            if !consistent {
                return Err(invalid(INCOMPLETE_GIT));
            }
        }
        let roots = self.root_inputs(&p.project)?;
        let now = timestamp();
        // Never attach an old clean status to a newly published Git head.
        self.database.transaction(|c|{
            let retained_data = crate::deployment_state::retained::paths(c)?;
            let branch_ids = branches::publish_local(c, p, physical, &refs, &now)?;
            let mut seen=BTreeSet::new();
            let mut checkouts = checkouts::Checkouts::new(self, c, &p.project, &physical.id, &now, &p.actor)?;
            let mut references = c.prepare(DEPLOYMENT_REFERENCES)?;
            let mut identity = c.prepare(
                "SELECT (SELECT worktree_id FROM project_checkouts WHERE project_id=$1 AND absolute_path=$2),
                        (SELECT worktree_id FROM worktrees WHERE worktree_path=$2 AND repository_id=$3)"
            )?;
            for worktree in &worktrees {
                if worktree.bare { continue; }
                let (existing, registered): (Option<String>, Option<String>) =
                    identity.query_row(params![p.project,worktree.path,physical.id], |r| Ok((r.get(0)?,r.get(1)?)))?;
                let wid = match registered.as_ref().or(existing.as_ref()) {
                    Some(id) => id.clone(),
                    None => new_id("missing")?,
                };
                if let Some(old) = existing.as_deref() && old != wid {
                    rekey_project_checkout(c, &p.project, old, &wid, &now, &p.actor)?;
                }
                if !seen.insert(wid.clone()) { return Err(conflict().into()); }
                let (relative,kind)=display_path(&roots,&worktree.path);
                let current = checkouts.locked(&wid)?;
                let mut row = current.clone().unwrap_or_else(|| {
                    let role = if Path::new(&worktree.path) != physical.path {
                        "worktree"
                    } else if physical.id == physical.source {
                        "primary"
                    } else {
                        "clone"
                    };
                    empty_checkout(&wid,&physical.source,&worktree.path,relative.clone(),kind.clone(),role)
                });
                if row.absolute_path.as_ref() != Some(&worktree.path) || row.repository_id != physical.source {
                    return Err(conflict().into());
                }
                row.relative_path = relative;
                row.root_kind = kind;
                row.branch_name.clone_from(&worktree.branch);
                row.branch_id = worktree.branch.as_ref().and_then(|name| branch_ids.get(name).cloned());
                row.head.clone_from(&worktree.head);
                row.revision += 1;
                row.registration_state = if registered.is_some() { "registered" } else { "unregistered" }.into();
                row.protection_reasons.clear();
                row.dirty = None;
                row.protection_reasons.push("checkout has not been inspected".into());
                if worktree.locked { row.protection_reasons.push("Git worktree is locked".into()); }
                if worktree.prunable { row.protection_reasons.push("Git reports a missing or prunable checkout".into()); }
                decorate_deployment_checkout(&mut references, physical, &mut row, &retained_data)?;
                let primary = row.role == "primary";
                if primary { row.protection_reasons.push("primary checkout".into()); }
                row.can_remove = false;
                checkouts.save(row, current, false)?;
                if primary {
                    c.execute("UPDATE project_sources SET primary_checkout_id=$3 WHERE project_id=$1 AND repository_id=$2",params![p.project,physical.source,wid])?;
                }
            }
            // Immutable deployment copies are ordinary directories and may
            // never appear in Git's worktree list. Their retained exact paths
            // are the authority; no synthetic build directory is inferred.
            let generations=c.prepare("SELECT DISTINCT g.path,g.commit_hash FROM generations g JOIN deployments d USING(deployment_id) WHERE d.repository_id=$1 ORDER BY g.path,g.commit_hash LIMIT 4097")?.query_map([&physical.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<crate::database::Result<Vec<_>>>()?;
            if generations.len()>MAX_CHECKOUTS{return Err(invalid(GENERATIONS_LIMIT).into());}
            for (path,head) in generations {
                if !Path::new(&path).is_absolute(){return Err(invalid("stored deployment generation path is not absolute").into());}
                let prior=c.query_row("SELECT worktree_id,physical_repository_id FROM project_checkouts WHERE project_id=$1 AND absolute_path=$2",params![p.project,path],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
                if prior.as_ref().is_some_and(|(_,owner)|owner!=&physical.id){return Err(ProtocolError::new(ErrorCode::ConfigurationConflict,"deployment generation path belongs to another physical source").into());}
                let wid=prior.map(|(id,_)|id).unwrap_or(new_id("generation").map_err(DatabaseError::Domain)?);
                if seen.contains(&wid){continue;}
                let (relative,kind)=display_path(&roots,&path);
                let current=checkouts.locked(&wid)?;
                let mut row=current.clone().unwrap_or_else(||empty_checkout(&wid,&physical.source,&path,relative.clone(),kind.clone(),"deployment"));
                row.relative_path=relative;row.root_kind=kind;row.head=Some(head);row.revision+=1;
                decorate_deployment_checkout(&mut references,physical,&mut row,&retained_data)?;
                row.can_remove=false;
                checkouts.save(row, current, false)?;
                seen.insert(wid);
            }
            // Preserve registered and metadata-only checkouts missing from Git's list.
            let existing=c.prepare("SELECT worktree_id,record_json::text FROM project_checkouts WHERE project_id=$1 AND physical_repository_id=$2 AND NOT (worktree_id IN (SELECT jsonb_array_elements_text($3::jsonb))) ORDER BY worktree_id LIMIT 4097 FOR UPDATE")?.query_map(params![p.project,physical.id,json(&seen)?],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<crate::database::Result<Vec<_>>>()?;
            if existing.len()>MAX_CHECKOUTS{return Err(invalid(HISTORY_LIMIT).into());}
            for (id,raw) in existing {
                let original:api::Checkout=from_json(&raw)?;
                if original.worktree_id != id || original.repository_id != physical.source {return Err(conflict().into());}
                let mut row = original.clone();
                let current = Some(original);
                decorate_deployment_checkout(&mut references,physical,&mut row,&retained_data)?;
                row.protection_reasons.push(ABSENT_FROM_GIT.into());
                row.can_remove=false;
                row.revision+=1;
                checkouts.save(row, current, true)?;
            }
            c.execute("UPDATE project_sources SET refresh_state='local' WHERE project_id=$1 AND repository_id=$2",params![p.project,physical.source])?;
            observed(c,&p.project,&p.actor,&now)?;Ok(())
        }).map_err(database_error)?;
        p.cursor.progress.local_branch_pages = p
            .cursor
            .progress
            .local_branch_pages
            .saturating_add(refs.len().div_ceil(branches::BATCH) as u32);
        Ok(())
    }
    fn root_inputs(&self, id: &str) -> Result<Vec<api::RootInput>, ProtocolError> {
        self.database
            .read(|c| root_inputs(c, id))
            .map_err(database_error)
    }
    fn refresh_checkouts(
        &self,
        p: &mut Pending,
        physical: &Physical,
        budget: &mut Budget,
    ) -> Result<bool, ProtocolError> {
        // A checkout's unique path stays stable when its temporary ID is
        // adopted. Restart an older ID-based cursor at the first path.
        let after = p.cursor.after.as_str();
        let after = if after.starts_with('/') { after } else { "" };
        let paths = self
            .database
            .read(|c| {
                c.prepare(
                    "SELECT absolute_path FROM project_checkouts
                       WHERE project_id=$1 AND physical_repository_id=$2 AND absolute_path>$3
                       ORDER BY absolute_path LIMIT $4",
                )?
                .query_map(
                    params![p.project, physical.id, after, CHECKOUT_BATCH as i64],
                    |r| r.get::<_, String>(0),
                )?
                .collect::<crate::database::Result<Vec<_>>>()
                .map_err(DatabaseError::from)
            })
            .map_err(database_error)?;
        if paths.is_empty() {
            p.cursor.finish_checkout_source();
            return Ok(true);
        }
        let began = Instant::now();
        for (index, path) in paths.into_iter().enumerate() {
            if budget.exhausted() {
                return Ok(index > 0);
            }
            if index > 0 && (began.elapsed() >= CHECKOUT_SLICE || budget.remaining() < GIT_TIMEOUT)
            {
                break;
            }
            // Read only the current record immediately before its native
            // checks. Do not retain a page of stale, potentially large rows.
            let raw = self.database.read(|c| {
                c.query_row("SELECT record_json::text FROM project_checkouts
                             WHERE project_id=$1 AND physical_repository_id=$2 AND absolute_path=$3",
                    params![p.project,physical.id,path],|r|r.get::<_,String>(0)).map_err(DatabaseError::from)
            }).map_err(database_error)?;
            let row: api::Checkout = from_json(&raw).map_err(database_error)?;
            if row.absolute_path.as_deref() != Some(&path) {
                return Err(conflict());
            }
            self.refresh_checkout(p, physical, row, budget)?;
            budget.consume(1, raw.len() as u64);
            if p.cursor.retry_checkout.is_some() {
                // Leave the path cursor before this row. The next ordinary
                // turn must repeat all owner, membership and identity checks.
                break;
            }
            p.cursor.after = path;
            p.cursor.progress.checkouts_processed += 1;
        }
        Ok(true)
    }

    fn refresh_checkout(
        &self,
        p: &mut Pending,
        physical: &Physical,
        mut row: api::Checkout,
        budget: &Budget,
    ) -> Result<(), ProtocolError> {
        let path = PathBuf::from(
            row.absolute_path
                .as_deref()
                .ok_or_else(|| invalid("checkout path is unavailable"))?,
        );
        let retrying = p.cursor.retry_checkout.take().as_deref() == Some(&row.worktree_id);
        let installer_source = self.installer_path(&path);
        let mut historical = false;
        row.exists = None;
        let inspection = (|| -> Result<Option<bool>, ProtocolError> {
            if installer_source {
                // Only a no-follow walk can establish the private directory's
                // presence. Keep existence unknown on an invalid binding.
                historical = self
                    .inspect_pin(physical, &row, &path)
                    .ok_or_else(|| invalid("installer source identity is unavailable"))?;
                row.exists = Some(true);
                return Ok(None);
            }
            row.exists = Some(match std::fs::metadata(&path) {
                Ok(metadata) => metadata.is_dir(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(denied("source owner unavailable"));
                }
                Err(_) => return Err(invalid("checkout physical identity is unavailable")),
            });
            if row.exists == Some(true) && !row.immutable_generation {
                let current = Physical {
                    path: path.clone(),
                    ..physical.clone()
                };
                verify_checkout_common(physical, &path, budget)?;
                let gid = crate::systemd::primary_gid(physical.uid)
                    .map_err(|_| denied("registered source owner is unavailable"))?;
                let registered = if let Some(module) = &physical.module {
                    module.checkout(&path)?
                } else {
                    self.registry.register(&path, physical.uid, gid)?
                };
                if registered.repository_id != physical.id
                    || Path::new(&registered.worktree_path) != path
                {
                    return Err(ProtocolError::new(
                        ErrorCode::ConfigurationConflict,
                        "checkout execution identity changed",
                    ));
                }
                if registered.worktree_id != row.worktree_id {
                    if row.registration_state != "unregistered"
                        || !row.worktree_id.starts_with("missing-")
                    {
                        return Err(conflict());
                    }
                    self.database.transaction(|c|{
                        let identity = c.query_row("SELECT worktree_id,registration_state FROM project_checkouts WHERE project_id=$1 AND physical_repository_id=$2 AND absolute_path=$3 FOR UPDATE",params![p.project,physical.id,registered.worktree_path],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?;
                        match identity {
                            (id,state) if id==registered.worktree_id && state=="registered" => Ok(()),
                            (id,state) if id==row.worktree_id && state=="unregistered" => rekey_project_checkout(c,&p.project,&id,&registered.worktree_id,&timestamp(),&p.actor),
                            _ => Err(conflict().into()),
                        }
                    }).map_err(database_error)?;
                    row.worktree_id = registered.worktree_id;
                    row.registration_state = "registered".into();
                }
                // The normal three-second probe remains the common case.
                // A cold index gets one longer read on a new ten-second turn.
                let status = git_with_limit(
                    &current,
                    &[
                        "--no-optional-locks",
                        "status",
                        "--porcelain=v2",
                        "--branch",
                        "--no-ahead-behind",
                        "-z",
                        "--untracked-files=all",
                        "--ignore-submodules=none",
                    ],
                    budget,
                    if retrying {
                        GIT_TIMEOUT * 2
                    } else {
                        GIT_TIMEOUT
                    },
                );
                if !retrying && status.as_ref().is_err_and(|e| e.code == ErrorCode::Busy) {
                    p.cursor.retry_checkout = Some(row.worktree_id.clone());
                    p.cursor.progress.inspection_retries += 1;
                }
                Ok(Some(checkout_dirty(&row, &status?)?))
            } else {
                // Immutable generations are measured without executing Git or
                // registering their source identity.
                Ok(None)
            }
        })();
        let mut unavailable = inspection.is_err();
        row.dirty = match inspection {
            Ok(dirty) => dirty,
            Err(_) if p.cursor.retry_checkout.is_some() => None,
            Err(error) => {
                p.fail(
                    Some(&physical.source),
                    &physical.id,
                    Some(&row.worktree_id),
                    if installer_source {
                        "installer source inspection"
                    } else {
                        "inspection"
                    },
                    &error,
                );
                None
            }
        };
        row.protection_reasons.retain(|r| {
            r != "checkout has not been inspected"
                && r != "checkout contains local changes"
                && r != "checkout is missing"
                && r != "checkout inspection unavailable"
                && r != "checkout storage inspection unavailable"
                && r != "detached or unresolved checkout"
                && r != installer::HISTORY
        });
        if historical {
            row.protection_reasons.push(installer::HISTORY.into());
        }
        if unavailable {
            row.protection_reasons
                .push("checkout inspection unavailable".into());
        }
        if !installer_source && row.dirty != Some(false) && !row.immutable_generation {
            row.protection_reasons.push(
                if row.exists == Some(false) {
                    "checkout is missing"
                } else if row.dirty == Some(true) {
                    "checkout contains local changes"
                } else {
                    "checkout has not been inspected"
                }
                .into(),
            );
        }
        if !installer_source
            && (row.head.is_none() || row.branch_name.is_none())
            && !row.immutable_generation
        {
            row.protection_reasons
                .push("detached or unresolved checkout".into());
        }
        row.can_remove = row.protection_reasons.is_empty()
            && row.registration_state == "registered"
            && row.dirty == Some(false)
            && row.exists == Some(true)
            && !matches!(row.role.as_str(), "primary" | "deployment");
        row.revision += 1;
        let now = timestamp();
        let roots = self.root_inputs(&p.project)?;
        let mut absent = false;
        if !unavailable && !installer_source {
            match self.attach_storage(&p.project, &p.id, physical, &mut row, &roots, &now, budget) {
                Ok(verified_absence) => absent = verified_absence,
                Err(error) => {
                    p.fail(
                        Some(&physical.source),
                        &physical.id,
                        Some(&row.worktree_id),
                        "storage inspection",
                        &error,
                    );
                    unavailable = true;
                    row.can_remove = false;
                    row.protection_reasons
                        .push("checkout storage inspection unavailable".into());
                }
            }
        }
        // Private copies are deliberately not traversed or measured as developer storage.
        if unavailable || installer_source {
            row.source_bytes = None;
            row.build_bytes = None;
            row.local_bytes = None;
            for location in &mut row.locations {
                location.allocated_bytes = None;
            }
        }
        self.database
            .transaction(|c| {
                if unavailable || installer_source {
                    c.execute("UPDATE project_storage SET allocated_bytes=NULL,measured_at=NULL WHERE project_id=$1 AND worktree_id=$2",params![p.project,row.worktree_id])?;
                }
                self.persist_checkout(c, &p.project, &physical.id, &row, absent, &now, &p.actor)?;
                observed(c, &p.project, &p.actor, &now)
            })
            .map_err(database_error)?;
        Ok(())
    }
    fn run_commit_job(&self, budget: &mut Budget) -> Result<bool, ProtocolError> {
        let job=self.database.transaction(|c|{
            let row=c.query_row("SELECT job_id,project_id,authorized_repositories::text,cursor FROM project_jobs WHERE kind='commits' AND state IN('queued','running') ORDER BY queued_at,job_id LIMIT 1 FOR UPDATE SKIP LOCKED",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?;
            if let Some((id,_,_,_))=&row{c.execute("UPDATE project_jobs SET state='running',started_at=coalesce(started_at,$2),revision=revision+1 WHERE job_id=$1",params![id,timestamp()])?;}Ok(row)
        }).map_err(database_error)?;
        let Some((id, project, physical, request)) = job else {
            return Ok(false);
        };
        let request: CommitRequest = from_json(&request).map_err(database_error)?;
        let physical_ids: Vec<String> = from_json(&physical).map_err(database_error)?;
        let result = (|| -> Result<(), ProtocolError> {
            if !valid_sha(&request.head) {
                return Err(invalid("commit request head is invalid"));
            }
            let authorized = json(&physical_ids).map_err(database_error)?;
            let (source,url,current_head)=self.database.read(|c|{ensure_not_relocating(c,&physical_ids)?;c.query_row("SELECT b.repository_id,s.github_url,coalesce((SELECT o.head FROM project_branch_observations o WHERE o.project_id=b.project_id AND o.branch_id=b.branch_id AND o.physical_repository_id IN(SELECT jsonb_array_elements_text($3::jsonb)) ORDER BY o.local_present DESC,o.observed_at DESC,o.physical_repository_id LIMIT 1),b.remote_head) FROM project_branches b JOIN project_sources s USING(project_id,repository_id) WHERE b.project_id=$1 AND b.branch_id=$2",params![project,request.branch,authorized],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?))).optional()?.ok_or_else(not_found_db)}).map_err(database_error)?;
            if current_head.as_deref() != Some(&request.head) {
                return Err(conflict());
            }
            let mut local = None;
            for pid in &physical_ids {
                let observed=self.database.read(|c|c.query_row("SELECT b.branch_name FROM project_branch_observations o JOIN project_branches b USING(project_id,branch_id) WHERE o.project_id=$1 AND o.branch_id=$2 AND o.physical_repository_id=$3 AND o.head=$4 AND o.local_present",params![project,request.branch,pid,request.head],|r|r.get::<_,String>(0)).optional().map_err(DatabaseError::from)).map_err(database_error)?;
                if let Some(name) = observed {
                    local = Some((self.physical(&project, pid)?, name));
                    break;
                }
            }
            let (mut commits, more, next_remote) = if let Some((physical, name)) = local {
                self.verify_physical(&physical)?;
                // The old SHA can still be resolved long after a branch
                // moves. Verify the actual local ref before paging history.
                let current = git(
                    &physical,
                    &[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("refs/heads/{name}"),
                    ],
                    budget,
                )?;
                if current.strip_suffix(b"\n").unwrap_or(&current) != request.head.as_bytes() {
                    return Err(conflict());
                }
                let output = git(
                    &physical,
                    &[
                        "log",
                        "-z",
                        "--format=tformat:%H%x00%P%x00%s%x00%an%x00%aI",
                        &format!("--max-count={}", MAX_COMMITS + 1),
                        &format!("--skip={}", request.offset),
                        "--end-of-options",
                        &request.head,
                        "--",
                    ],
                    budget,
                )?;
                let rows = parse_commits(&output)?;
                let more = rows.len() > MAX_COMMITS;
                (rows, more, None)
            } else {
                let remote = github::GitHubRepository::from_url(
                    url.as_deref()
                        .ok_or_else(|| invalid("no local or GitHub commit source is available"))?,
                )
                .map_err(|_| invalid("commit source is invalid"))?;
                let cursor = if request.offset == 0 {
                    None
                } else {
                    self.database.read(|c|c.query_row("SELECT remote_cursor FROM project_commit_pages WHERE project_id=$1 AND branch_id=$2 AND head=$3 AND end_position=$4 AND has_more ORDER BY after_position DESC LIMIT 1",params![project,request.branch,request.head,request.offset],|r|r.get::<_,Option<String>>(0)).optional().map_err(DatabaseError::from)).map_err(database_error)?.flatten()
                };
                if request.offset > 0 && cursor.is_none() {
                    return Err(invalid(
                        "remote commit continuation is not cached; refresh the preceding page",
                    ));
                }
                let client = self
                    .github
                    .as_ref()
                    .ok_or_else(|| denied("GitHub access is not configured"))?;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| invalid("remote I/O runtime is unavailable"))?;
                let page = remote_call(
                    &runtime,
                    budget,
                    client.commits(&remote, &request.head, cursor.as_deref(), 100),
                )?;
                (
                    page.items
                        .into_iter()
                        .map(|c| api::Commit {
                            sha: c.sha,
                            parents: c.parent_shas,
                            subject: c.subject,
                            author: c.author,
                            authored_at: c.authored_at,
                        })
                        .collect(),
                    !page.complete,
                    page.next_cursor,
                )
            };
            commits.truncate(MAX_COMMITS);
            let now = timestamp();
            self.database.transaction(|c|{
                let current=c.query_row("SELECT coalesce((SELECT o.head FROM project_branch_observations o WHERE o.project_id=b.project_id AND o.branch_id=b.branch_id AND o.physical_repository_id IN(SELECT jsonb_array_elements_text($3::jsonb)) ORDER BY o.local_present DESC,o.observed_at DESC,o.physical_repository_id LIMIT 1),b.remote_head) FROM project_branches b WHERE b.project_id=$1 AND b.branch_id=$2 FOR UPDATE",params![project,request.branch,authorized],|r|r.get::<_,Option<String>>(0))?;if current.as_deref()!=Some(&request.head){return Err(conflict().into());}
                if request.offset==0{c.execute("DELETE FROM project_commits WHERE project_id=$1 AND branch_id=$2",params![project,request.branch])?;c.execute("DELETE FROM project_commit_pages WHERE project_id=$1 AND branch_id=$2",params![project,request.branch])?;}
                for (position,commit) in commits.iter().enumerate(){c.execute("INSERT INTO project_commits(project_id,branch_id,sha,position,record_json,observed_at) VALUES($1,$2,$3,$4,$5::jsonb,$6) ON CONFLICT(project_id,branch_id,sha) DO UPDATE SET position=excluded.position,record_json=excluded.record_json,observed_at=excluded.observed_at",params![project,request.branch,commit.sha,i64::from(request.offset)+position as i64+1,json(commit)?,now])?;}
                c.execute("INSERT INTO project_commit_pages(project_id,branch_id,after_position,head,end_position,has_more,remote_cursor,observed_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(project_id,branch_id,after_position) DO UPDATE SET head=excluded.head,end_position=excluded.end_position,has_more=excluded.has_more,remote_cursor=excluded.remote_cursor,observed_at=excluded.observed_at",params![project,request.branch,request.offset,request.head,i64::from(request.offset)+commits.len() as i64,more,next_remote,now])?;
                observed(c,&project,"project-refresh",&now)?;event(c,&project,Some(&source),None,Some(&request.branch),"commits.refreshed","A bounded commit history page was refreshed","project-refresh",&now)
            }).map_err(database_error)
        })();
        let error = result.as_ref().err().map(|err| if err.code==ErrorCode::ConfigurationConflict {
            "Branch or checkout changed. Run project.refresh before requesting new commit history. Cached page retained"
        } else {
            "Commit history unavailable. Check source access and run project.refresh before retrying. Cached page retained"
        });
        self.database.transaction(|c|{c.execute("UPDATE project_jobs SET state=$2,error=$3,finished_at=$4,revision=revision+1 WHERE job_id=$1",params![id,if result.is_ok(){"succeeded"}else{"failed"},error,timestamp()])?;Ok(())}).map_err(database_error)?;
        budget.consume(1, 0);
        self.publish_change(
            &project,
            if result.is_ok() {
                "project.refreshed"
            } else {
                "project.refresh.failed"
            },
        );
        Ok(true)
    }
    fn remote_sources(&self, p: &Pending) -> Result<Vec<(String, Option<String>)>, ProtocolError> {
        let physical =
            serde_json::to_string(&p.physical).map_err(|_| invalid("refresh scope is invalid"))?;
        self.database.read(|c|{c.prepare("SELECT s.repository_id,s.github_url FROM project_sources s WHERE s.project_id=$1 AND EXISTS(SELECT 1 FROM project_repository_memberships m WHERE m.project_id=s.project_id AND m.repository_id=s.repository_id AND m.physical_repository_id IN(SELECT jsonb_array_elements_text($2::jsonb))) ORDER BY s.repository_id LIMIT 129")?.query_map(params![p.project,physical],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<crate::database::Result<_>>().map_err(DatabaseError::from)}).map_err(database_error)
    }
    fn refresh_remote(&self, p: &mut Pending, budget: &mut Budget) -> Result<(), ProtocolError> {
        let sources = self.remote_sources(p)?;
        let Some((source, url)) = sources.get(p.cursor.remote_source) else {
            return Ok(());
        };
        let Some(url) = url else {
            p.cursor.remote_pages = None;
            p.cursor.remote_cursor = None;
            p.cursor.remote_source += 1;
            p.cursor.stage.clear();
            return Ok(());
        };
        let remote = github::GitHubRepository::from_url(url)
            .map_err(|_| invalid("source remote is invalid"))?;
        let github = self
            .github
            .as_ref()
            .ok_or_else(|| denied("GitHub access is not configured"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| invalid("remote I/O runtime is unavailable"))?;
        if p.cursor.stage == "pull_requests" {
            let branch=self.database.read(|c|{c.query_row("SELECT record_json::text FROM project_branches WHERE project_id=$1 AND repository_id=$2 AND branch_id>$3 ORDER BY branch_id LIMIT 1",params![p.project,source,p.cursor.remote_after],|r|r.get::<_,String>(0)).optional().map_err(DatabaseError::from)}).map_err(database_error)?;
            let Some(raw) = branch else {
                p.cursor.remote_source += 1;
                p.cursor.remote_cursor = None;
                p.cursor.remote_after.clear();
                p.cursor.stage.clear();
                return Ok(());
            };
            let mut branch: api::Branch = from_json(&raw).map_err(database_error)?;
            let page = remote_call(
                &runtime,
                budget,
                github.pull_requests(&remote, &branch.branch_name, None, 100),
            )?;
            if !page.complete {
                return Err(ProtocolError::new(
                    ErrorCode::Busy,
                    "pull request history exceeds this refresh step; previous proof retained",
                ));
            }
            if let Some(pr) = page
                .items
                .into_iter()
                .find(|pr| Some(&pr.head_sha) == branch.head.as_ref())
            {
                branch.pr = Some(api::PullRequest {
                    number: pr.number,
                    url: pr.html_url,
                    state: pr.state,
                    merged: pr.merged,
                    head_sha: pr.head_sha.clone(),
                    merge_commit_sha: pr.merge_commit_sha.clone(),
                });
                if pr.merged
                    && budget.remaining() > Duration::from_millis(500)
                    && let Ok(proof) = remote_call(
                        &runtime,
                        budget,
                        github.verify_integration(
                            &remote,
                            &branch.branch_name,
                            &pr.head_sha,
                            pr.number,
                            None,
                        ),
                    )
                {
                    for physical in &p.physical {
                        if self
                            .physical(&p.project, physical)
                            .is_ok_and(|member| member.source == *source)
                        {
                            let _ = self.record_checkout_integration_from_refresh(
                                &p.project, physical, &proof, &p.actor,
                            );
                        }
                    }
                    branch.merge_proof = Some(api::MergeProof {
                        kind: "github_pull_request".into(),
                        head_sha: proof.head_sha().into(),
                        merged_into: proof.integration_branch().into(),
                        observed_at: proof.observed_at().into(),
                    });
                    branch.lifecycle = "merged".into();
                }
            }
            branch.revision += 1;
            let now = timestamp();
            self.database
                .transaction(|c| {
                    persist_branch(c, &p.project, &branch, &now, &p.actor)?;
                    observed(c, &p.project, &p.actor, &now)
                })
                .map_err(database_error)?;
            p.cursor.remote_after = branch.branch_id;
        } else {
            // Legacy cursors may carry a prefix without ordinal proofs.
            // Re-read that one source before establishing any absences.
            let mut pages = match p.cursor.remote_pages.take() {
                Some(pages) if pages.url == *url => pages,
                Some(_) => return Err(invalid(REMOTE_MOVED)),
                None => {
                    let info = remote_call(&runtime, budget, github.repository(&remote))?;
                    p.cursor.remote_cursor = None;
                    branches::RemotePages {
                        url: url.clone(),
                        default_branch: info.default_branch,
                        verifying: false,
                        rows: 0,
                        bytes: 0,
                    }
                }
            };
            let page = remote_call(
                &runtime,
                budget,
                github.list_branches(&remote, p.cursor.remote_cursor.as_deref(), 100),
            )?;
            let now = timestamp();
            let published = self
                .database
                .transaction(|c| pages.stage(c, p, source, &page, &now))
                .map_err(database_error)?;
            p.cursor.progress.remote_branch_pages =
                p.cursor.progress.remote_branch_pages.saturating_add(1);
            p.cursor.remote_cursor = page.next_cursor;
            if !published {
                p.cursor.remote_pages = Some(pages);
            } else {
                p.cursor.remote_branch_observations.insert(
                    source.clone(),
                    RemoteBranchObservation {
                        github_url: url.clone(),
                        job_id: p.id.clone(),
                        state: "fresh".into(),
                        last_success: Some(now),
                    },
                );
                p.cursor.stage = "pull_requests".into();
                p.cursor.remote_after.clear();
            }
        }
        Ok(())
    }
    // Keep the bounded refresh identity, timestamp and measurement budget
    // explicit at the single caller of this storage projection.
    #[allow(clippy::too_many_arguments)]
    fn attach_storage(
        &self,
        project: &str,
        job_id: &str,
        physical: &Physical,
        row: &mut api::Checkout,
        roots: &[api::RootInput],
        now: &str,
        budget: &Budget,
    ) -> Result<bool, ProtocolError> {
        use crate::storage::model::{Locator, Record};
        use devcoordinator2_api::storage::Kind;
        let checkout = Path::new(
            row.absolute_path
                .as_deref()
                .ok_or_else(|| invalid("checkout path is unavailable"))?,
        );
        // A non-directory or dangling link may look like a missing checkout.
        // Only the no-follow walk can confirm its allocation is still gone.
        let absent = crate::storage::fs::absent(checkout).unwrap_or(false);
        if row.immutable_generation {
            let observed = if absent {
                None
            } else {
                bounded_measure(checkout, budget)
            };
            let bytes = if absent {
                Some(0)
            } else {
                observed
                    .as_ref()
                    .and_then(|m| (!m.multiply_linked).then_some(m.bytes))
            };
            row.source_bytes = Some(0);
            row.build_bytes = bytes;
            row.local_bytes = bytes;
            row.artifact_ids.clear();
            row.locations = vec![api::Location {
                kind: "generation".into(),
                relative_path: row.relative_path.clone(),
                root_kind: row.root_kind.clone(),
                allocated_bytes: bytes,
                artifact_id: None,
            }];
            let accounting = observed
                .as_ref()
                .map(|m| format!("generation-fs-{:x}-{:x}", m.device, m.inode))
                .unwrap_or_else(|| format!("generation-{}", row.worktree_id));
            self.database.transaction(|c|{
                c.execute("DELETE FROM project_storage WHERE project_id=$1 AND worktree_id=$2",params![project,row.worktree_id])?;
                if !absent{c.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,worktree_id,kind,allocated_bytes,measured_at) VALUES($1,$2,$3,$4,'',$5,'build',$6,$7) ON CONFLICT(project_id,accounting_id) DO UPDATE SET allocated_bytes=excluded.allocated_bytes,measured_at=excluded.measured_at",params![project,physical.source,physical.id,accounting,row.worktree_id,bytes,observed.as_ref().map(|_|now)])?;}
                Ok(())
            }).map_err(database_error)?;
            return Ok(absent);
        }
        // Bound each checkout's own observations. Other copies and evidence
        // for the same repository cannot consume this copy's page. Explicit
        // bindings still include external and retired outputs for revalidation.
        let records = self
            .database
            .read(|c| {
                c.prepare(CHECKOUT_STORAGE)?
                    .query_map(
                        params![physical.id, project, row.worktree_id, row.absolute_path],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<String>>(2)?
                                    .zip(r.get::<_, Option<String>>(3)?),
                            ))
                        },
                    )?
                    .collect::<crate::database::Result<Vec<_>>>()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?;
        if records.len() > 4096 {
            return Err(invalid(
                "storage membership exceeds its fixed refresh bound",
            ));
        }
        let mut candidates = Vec::new();
        let mut root_measurement = None;
        for (id, raw, binding) in records {
            let mut record: Record = from_json(&raw).map_err(database_error)?;
            if record.artifact.artifact_id != id
                || record.artifact.repository_id.as_deref() != Some(&physical.id)
                || (binding.is_some()
                    && !matches!(
                        record.artifact.kind,
                        Kind::BuildOutput | Kind::DependencyCache
                    ))
            {
                return Err(conflict());
            }
            if let Locator::Directory { path, .. } | Locator::Mount { target: path, .. } =
                &record.locator
            {
                let path = path.clone();
                let explicit = binding.as_ref();
                let native = match &record.locator {
                    Locator::Directory { device, inode, .. }
                    | Locator::Mount { device, inode, .. } => (*device, *inode),
                    _ => unreachable!(),
                };
                let valid = explicit
                    .map(|(dev, ino)| artifacts::binding_valid(&record, &physical.id, dev, ino))
                    .unwrap_or_else(|| {
                        record.artifact.removed_at_ms.is_none()
                            && crate::storage::fs::identity(&path).is_ok_and(|pair| pair == native)
                    });
                if !valid {
                    if explicit.is_none() {
                        continue;
                    }
                    record.artifact.allocated_bytes = None;
                    record.artifact.verified_at_ms = None;
                }
                if path == checkout && record.artifact.kind == Kind::Worktree && valid {
                    root_measurement = Some(record.clone());
                }
                if ((path.starts_with(checkout) && path != checkout) || explicit.is_some())
                    && matches!(
                        record.artifact.kind,
                        Kind::BuildOutput | Kind::DependencyCache
                    )
                {
                    candidates.push((path, record));
                }
            } else {
                return Err(conflict());
            }
        }
        // Retain one shallow non-overlapping directory per allocation identity.
        candidates.sort_by_key(|(path, _)| path.components().count());
        let mut selected: Vec<(PathBuf, Record)> = Vec::new();
        let mut accounting = BTreeSet::new();
        for (path, record) in candidates {
            // Match the storage inventory projection: raw serialized artifact
            // IDs can differ for aliases of one native allocation.
            let key = crate::storage::hash(record.resource_key.as_bytes());
            if !accounting.insert(key)
                || selected.iter().any(|(parent, _)| path.starts_with(parent))
            {
                continue;
            }
            selected.push((path, record));
        }
        row.artifact_ids.clear();
        row.locations.clear();
        let mut build = if selected.is_empty() {
            None
        } else {
            Some(0u64)
        };
        let mut nested_build = Some(0u64);
        let mut external_build = Some(0u64);
        for (path, record) in &selected {
            let (relative, kind) = display_path(roots, &path.to_string_lossy());
            row.locations.push(api::Location {
                kind: "build".into(),
                relative_path: relative,
                root_kind: kind,
                allocated_bytes: record.artifact.allocated_bytes,
                artifact_id: Some(record.artifact.artifact_id.clone()),
            });
            row.artifact_ids.push(record.artifact.artifact_id.clone());
            add_optional(&mut build, record.artifact.allocated_bytes);
            if path.starts_with(checkout) {
                add_optional(&mut nested_build, record.artifact.allocated_bytes);
            } else {
                add_optional(&mut external_build, record.artifact.allocated_bytes);
            }
        }
        let observed = if row.exists == Some(true) {
            bounded_measure(checkout, budget)
        } else {
            None
        };
        let total = if absent {
            Some(0)
        } else {
            match observed.as_ref() {
                Some(m) if !m.multiply_linked => Some(m.bytes),
                Some(_) => None,
                None => root_measurement
                    .as_ref()
                    .and_then(|r| r.artifact.allocated_bytes),
            }
        };
        let source_measured_at = if observed.is_some() {
            Some(now.to_owned())
        } else {
            root_measurement
                .as_ref()
                .and_then(|r| measurement_time(r.artifact.verified_at_ms))
        };
        let common = physical.path.join(".git");
        let common_identity = crate::storage::fs::identity(&common).ok();
        let shared_key = common_identity
            .map(|(dev, ino)| format!("shared-git-{dev:x}-{ino:x}"))
            .unwrap_or_else(|| format!("shared-git-{}", physical.id));
        let cached_shared=self.database.read(|c|c.query_row("SELECT s.allocated_bytes,s.measured_at FROM project_storage s JOIN project_jobs j ON j.job_id=$4 WHERE s.project_id=$1 AND s.physical_repository_id=$2 AND s.kind='shared' AND s.accounting_id=$3 AND s.measured_at>=j.started_at ORDER BY s.measured_at DESC LIMIT 1",params![project,physical.id,shared_key,job_id],|r|Ok((r.get::<_,Option<u64>>(0)?,r.get::<_,Option<String>>(1)?))).optional().map_err(DatabaseError::from)).map_err(database_error)?;
        let (shared_bytes, shared_measured_at) = if let Some(cached) = cached_shared {
            cached
        } else {
            let measured = bounded_measure(&common, budget);
            (
                measured
                    .as_ref()
                    .and_then(|m| (!m.multiply_linked).then_some(m.bytes)),
                measured.map(|_| now.to_owned()),
            )
        };
        row.build_bytes = build;
        // The common Git allocation is a repository bucket, never a branch
        // allocation. Existing build records are subtracted exactly once.
        let includes_git = checkout == physical.path;
        let local = if includes_git {
            total.and_then(|t| shared_bytes.and_then(|g| t.checked_sub(g)))
        } else {
            total
        };
        row.source_bytes = local.and_then(|t| nested_build.and_then(|b| t.checked_sub(b)));
        row.local_bytes = local.and_then(|t| external_build.and_then(|b| t.checked_add(b)));
        if let Some(root) = &root_measurement {
            row.artifact_ids.push(root.artifact.artifact_id.clone());
        }
        let source_accounting = observed
            .as_ref()
            .map(|m| {
                format!(
                    "source-{}",
                    crate::storage::hash(format!("fs:{}:{}", m.device, m.inode).as_bytes())
                )
            })
            .or_else(|| {
                root_measurement
                    .as_ref()
                    .map(|r| format!("source-{}", crate::storage::hash(r.resource_key.as_bytes())))
            })
            .unwrap_or_else(|| format!("unmeasured-{}", row.worktree_id));
        self.database.transaction(|c|{
            c.execute("DELETE FROM project_storage WHERE project_id=$1 AND worktree_id=$2",params![project,row.worktree_id])?;
            if !absent{c.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,worktree_id,kind,allocated_bytes,measured_at) VALUES($1,$2,$3,$4,$5,$6,'source',$7,$8) ON CONFLICT(project_id,accounting_id) DO NOTHING",params![project,physical.source,physical.id,source_accounting,root_measurement.as_ref().map(|r|r.artifact.artifact_id.as_str()).unwrap_or(""),row.worktree_id,row.source_bytes,source_measured_at])?;}
            for (_,record) in &selected {let key=crate::storage::hash(record.resource_key.as_bytes());c.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,worktree_id,kind,allocated_bytes,measured_at) VALUES($1,$2,$3,$4,$5,$6,'build',$7,$8) ON CONFLICT(project_id,accounting_id) DO UPDATE SET artifact_id=excluded.artifact_id,worktree_id=excluded.worktree_id,allocated_bytes=excluded.allocated_bytes,measured_at=excluded.measured_at",params![project,physical.source,physical.id,key,record.artifact.artifact_id,row.worktree_id,record.artifact.allocated_bytes,measurement_time(record.artifact.verified_at_ms)])?;}
            c.execute("DELETE FROM project_storage WHERE project_id=$1 AND physical_repository_id=$2 AND kind='shared' AND accounting_id<>$3",params![project,physical.id,shared_key])?;
            c.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,kind,allocated_bytes,measured_at) VALUES($1,$2,$3,$4,'','shared',$5,$6) ON CONFLICT(project_id,accounting_id) DO UPDATE SET allocated_bytes=excluded.allocated_bytes,measured_at=excluded.measured_at",params![project,physical.source,physical.id,shared_key,shared_bytes,shared_measured_at])?;
            Ok(())
        }).map_err(database_error)?;
        Ok(absent)
    }
}

pub(super) fn github_observation(
    c: &Connection,
    project: &str,
    source: &str,
    github_url: Option<&str>,
) -> Result<Option<api::GithubObservation>, DatabaseError> {
    let Some(url) = github_url else {
        return Ok(None);
    };
    let row = c.query_row("SELECT s.github_observation_job_id,s.github_observation_state,s.github_observation_last_success,s.github_observation_url,j.kind,j.include_remote,j.authorized_repositories::text FROM project_sources s LEFT JOIN project_jobs j ON j.job_id=s.github_observation_job_id WHERE s.project_id=$1 AND s.repository_id=$2",params![project,source],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<bool>>(5)?,r.get::<_,Option<String>>(6)?))).optional()?;
    let Some((job_id, state, last_success, observed_url, kind, include_remote, authorized)) = row
    else {
        return Ok(None);
    };
    let Some(job_id) = job_id else {
        return Ok(None);
    };
    if observed_url.as_deref() != Some(url)
        || kind.as_deref() != Some("refresh")
        || include_remote != Some(true)
        || !matches!(
            state.as_deref(),
            Some("refreshing") | Some("fresh") | Some("failed")
        )
    {
        return Ok(None);
    }
    let authorized: Vec<String> = authorized
        .map(|raw| from_json(&raw))
        .transpose()?
        .unwrap_or_default();
    let physical=c.prepare("SELECT physical_repository_id FROM project_repository_memberships WHERE project_id=$1 AND repository_id=$2")?.query_map(params![project,source],|r|r.get::<_,String>(0))?.collect::<crate::database::Result<Vec<_>>>()?;
    if physical
        .iter()
        .any(|id| !authorized.iter().any(|allowed| allowed == id))
    {
        return Ok(None);
    }
    Ok(Some(api::GithubObservation {
        job_id,
        state: state.unwrap(),
        last_success,
    }))
}

fn initialize_remote_projection(
    database: &Database,
    p: &Pending,
    sources: &[(String, Option<String>)],
) -> Result<(), ProtocolError> {
    database.transaction(|c| {
        for (source,url) in sources {
            let Some(url)=url else {continue;};
            c.execute("UPDATE project_sources SET github_observation_job_id=$3,github_observation_state='refreshing',github_observation_url=$4,github_observation_last_success=CASE WHEN github_observation_url=$4 THEN github_observation_last_success ELSE NULL END WHERE project_id=$1 AND repository_id=$2",params![p.project,source,p.id,url])?;
        }
        Ok(())
    }).map_err(database_error)
}

pub(super) fn admission_cursor(
    c: &Connection,
    project: &str,
    physical: &[String],
    include_remote: bool,
    bare_targets: Vec<String>,
) -> Result<String, DatabaseError> {
    let mut cursor = RefreshCursor {
        bare_targets,
        ..RefreshCursor::default()
    };
    cursor.progress.repositories_total = physical.len() as u32;
    if include_remote {
        let sources = c.prepare("SELECT s.repository_id,s.github_url FROM project_sources s WHERE s.project_id=$1 AND s.github_url IS NOT NULL AND EXISTS(SELECT 1 FROM project_repository_memberships m WHERE m.project_id=s.project_id AND m.repository_id=s.repository_id AND m.physical_repository_id IN(SELECT jsonb_array_elements_text($2::jsonb))) ORDER BY s.repository_id LIMIT 129")?.query_map(params![project,json(&physical)?],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<crate::database::Result<Vec<_>>>()?;
        if sources.len() > 128 {
            return Err(invalid("refresh supports at most 128 sources").into());
        }
        for (source, url) in sources {
            let observed=c.query_row("SELECT github_observation_job_id,github_observation_state,github_observation_last_success,github_observation_url FROM project_sources WHERE project_id=$1 AND repository_id=$2",params![project,source],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?))).optional()?;
            if let Some((Some(job_id), Some(state), last_success, Some(observed_url))) = observed
                && observed_url == url
            {
                cursor.remote_branch_observations.insert(
                    source,
                    RemoteBranchObservation {
                        github_url: url,
                        job_id,
                        state,
                        last_success,
                    },
                );
            }
        }
    }
    json(&cursor)
}
fn bounded_measure(path: &Path, budget: &Budget) -> Option<crate::storage::fs::Measurement> {
    let remaining = budget.remaining().min(Duration::from_millis(250));
    if remaining < Duration::from_millis(5) {
        return None;
    }
    crate::storage::fs::MeasurementCursor::new(path)
        .ok()?
        .step(100_000, remaining)
        .ok()
        .flatten()
}
fn measurement_time(ms: Option<u64>) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms?) * 1_000_000)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

fn git(physical: &Physical, args: &[&str], budget: &Budget) -> Result<Vec<u8>, ProtocolError> {
    git_with_limit(physical, args, budget, GIT_TIMEOUT)
}

fn git_with_limit(
    physical: &Physical,
    args: &[&str],
    budget: &Budget,
    limit: Duration,
) -> Result<Vec<u8>, ProtocolError> {
    if physical.uid == 0 {
        return Err(denied("a registered non-root source owner is required"));
    }
    let gid = crate::systemd::primary_gid(physical.uid)
        .map_err(|_| denied("registered source owner is unavailable"))?;
    if budget.remaining() < Duration::from_millis(50) {
        return Err(ProtocolError::new(ErrorCode::Busy, GIT_BUDGET_EXHAUSTED));
    }
    let owner = Some((physical.uid, gid));
    let timeout = limit.min(budget.remaining());
    // Inventories and commit pages must be complete before they can
    // replace a previously observed snapshot. A preview can split a row
    // or end exactly at a record boundary and silently omit later refs.
    let output = if matches!(args.first().copied(), Some("for-each-ref" | "log")) {
        run_git_arguments_complete(&physical.path, owner, args, timeout, GIT_AUDIT_OUTPUT_LIMIT)
    } else {
        run_git_arguments(&physical.path, owner, args, timeout)
    }
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => denied("source owner unavailable"),
        std::io::ErrorKind::TimedOut => ProtocolError::new(ErrorCode::Busy, GIT_TIMED_OUT),
        std::io::ErrorKind::InvalidData => invalid(match args.first().copied() {
            Some("worktree") => WORKTREE_BYTES_LIMIT,
            Some("for-each-ref") => REF_BYTES_LIMIT,
            _ => "Git observation exceeds its output limit",
        }),
        _ => ProtocolError::new(ErrorCode::InternalError, "Git observation unavailable"),
    })?;
    if !output.status.success() {
        if output
            .stderr
            .windows(b"Permission denied".len())
            .any(|window| window == b"Permission denied")
        {
            return Err(denied("source owner unavailable"));
        }
        return Err(ProtocolError::new(
            ErrorCode::InternalError,
            "Git observation failed; previous snapshot retained",
        ));
    }
    // Git can skip a broken reference, warn on stderr and still exit zero.
    if matches!(args.first().copied(), Some("for-each-ref" | "worktree"))
        && !output.stderr.is_empty()
    {
        return Err(invalid(INCOMPLETE_GIT));
    }
    Ok(output.stdout)
}

// Read the identity and status in one command. A clean checkout at a
// different commit (or on a different branch) is not evidence for the
// earlier inventory. Only the leading headers are text, paths may be binary.
fn checkout_dirty(row: &api::Checkout, status: &[u8]) -> Result<bool, ProtocolError> {
    let mut oid = None;
    let mut branch = None;
    let mut dirty = false;
    for field in status.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        if let Some(value) = field.strip_prefix(b"# branch.oid ") {
            oid = Some(value);
        } else if let Some(value) = field.strip_prefix(b"# branch.head ") {
            branch = Some(value);
        } else if !field.starts_with(b"# ") {
            dirty = true;
            break;
        }
    }
    let expected = row.head.as_deref().map(|head| {
        if head.bytes().all(|b| b == b'0') {
            "(initial)"
        } else {
            head
        }
    });
    if expected.is_none()
        || oid != expected.map(str::as_bytes)
        || branch
            != Some(
                row.branch_name
                    .as_deref()
                    .unwrap_or("(detached)")
                    .as_bytes(),
            )
        || (!dirty && status.last() != Some(&0))
    {
        return Err(ProtocolError::new(
            ErrorCode::ConfigurationConflict,
            HEAD_CHANGED,
        ));
    }
    Ok(dirty)
}

// Worktree and branch listings come from distinct commands. An unborn
// branch has a zero HEAD and no ref. Detached copies have no local branch.
fn matching_heads(refs: &[LocalBranch], worktrees: &[Worktree]) -> Result<bool, ProtocolError> {
    let heads: BTreeMap<_, _> = refs
        .iter()
        .map(|b| (b.name.as_str(), b.head.as_str()))
        .collect();
    if heads.len() != refs.len() {
        return Err(invalid(INCOMPLETE_GIT));
    }
    Ok(worktrees.iter().all(|worktree| {
        let Some(name) = worktree.branch.as_deref() else {
            return true;
        };
        let Some(head) = worktree.head.as_deref() else {
            return false;
        };
        match heads.get(name) {
            Some(observed) => *observed == head,
            None => head.bytes().all(|b| b == b'0'),
        }
    }))
}

/// The bare record describes the store itself, never a primary checkout.
/// Inspect only the two explicitly supplied names for this working copy.
pub(super) fn bare_member(
    bytes: &[u8],
    path: &Path,
    original: &Path,
    common: &Path,
) -> Option<(String, Option<String>)> {
    let rows = parse_worktrees(bytes).ok()?;
    let (store, copies) = rows.split_first()?;
    if !store.bare
        || Path::new(&store.path).canonicalize().ok()?.as_path() != common
        || copies.iter().any(|row| row.bare)
    {
        return None;
    }
    let mut matches = copies
        .iter()
        .filter(|row| Path::new(&row.path) == path || Path::new(&row.path) == original);
    let copy = matches.next()?;
    if matches.next().is_some()
        || copy.prunable
        || copy.branch.as_ref().is_some_and(|s| s.len() > 512)
    {
        return None;
    }
    Some((copy.head.clone()?, copy.branch.clone()))
}

fn parse_worktrees(bytes: &[u8]) -> Result<Vec<Worktree>, ProtocolError> {
    if bytes.len() > crate::repository::WORKTREE_LIST_OUTPUT_LIMIT {
        return Err(invalid(WORKTREE_BYTES_LIMIT));
    }
    if !bytes.ends_with(&[0, 0]) {
        return Err(invalid(INCOMPLETE_GIT));
    }
    let mut rows = Vec::new();
    let mut current = Worktree::default();
    let mut detached = false;
    for field in bytes.split(|b| *b == 0) {
        if field.is_empty() {
            if !current.path.is_empty() {
                if current.bare {
                    if current.head.is_some() || current.branch.is_some() || detached {
                        return Err(invalid(INCOMPLETE_GIT));
                    }
                } else if current.head.is_none() || current.branch.is_some() == detached {
                    return Err(invalid(INCOMPLETE_GIT));
                }
                detached = false;
                rows.push(std::mem::take(&mut current));
            }
            continue;
        }
        let field = std::str::from_utf8(field)
            .map_err(|_| invalid("Git checkout paths must be valid UTF-8"))?;
        if let Some(path) = field.strip_prefix("worktree ") {
            if !current.path.is_empty() {
                return Err(invalid(INCOMPLETE_GIT));
            }
            if !Path::new(path).is_absolute() || path.len() > 4096 {
                return Err(invalid("Git checkout path is invalid"));
            }
            current.path = path.into();
        } else if current.path.is_empty() {
            return Err(invalid(INCOMPLETE_GIT));
        } else if let Some(head) = field.strip_prefix("HEAD ") {
            if !valid_sha(head) || current.head.is_some() {
                return Err(invalid(INCOMPLETE_GIT));
            }
            current.head = Some(head.into());
        } else if let Some(branch) = field.strip_prefix("branch refs/heads/") {
            if branch.is_empty() || current.branch.is_some() {
                return Err(invalid(INCOMPLETE_GIT));
            }
            current.branch = Some(branch.into());
        } else if field == "detached" {
            if detached {
                return Err(invalid(INCOMPLETE_GIT));
            }
            detached = true;
        } else if field == "locked" || field.starts_with("locked ") {
            current.locked = true;
        } else if field == "prunable" || field.starts_with("prunable ") {
            current.prunable = true;
        } else if field == "bare" {
            current.bare = true;
        }
    }
    if rows.iter().map(|w| &w.path).collect::<BTreeSet<_>>().len() != rows.len() {
        return Err(invalid(INCOMPLETE_GIT));
    }
    if rows.is_empty() {
        return Err(invalid("Git returned no complete checkout inventory"));
    }
    Ok(rows)
}
fn parse_refs(bytes: &[u8]) -> Result<Vec<LocalBranch>, ProtocolError> {
    if bytes.len() > GIT_AUDIT_OUTPUT_LIMIT {
        return Err(invalid(REF_BYTES_LIMIT));
    }
    if !bytes.is_empty() && !bytes.ends_with(&[0, b'\n']) {
        return Err(invalid(INCOMPLETE_GIT));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("Git refs are not valid UTF-8"))?;
    let mut result = Vec::new();
    for line in text.split_terminator('\n') {
        let fields = line.split('\0').collect::<Vec<_>>();
        if fields.len() != 4 || !fields[3].is_empty() {
            return Err(invalid("Git branch observation is malformed"));
        }
        let Some(name) = fields[0].strip_prefix("refs/heads/") else {
            return Err(invalid(INCOMPLETE_GIT));
        };
        if name.is_empty() || name.len() > 512 || !valid_sha(fields[1]) {
            return Err(invalid("Git branch observation is invalid"));
        }
        result.push(LocalBranch {
            name: name.into(),
            head: fields[1].into(),
            upstream: (!fields[2].is_empty()).then(|| fields[2].into()),
        });
    }
    Ok(result)
}
fn parse_commits(bytes: &[u8]) -> Result<Vec<api::Commit>, ProtocolError> {
    let mut fields = bytes.split(|b| *b == 0).collect::<Vec<_>>();
    if fields.last() == Some(&&b""[..]) {
        fields.pop();
    }
    if fields.len() % 5 != 0 {
        return Err(invalid("Git commit observation is malformed"));
    }
    let mut commits = Vec::new();
    for chunk in fields.chunks_exact(5) {
        let fields = chunk
            .iter()
            .map(|v| {
                std::str::from_utf8(v)
                    .map(str::to_owned)
                    .map_err(|_| invalid("Git commit metadata is not UTF-8"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let parents = fields[1]
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !valid_sha(&fields[0]) || parents.iter().any(|p| !valid_sha(p)) {
            return Err(invalid("Git commit identity is malformed"));
        }
        commits.push(api::Commit {
            sha: fields[0].clone(),
            parents,
            subject: fields[2].clone(),
            author: fields[3].clone(),
            authored_at: fields[4].clone(),
        });
    }
    Ok(commits)
}
fn valid_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(super) fn persist_branch(
    c: &Connection,
    project: &str,
    row: &api::Branch,
    now: &str,
    actor: &str,
) -> Result<(), DatabaseError> {
    let mut row = row.clone();
    let mut previous = None;
    if let Some(raw)=c.query_row("SELECT record_json::text FROM project_branches WHERE project_id=$1 AND branch_id=$2 FOR UPDATE",params![project,row.branch_id],|r|r.get::<_,String>(0)).optional()? {
        let current:api::Branch=from_json(&raw)?;
        row.intent=current.intent;row.outcome=current.outcome;row.owner=current.owner;row.next_action=current.next_action;row.task_id=current.task_id;
        if row.merge_proof.as_ref().is_none_or(|proof|Some(&proof.head_sha)!=row.head.as_ref()){row.lifecycle=current.lifecycle.clone();}
        previous=Some((current.revision,current.lifecycle));
    }
    branches::reconcile_head(&mut row);
    if let Some((revision, lifecycle)) = previous {
        row.revision = revision.saturating_add(u32::from(row.lifecycle != lifecycle));
    }
    c.execute("UPDATE project_branches SET head=$3,local_present=$4,remote_present=$5,lifecycle=$6,revision=$7,record_json=$8::jsonb,observed_at=$9,updated_at=$9,updated_by=$10 WHERE project_id=$1 AND branch_id=$2",params![project,row.branch_id,row.head,row.local_present,row.remote_present,row.lifecycle,row.revision,json(&row)?,now,actor])?;
    Ok(())
}
fn remote_call<T>(
    runtime: &tokio::runtime::Runtime,
    budget: &Budget,
    future: impl std::future::Future<Output = Result<T, github::GithubError>>,
) -> Result<T, ProtocolError> {
    runtime
        .block_on(async { tokio::time::timeout(budget.remaining(), future).await })
        .map_err(|_| {
            ProtocolError::new(ErrorCode::Busy, "remote refresh step reached its deadline")
        })?
        .map_err(|_| {
            ProtocolError::new(
                ErrorCode::InternalError,
                "GitHub refresh unavailable; cached facts retained",
            )
        })
}
fn verify_checkout_common(
    physical: &Physical,
    path: &Path,
    budget: &Budget,
) -> Result<(), ProtocolError> {
    // A directory can still stat successfully after its execute/read bits are
    // removed. Probe one directory handle so an inaccessible owner boundary is
    // typed as unavailable before Git identity checks; identity mismatches and
    // malformed repositories continue through the strict guards below.
    if let Err(error) = std::fs::read_dir(path)
        && error.kind() == std::io::ErrorKind::PermissionDenied
    {
        return Err(denied("source owner unavailable"));
    }
    crate::storage::fs::identity(path)
        .map_err(|_| invalid("checkout physical identity is unavailable"))?;
    let current = Physical {
        path: path.to_path_buf(),
        ..physical.clone()
    };
    let common = git(
        &current,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        budget,
    )?;
    let common =
        std::str::from_utf8(&common).map_err(|_| invalid("checkout Git identity is invalid"))?;
    let common = Path::new(common.strip_suffix('\n').unwrap_or(common));
    let observed = crate::storage::fs::identity(common)
        .map_err(|_| invalid("checkout Git identity is unavailable"))?;
    let common_path = physical.module.as_ref().map_or_else(
        || physical.path.join(".git"),
        |module| module.common.clone(),
    );
    let expected = crate::storage::fs::identity(&common_path)
        .map_err(|_| invalid("registered Git identity is unavailable"))?;
    if observed != expected {
        return Err(ProtocolError::new(
            ErrorCode::ConfigurationConflict,
            "checkout belongs to a different physical Git source",
        ));
    }
    Ok(())
}
const DEPLOYMENT_REFERENCES: &str = r#"
    SELECT deployment_id,name,number,kind,state FROM (SELECT d.deployment_id,d.name,NULL::bigint AS number,'source'::text AS kind,d.state FROM deployments d JOIN worktrees w ON w.worktree_id=d.worktree_id
    WHERE d.repository_id=$1 AND w.worktree_path=$2 AND d.state NOT IN('removed','retired')
    UNION ALL
    SELECT d.deployment_id,d.name,g.number,
        CASE WHEN g.number=d.current_generation THEN 'current' WHEN g.number=d.previous_generation THEN 'rollback' ELSE 'historical' END,g.state FROM generations g JOIN deployments d USING(deployment_id)
    WHERE d.repository_id=$1 AND g.path=$2
    UNION ALL
    SELECT d.deployment_id,d.name,o.number,
        CASE WHEN o.number=d.current_generation THEN 'current_source' ELSE 'rollback_source' END,d.state FROM generation_source_origins o JOIN deployments d USING(deployment_id)
    WHERE d.repository_id=$1 AND o.path=$2 AND o.number IN(d.current_generation,d.previous_generation) AND d.state NOT IN('removed','retired')) refs
    ORDER BY CASE kind WHEN 'current' THEN 0 WHEN 'rollback' THEN 1 WHEN 'source' THEN 2 WHEN 'current_source' THEN 3 WHEN 'rollback_source' THEN 4 ELSE 5 END,deployment_id,number LIMIT 65"#;

fn decorate_deployment_checkout(
    references: &mut crate::database::Statement<'_>,
    physical: &Physical,
    row: &mut api::Checkout,
    retained_data: &BTreeSet<PathBuf>,
) -> Result<(), DatabaseError> {
    let path = row
        .absolute_path
        .as_deref()
        .ok_or_else(|| DatabaseError::Domain(invalid("checkout path is unavailable")))?;
    let mut refs = references
        .query_map(params![physical.id, path], |r| {
            Ok(api::DeploymentReference {
                deployment_id: r.get(0)?,
                name: r.get(1)?,
                generation: r.get(2)?,
                kind: r.get(3)?,
                state: r.get(4)?,
            })
        })?
        .collect::<crate::database::Result<Vec<_>>>()?;
    row.immutable_generation = row.role != "primary"
        && !refs.iter().any(|r| r.kind == "source")
        && refs
            .iter()
            .any(|r| matches!(r.kind.as_str(), "current" | "rollback" | "historical"));
    row.protection_reasons.retain(|r| {
        !matches!(
            r.as_str(),
            "checkout is a deployment source"
                | "checkout contains retained process data"
                | "current deployment generation"
                | "rollback deployment generation"
                | "retire through owning deployment lifecycle"
        )
    });
    if crate::deployment_state::retained::overlaps(retained_data, Path::new(path)) {
        row.protection_reasons
            .push("checkout contains retained process data".into());
    }
    if row.role != "primary" {
        if !refs.is_empty() {
            row.role = "deployment".into();
        } else if row.role == "deployment" {
            row.role = if Path::new(path) == physical.path {
                "clone"
            } else {
                "worktree"
            }
            .into();
        }
    }
    if refs.iter().any(|r| r.kind == "current") {
        row.protection_reasons
            .push("current deployment generation".into());
        if row.immutable_generation {
            row.lifecycle = "active".into();
        }
    } else if refs.iter().any(|r| r.kind == "rollback") {
        row.protection_reasons
            .push("rollback deployment generation".into());
        if row.immutable_generation {
            row.lifecycle = "paused".into();
        }
    } else if row.immutable_generation {
        row.lifecycle = "ready".into();
        row.protection_reasons
            .push("retire through owning deployment lifecycle".into());
    }
    if refs.iter().any(|r| {
        matches!(
            r.kind.as_str(),
            "source" | "current_source" | "rollback_source"
        )
    }) {
        row.protection_reasons
            .push("checkout is a deployment source".into());
    }
    if refs.len() > 64 {
        refs.truncate(64);
        row.details_omitted = true;
    }
    row.deployment_references = refs;
    Ok(())
}
