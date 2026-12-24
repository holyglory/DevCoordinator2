mod cleanup_groups;

use super::{
    StorageService, blocked, conflict, db_error, hash, json,
    model::{Context, Discovery, Repository, atom},
    parse, unavailable,
};
use crate::database::OptionalExtension;
use crate::{access::Caller, database::DatabaseError, events::NewEvent};
use cleanup_groups::{GroupOutcome, Shutdown, Step};
use devcoordinator2_api::{
    ClientKind, ProtocolError,
    results::{OtherOwnedEvent, OwnedEvent},
    storage as api,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::watch;

/// Storage providers return both reason codes and human-readable errors.
/// Only a bounded reason or the protocol class belongs in a job or receipt.
fn storage_reason(reason: &str) -> Option<&str> {
    match reason {
        crate::project::INCOMPLETE_INVENTORY => Some("checkout_git_inventory_incomplete"),
        code if crate::maintenance::is_error_code(code) => Some(code),
        _ => None,
    }
}

pub(super) fn storage_error_code(error: &ProtocolError) -> String {
    storage_reason(&error.message).map_or_else(|| error.code.to_string(), str::to_owned)
}

fn checkout_error_code(error: &ProtocolError) -> String {
    storage_reason(&error.message)
        .unwrap_or("checkout_review_failed")
        .into()
}

/// Private discovery state is retained by the active job, never an API reply.
pub struct ScanCursor {
    job_id: String,
    context: Context,
    sequence: u64,
    discovery: super::native::DiscoveryCursor,
    reconciliation: Option<super::reconcile::ReconcileCursor>,
    last_rows: u64,
    last_bytes: u64,
    failure: Option<ProtocolError>,
    #[cfg(feature = "root-acceptance")]
    request_key: String,
}

pub(super) enum ReviewWait {
    Maintenance(std::time::Instant),
    Retry(std::time::Instant),
}

struct ScanJob {
    service: StorageService,
    id: String,
    cursor: std::sync::Mutex<Option<ScanCursor>>,
    revalidation: bool,
    target_cursor: std::sync::Mutex<Option<super::revalidate::RevalidationCursor>>,
    checkout_review: bool,
    review_cursor: std::sync::Mutex<Option<super::lifecycle::CheckoutReviewCursor>>,
}

pub(super) fn initial_progress() -> api::ScanProgress {
    api::ScanProgress {
        phase: "preparing".into(),
        steps_completed: 0,
        last_success_at_ms: None,
        retry_reason: None,
    }
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        // Shutdown and abandoned maintenance submissions can leave the loop
        // without another step. Discard only this worker's live progress.
        self.set_review_wait(None);
        self.service
            .scan_progress
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.id);
    }
}

#[cfg(test)]
pub(super) fn scan_job_for_test(
    service: StorageService,
    id: String,
    cursor: Option<ScanCursor>,
) -> std::sync::Arc<dyn crate::maintenance::Job> {
    assert!(service.begin_job(&id).unwrap().is_some());
    std::sync::Arc::new(ScanJob {
        service,
        id,
        cursor: std::sync::Mutex::new(cursor),
        revalidation: false,
        target_cursor: std::sync::Mutex::new(None),
        checkout_review: false,
        review_cursor: std::sync::Mutex::new(None),
    })
}

// A continuation is paced by the maintenance scheduler. Amortize admission
// for cached entries without extending the wall-clock slice.
const DISCOVERY_ENTRIES: usize = 4096;

impl crate::maintenance::Job for ScanJob {
    fn name(&self) -> &'static str {
        if self.checkout_review {
            "storage_checkout_review"
        } else if self.revalidation {
            "storage_revalidation"
        } else {
            "storage_discovery"
        }
    }
    fn key(&self) -> String {
        format!("storage:{}", self.id)
    }
    fn run(
        &self,
        budget: &mut crate::maintenance::Budget,
        _cursor: Option<String>,
    ) -> crate::maintenance::JobResult {
        use crate::maintenance::{JobResult, JobStatus};
        self.set_review_wait(None);
        if budget.exhausted() {
            return JobResult {
                status: JobStatus::Continue {
                    cursor: self.id.clone(),
                },
                rows: 0,
                bytes: 0,
            };
        }
        let mut cursor = self
            .cursor
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let native_budget = super::native::DiscoveryBudget {
            entries: DISCOVERY_ENTRIES,
            elapsed: budget.remaining().min(Duration::from_millis(25)),
        };
        let result = if self.checkout_review {
            let mut review = self
                .review_cursor
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let limits = super::native::CheckoutReviewBudget::default();
            let result = self.service.execute_checkout_review_step(
                &self.id,
                &mut review,
                super::native::CheckoutReviewBudget {
                    elapsed: budget.remaining().min(limits.elapsed),
                    ..limits
                },
            );
            if let Some(state) = review.as_ref() {
                budget.consume(state.last_rows, state.last_bytes);
            }
            result
        } else if self.revalidation {
            let mut target = self
                .target_cursor
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            self.service
                .execute_revalidate_step(&self.id, &mut target, native_budget)
        } else {
            self.service
                .execute_scan_step(&self.id, &mut cursor, native_budget)
        };
        if let Some(state) = cursor.as_ref() {
            budget.consume(state.last_rows, state.last_bytes);
        }
        let status = match result {
            Ok(true) => JobStatus::Complete,
            Ok(false) => JobStatus::Continue {
                cursor: self.id.clone(),
            },
            // Classify the original error before discarding diagnostics.
            Err(error) if Self::is_transient_error(&error) => JobStatus::Retry {
                reason: storage_error_code(&error),
            },
            Err(error) => JobStatus::Failed {
                reason: if self.checkout_review {
                    checkout_error_code(&error)
                } else {
                    storage_error_code(&error)
                },
            },
        };
        JobResult {
            status,
            rows: budget.rows(),
            bytes: budget.bytes(),
        }
    }
}

impl ScanJob {
    fn set_review_wait(&self, wait: Option<ReviewWait>) {
        if self.checkout_review {
            let mut active = self
                .service
                .review_waits
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match wait {
                Some(wait) => {
                    active.insert(self.id.clone(), wait);
                }
                None => {
                    active.remove(&self.id);
                }
            }
        }
    }

    fn is_transient_error(error: &ProtocolError) -> bool {
        error.code == devcoordinator2_api::ErrorCode::Busy
            || (error.code == devcoordinator2_api::ErrorCode::StorageUnavailable
                && error.message == "storage_database_unavailable")
    }
}

#[cfg(feature = "root-acceptance")]
const ROOT_ACCEPTANCE_SCAN_BARRIER_TIMEOUT: Duration = Duration::from_secs(300);

fn scan_after_request(now: u64, last_started: Option<u64>) -> u64 {
    last_started
        .map(|at| at.saturating_add(super::STORAGE_SCAN_MIN_GAP_MS))
        .unwrap_or(now.saturating_add(1000))
        .max(now)
}

fn scan_after_completion(now: u64) -> u64 {
    now.saturating_add(super::STORAGE_SCAN_MIN_GAP_MS)
}

impl StorageService {
    pub fn execute_scan_step(
        &self,
        id: &str,
        cursor: &mut Option<ScanCursor>,
        budget: super::native::DiscoveryBudget,
    ) -> Result<bool, ProtocolError> {
        let result = self.advance_scan(id, cursor, budget);
        let mut active = self
            .scan_progress
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match &result {
            Ok(false) => {
                let progress = active.entry(id.into()).or_insert_with(initial_progress);
                progress.steps_completed = progress.steps_completed.saturating_add(1);
                progress.last_success_at_ms = Some(self.now_ms());
                progress.retry_reason = None;
                if let Some(state) = cursor {
                    progress.phase = if state.reconciliation.is_some() {
                        "reconciling"
                    } else {
                        state.discovery.phase()
                    }
                    .into();
                }
            }
            Err(error) if ScanJob::is_transient_error(error) => {
                let reason = if error.code == devcoordinator2_api::ErrorCode::Busy {
                    "ownership_busy"
                } else {
                    "storage_database_unavailable"
                };
                active
                    .entry(id.into())
                    .or_insert_with(initial_progress)
                    .retry_reason = Some(reason.into());
            }
            _ => {
                active.remove(id);
            }
        }
        result
    }

    fn advance_scan(
        &self,
        id: &str,
        cursor: &mut Option<ScanCursor>,
        budget: super::native::DiscoveryBudget,
    ) -> Result<bool, ProtocolError> {
        if cursor.as_ref().is_some_and(|state| state.job_id != id) {
            return Err(blocked("storage_scan_cursor_mismatch"));
        }
        let job = self.job(id)?;
        if job.kind != "scan" {
            return Err(blocked("storage_job_is_not_scan"));
        }
        if matches!(
            job.state,
            api::JobState::Cancelling | api::JobState::Cancelled
        ) {
            if matches!(job.state, api::JobState::Cancelling) {
                if !super::scan_pages::discard(&self.database, id)? {
                    return Ok(false);
                }
                self.finish(id, api::JobState::Cancelled, None)?;
            }
            *cursor = None;
            return Ok(true);
        }
        if cursor.is_none() {
            let raw = self
                .database
                .read(|connection| {
                    Ok(connection.query_row(
                        "SELECT request_json FROM storage_jobs WHERE job_id=$1",
                        [id],
                        |row| row.get::<_, String>(0),
                    )?)
                })
                .map_err(db_error)?;
            let request: api::Scan = parse(&raw)?;
            let mut context =
                self.context_for_root(request.root.as_ref(), request.repository_id.as_deref())?;
            context.scan_repository_id = request.repository_id;
            let pass = super::scan_pages::ScanPass::open(self, id)?;
            let sequence = pass.sequence;
            context.scan_pass = Some(pass);
            *cursor = Some(ScanCursor {
                job_id: id.into(),
                context,
                sequence,
                discovery: super::native::DiscoveryCursor::default(),
                reconciliation: None,
                last_rows: 0,
                last_bytes: 0,
                failure: None,
                #[cfg(feature = "root-acceptance")]
                request_key: request.idempotency_key,
            });
            return Ok(false);
        }
        let state = cursor.as_mut().expect("scan cursor initialized");
        state.last_rows = 0;
        state.last_bytes = 0;
        if let Some(reconciliation) = state.reconciliation.as_mut() {
            let (complete, rows, bytes) = reconciliation.step(self, budget.elapsed)?;
            state.last_rows = rows;
            state.last_bytes = bytes;
            if !complete {
                return Ok(false);
            }
            if let Some(error) = state.failure.take() {
                *cursor = None;
                return Err(error);
            }
            self.finish(id, api::JobState::Completed, None)?;
            self.wake.notify_one();
            if state.context.scan_root.is_none() {
                self.queue_due_cleanup(state.context.scan_repository_id.as_deref())?;
            }
            *cursor = None;
            return Ok(true);
        }
        // Native continuations retain the start of older observations; newly
        // acquired evidence uses this batch's actual clock instead of scan start.
        state.context.now_ms = self.now_ms();
        let result = self
            .backend
            .discover_step(&state.context, &mut state.discovery, budget);
        let result = match result {
            Ok(Some(result)) => result,
            Ok(None) => return Ok(false),
            // Resume the same observation page after temporary ownership
            // contention or loss of the authority connection.
            Err(error) if ScanJob::is_transient_error(&error) => return Err(error),
            Err(error) => {
                state.reconciliation = Some(super::reconcile::ReconcileCursor::new(
                    self,
                    Discovery {
                        scan_root: state.context.scan_root.clone(),
                        repository_id: state.context.scan_repository_id.clone(),
                        coverage_gaps: vec!["discovery_failed".into()],
                        ..Discovery::default()
                    },
                    state.sequence,
                )?);
                state.failure = Some(error);
                return Ok(false);
            }
        };
        #[cfg(feature = "root-acceptance")]
        if self
            .config
            .unit_prefix
            .starts_with("devcoordinator2-rustint-")
        {
            let barrier = self.config.state_dir.join("storage-pause-scan");
            if std::fs::read_to_string(&barrier).ok().as_deref() == Some(state.request_key.as_str())
            {
                std::fs::write(barrier.with_extension("ready"), id)
                    .map_err(|_| blocked("fixture_scan_barrier_unavailable"))?;
                let deadline = std::time::Instant::now() + ROOT_ACCEPTANCE_SCAN_BARRIER_TIMEOUT;
                while barrier.exists() {
                    if std::time::Instant::now() >= deadline {
                        return Err(blocked("fixture_scan_barrier_timeout"));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        let mut reconcile = super::reconcile::ReconcileCursor::new(self, result, state.sequence)?;
        reconcile.use_pages(
            state.context.scan_pass.clone().expect("durable scan pass"),
            state.discovery.oldest_source_at_ms(),
        );
        state.reconciliation = Some(reconcile);
        Ok(false)
    }
    fn has_intent(&self, job: &str, record: &super::model::Record) -> Result<bool, ProtocolError> {
        let job = job.to_owned();
        let record = record.clone();
        self.database.read(move |c| {
            let intent = c.query_row("SELECT fingerprint,revision FROM storage_item_intents WHERE job_id=$1 AND artifact_id=$2",
                crate::database::params![job,record.artifact.artifact_id], |r| Ok((r.get::<_,String>(0)?,super::super_sql_u64(r.get::<_,i64>(1)?)?))).optional()?;
            match intent {
                None => Ok(false),
                Some((fingerprint, revision)) if fingerprint == record.fingerprint && revision == record.artifact.revision => Ok(true),
                _ => Err(DatabaseError::Domain(conflict("cleanup_intent_changed"))),
            }
        }).map_err(db_error)
    }

    fn persist_intent(
        &self,
        job: &str,
        record: &super::model::Record,
        plan: &super::StoredPlan,
        shutdown: Shutdown<'_>,
    ) -> Result<Step, ProtocolError> {
        let job = job.to_owned();
        let record = record.clone();
        self.database
            .transaction(move |c| {
                let state: String = c.query_row(
                    "SELECT state FROM storage_jobs WHERE job_id=$1 FOR UPDATE",
                    [&job],
                    |r| r.get(0),
                )?;
                if state != "running" {
                    return Err(DatabaseError::Domain(blocked("cleanup_cancelled")));
                }
                // Native checks may take seconds. Bind their result to the
                // selected project facts again as the intent becomes durable.
                if let Some(data) = &plan.checkout_removal {
                    Self::checkout_execution_revision(c, data, false)?;
                    plan.require_owners(c)?;
                    data.require_output(c, &record)?;
                }
                let revision: i64 = c.query_row(
                    "SELECT revision FROM storage_artifacts WHERE artifact_id=$1 FOR UPDATE",
                    [&record.artifact.artifact_id],
                    |r| r.get(0),
                )?;
                if revision != record.artifact.revision as i64 {
                    return Err(DatabaseError::Domain(conflict("artifact_changed")));
                }
                // Admission can wait for either row. Once the intent starts,
                // finish the effect and receipt before yielding to shutdown.
                if shutdown.requested() {
                    return Ok(Step::Paused);
                }
                let now = self.now_ms();
                if now >= plan.public.expires_at_ms {
                    return Err(DatabaseError::Domain(blocked("plan_expired")));
                }
                c.execute(
                    "INSERT INTO storage_item_intents VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                    crate::database::params![
                        job,
                        record.artifact.artifact_id,
                        record.fingerprint,
                        { revision },
                        now as i64
                    ],
                )?;
                Ok(Step::Complete)
            })
            .map_err(db_error)
    }

    fn commit_item(
        &self,
        job_id: &str,
        mut record: super::model::Record,
        receipt: api::ItemReceipt,
        added: u64,
    ) -> Result<api::Job, ProtocolError> {
        let job_id = job_id.to_owned();
        let now = self.now_ms();
        self.database.transaction(move|c|{
            let value=c.query_row("SELECT job_json FROM storage_jobs WHERE job_id=$1 FOR UPDATE",[&job_id],|r|r.get::<_,String>(0))?;
            record.update_sequence = super::next_sequence(c)?;
            let mut job:api::Job=parse(&value).map_err(DatabaseError::Domain)?;
            let step=job.receipts.len() as u32;
            let changed=c.execute("UPDATE storage_artifacts SET removed_at_ms=$1,revision=$2,record_json=$3,updated_at_ms=$4 WHERE artifact_id=$5 AND revision=$6",crate::database::params![record.artifact.removed_at_ms.map(|n|n as i64),record.artifact.revision as i64,json(&record).map_err(DatabaseError::Domain)?,now as i64,record.artifact.artifact_id,(record.artifact.revision-1) as i64])?;
            if changed != 1 { return Err(DatabaseError::Domain(conflict("artifact_changed"))); }
            c.execute("INSERT INTO storage_item_receipts VALUES($1,$2,$3,$4)",crate::database::params![job_id,receipt.artifact_id,step,json(&receipt).map_err(DatabaseError::Domain)?])?;
            job.receipts.push(receipt);job.reclaimed_bytes=job.reclaimed_bytes.saturating_add(added);
            if job.receipts.last().is_some_and(|r| matches!(r.status.as_str(),"removed"|"partial") && r.space_change.is_none() && r.code.as_deref()!=Some("removed_shared_reference")) && record.artifact.kind != api::Kind::Mount {
                job.unmeasured_items += 1;
            }
            // Preserve a cancellation committed while the native step was running.
            c.execute("UPDATE storage_jobs SET job_json=$1 WHERE job_id=$2",crate::database::params![json(&job).map_err(DatabaseError::Domain)?,job_id])?;
            Ok(job)
        }).map_err(db_error)
    }

    fn begin_job(&self, id: &str) -> Result<Option<api::Job>, ProtocolError> {
        let id = id.to_owned();
        let now = self.now_ms();
        let claimed = self
            .database
            .transaction(move |c| {
                let value = c.query_row(
                    "SELECT job_json FROM storage_jobs WHERE job_id=$1 FOR UPDATE",
                    [&id],
                    |r| r.get::<_, String>(0),
                )?;
                let mut job: api::Job = parse(&value).map_err(DatabaseError::Domain)?;
                if matches!(job.state, api::JobState::Cancelling) {
                    Self::complete_cancellation(c, &mut job, now)?;
                    c.execute(
                        "UPDATE storage_jobs SET state='cancelled',job_json=$1 WHERE job_id=$2",
                        crate::database::params![json(&job).map_err(DatabaseError::Domain)?, id],
                    )?;
                    return Ok(Some(job));
                }
                if !matches!(job.state, api::JobState::Queued) {
                    return Ok(None);
                }
                job.state = api::JobState::Running;
                job.started_at_ms.get_or_insert(now);
                c.execute(
                    "UPDATE storage_jobs SET state='running',job_json=$1 WHERE job_id=$2",
                    crate::database::params![json(&job).map_err(DatabaseError::Domain)?, id],
                )?;
                Ok(Some(job))
            })
            .map_err(db_error)?;
        if let Some(job) = &claimed
            && matches!(job.state, api::JobState::Cancelled)
        {
            self.publish(job, "finished");
            return Ok(None);
        }
        Ok(claimed)
    }

    pub(crate) fn context(&self) -> Result<Context, ProtocolError> {
        self.context_for_root(None, None)
    }

    pub(super) fn context_for_root(
        &self,
        selected: Option<&api::ScanRoot>,
        repository: Option<&str>,
    ) -> Result<Context, ProtocolError> {
        self.context_until(selected, repository, Shutdown::default())?
            .ok_or_else(|| blocked("storage_worker_interrupted"))
    }

    // A single context can require a native Git probe per repository and
    // thousands of checkout reads. Never return partial safety observations.
    fn context_until(
        &self,
        selected: Option<&api::ScanRoot>,
        repository: Option<&str>,
        shutdown: Shutdown<'_>,
    ) -> Result<Option<Context>, ProtocolError> {
        self.collect_context(selected, repository, None, None, shutdown)
    }

    pub(super) fn context_for_artifact(
        &self,
        record: &super::Record,
        repository: Option<&str>,
    ) -> Result<Context, ProtocolError> {
        self.collect_context(None, repository, Some(record), None, Shutdown::default())?
            .ok_or_else(|| blocked("storage_worker_interrupted"))
    }

    pub(super) fn context_for_checkouts(
        &self,
        bindings: &[super::lifecycle::CheckoutBinding],
    ) -> Result<Context, ProtocolError> {
        self.collect_context(None, None, None, Some(bindings), Shutdown::default())?
            .ok_or_else(|| blocked("storage_worker_interrupted"))
    }

    fn collect_context(
        &self,
        selected: Option<&api::ScanRoot>,
        repository: Option<&str>,
        target: Option<&super::Record>,
        checkouts: Option<&[super::lifecycle::CheckoutBinding]>,
        shutdown: Shutdown<'_>,
    ) -> Result<Option<Context>, ProtocolError> {
        if shutdown.requested() {
            return Ok(None);
        }
        let roots = self.root_records()?;
        let root_path = selected
            .map(|scope| {
                let registered = roots
                    .iter()
                    .find(|r| r.root.root_id == scope.root_id)
                    .ok_or_else(|| super::not_found("storage_root_not_found"))?;
                if registered.root.revision != scope.expected_revision
                    || repository
                        .is_some_and(|id| registered.root.repository_id.as_deref() != Some(id))
                {
                    return Err(conflict("root_changed"));
                }
                if super::fs::identity(&registered.path)? != (registered.device, registered.inode) {
                    return Err(blocked("configured_root_identity_changed"));
                }
                Ok(registered.path.clone())
            })
            .transpose()?;
        let now = self.now_ms();
        let (repositories,worktrees,deployments,generations,source_origins,components,observed,containers,leases)=self.database.read(move|c|{
            let repositories={let mut q=c.prepare("SELECT repository_id,display_name,root_path,registered_by_uid FROM repositories ORDER BY repository_id")?;q.query_map([],|r|Ok(Repository {id:r.get(0)?,name:r.get(1)?,root:PathBuf::from(r.get::<_,String>(2)?),execution_uid:r.get(3)?}))?.collect::<Result<Vec<_>,_>>()?};
            let worktrees={let mut q=c.prepare("SELECT repository_id,worktree_path,worktree_id FROM worktrees ORDER BY worktree_id")?;q.query_map([],|r|Ok(((r.get::<_,String>(0)?,PathBuf::from(r.get::<_,String>(1)?)),r.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?};
            let deployments={let mut q=c.prepare("SELECT d.deployment_id,d.repository_id,d.name,d.source,d.spec_json,w.worktree_path,d.current_generation IS NOT NULL OR d.previous_generation IS NOT NULL FROM deployments d JOIN worktrees w ON w.worktree_id=d.worktree_id")?;q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,PathBuf::from(r.get::<_,String>(5)?),r.get::<_,bool>(6)?)))?.collect::<Result<Vec<_>,_>>()?};
            let generations={let mut q=c.prepare("SELECT g.deployment_id,g.path FROM generations g JOIN deployments d ON d.deployment_id=g.deployment_id WHERE g.number=d.current_generation OR g.number=d.previous_generation")?;q.query_map([],|r|Ok((r.get::<_,String>(0)?,PathBuf::from(r.get::<_,String>(1)?))))?.collect::<Result<Vec<_>,_>>()?};
            let source_origins={let mut q=c.prepare("SELECT o.path FROM generation_source_origins o JOIN deployments d ON d.deployment_id=o.deployment_id WHERE o.number=d.current_generation OR o.number=d.previous_generation")?;q.query_map([],|r|Ok(PathBuf::from(r.get::<_,String>(0)?)))?.collect::<Result<Vec<_>,_>>()?};
            let components={let mut q=c.prepare("SELECT deployment_id,binding_kind,binding_identity FROM components WHERE binding_identity IS NOT NULL")?;q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?};
            let observed={let mut q=c.prepare("SELECT observed_deployment_id,repository_id,native_project FROM observed_deployments")?;q.query_map([],|r|Ok((r.get::<_,String>(0)?,(r.get::<_,String>(1)?,r.get::<_,String>(2)?))))?.collect::<Result<BTreeMap<_,_>,_>>()?};
            let containers={let mut q=c.prepare("SELECT container_id,repository_id,observed_deployment_id FROM observed_containers")?;q.query_map([],|r|Ok((r.get::<_,String>(0)?,(r.get::<_,String>(1)?,r.get::<_,String>(2)?))))?.collect::<Result<BTreeMap<_,_>,_>>()?};
            let leases={let mut q=c.prepare("SELECT lease_json FROM storage_leases WHERE expires_at_ms>$1")?;q.query_map([now as i64],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?};
            Ok((repositories,worktrees,deployments,generations,source_origins,components,observed,containers,leases))
        }).map_err(db_error)?;
        let mut context = Context {
            repositories,
            worktrees: worktrees.iter().map(|(key, _)| key.clone()).collect(),
            registered_worktrees: worktrees.into_iter().collect(),
            roots,
            scan_root: selected.cloned(),
            observed,
            recorded_containers: containers,
            now_ms: now,
            ..Context::default()
        };
        // Keep every authority row, including conflicting registrations and
        // retained holders. Restrict only the native probes. A linked checkout
        // can be outside its repository's primary directory.
        // A missing registration, alias or ambiguous owner means we cannot
        // prove a smaller scope. Use the complete host context in that case.
        let scoped =
            checkouts.filter(|bindings| {
                !bindings.is_empty()
                    && bindings.iter().all(|b| {
                        [&b.path, &b.canonical_path, &b.primary_path]
                            .into_iter()
                            .all(|path| {
                                path.is_absolute()
                                    && std::fs::canonicalize(path).is_ok_and(|p| p == *path)
                            })
                            && context.repositories.iter().any(|r| r.id == b.repository_id)
                            && context.repositories.iter().any(|r| {
                                r.id == b.physical_repository_id && r.root == b.canonical_path
                            })
                            && context
                                .registered_worktrees
                                .get(&(b.physical_repository_id.clone(), b.path.clone()))
                                == Some(&b.worktree_id)
                            && !context.registered_worktrees.keys().any(|(id, path)| {
                                path == &b.path && id != &b.physical_repository_id
                            })
                    })
            });
        let paths = target
            .map(super::Record::related_paths)
            .or_else(|| scoped.map(|bindings| bindings.iter().map(|b| b.path.as_path()).collect()));
        let overlaps_root = |path: &std::path::Path| {
            if let Some(paths) = &paths {
                paths
                    .iter()
                    .any(|p| p.starts_with(path) || path.starts_with(p))
            } else {
                root_path.as_ref().is_none_or(|root| root.starts_with(path))
            }
        };
        let reviewed = self.database.read(|connection| {
            let mut query = connection.prepare(
                "SELECT record_json FROM storage_artifacts WHERE kind='worktree' AND removed_at_ms IS NULL AND jsonb_typeof(record_json->'ignored_review')='object'
                 AND ($2::text IS NULL OR projection_resource_key=$2)
                 AND ($1::text IS NULL OR record_json#>>'{locator,path}'=$1 OR starts_with(record_json#>>'{locator,path}',$1||'/') OR starts_with($1,(record_json#>>'{locator,path}')||'/')) ORDER BY artifact_id LIMIT 1025",
            )?;
            Ok(query
                .query_map(crate::database::params![root_path.as_ref().and_then(|p|p.to_str()),target.map(|r| r.resource_key.as_str())], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        }).map_err(db_error)?;
        if reviewed.len() > 1024 {
            return Err(unavailable("ignored_review_catalogue_too_large"));
        }
        for value in reviewed {
            let record: super::model::Record = parse(&value)?;
            if let Some(review) = record.ignored_review {
                context.ignored_reviews.insert(record.resource_key, review);
            }
        }
        let mut owners = BTreeSet::new();
        if paths.is_some() {
            owners.extend(
                context
                    .registered_worktrees
                    .keys()
                    .filter(|(_, path)| overlaps_root(path))
                    .map(|(id, _)| id.as_str()),
            );
        }
        if let Some(bindings) = scoped {
            for binding in bindings {
                owners.insert(binding.physical_repository_id.as_str());
                owners.insert(binding.repository_id.as_str());
            }
        }
        if let Some(target) = target {
            owners.extend(repository);
            owners.extend(target.artifact.repository_id.as_deref());
            owners.extend(
                context
                    .roots
                    .iter()
                    .filter(|root| Some(&root.root.root_id) == target.artifact.group_id.as_ref())
                    .filter_map(|root| root.root.repository_id.as_deref()),
            );
            if let super::Locator::Directory {
                git_root: Some(main),
                ..
            } = &target.locator
            {
                owners.extend(
                    context
                        .repositories
                        .iter()
                        .filter(|r| &r.root == main)
                        .map(|r| r.id.as_str()),
                );
            }
        }
        // Git also knows linked worktrees that have never run a Coordinator
        // command. Inspect it under the registered repository owner's identity.
        for repository in context
            .repositories
            .clone()
            .into_iter()
            .filter(|r| overlaps_root(&r.root) || owners.contains(r.id.as_str()))
        {
            if shutdown.requested() {
                return Ok(None);
            }
            if let Ok(bytes) = super::native::git_worktree_bytes(&repository.root, &context) {
                use std::os::unix::ffi::OsStringExt;
                for field in bytes.split(|b| *b == 0) {
                    if let Some(path) = field.strip_prefix(b"worktree ") {
                        let path = PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()));
                        let key = (repository.id.clone(), path);
                        if !key.1.is_absolute() || !context.git_worktrees.insert(key.clone()) {
                            context.git_worktree_gaps.insert(repository.id.clone());
                        } else if !context.registered_worktrees.contains_key(&key) {
                            context.worktrees.push(key);
                        }
                    }
                }
            } else {
                context.git_worktree_gaps.insert(repository.id);
            }
            super::registration::check_time()?;
        }
        let protected = self.database.read(|connection| {
            let mut query=connection.prepare("SELECT projection_resource_key,projection_ancestors FROM storage_artifacts WHERE removed_at_ms IS NULL AND projection_protected")?;
            Ok(query.query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?)
        }).map_err(db_error)?;
        for (key, ancestors) in protected {
            context.protected_resources.push(key);
            context
                .protected_ancestors
                .extend(parse::<Vec<String>>(&ancestors)?);
        }
        let (age,depth)=self.database.read(|c|c.query_row("SELECT max_age_seconds,case_depth FROM test_log_retention_state WHERE singleton=1",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).map_err(DatabaseError::from)).map_err(db_error)?;
        context.retention_age_seconds = age.max(1) as u64;
        context.retention_depth = depth.max(1) as u64;
        // A live run can predate registration of a linked worktree. Check
        // enclosing directories directly too, even when Git's main checkout
        // has no known relationship to this target. Ambiguity stays in use.
        if let Some(paths) = &paths
            && (scoped.is_some()
                || target.is_some_and(|r| matches!(r.locator, super::Locator::Directory { .. })))
        {
            for path in paths
                .iter()
                .flat_map(|p| p.ancestors())
                .collect::<BTreeSet<_>>()
            {
                if !context.worktrees.iter().any(|(_, p)| p == path)
                    && !matches!(crate::test_logs::active_run_id(path), Ok(None))
                {
                    context.active_worktrees.push(path.to_owned());
                }
            }
        }
        for (_, path) in context
            .worktrees
            .iter()
            .filter(|(_, path)| overlaps_root(path))
        {
            if shutdown.requested() {
                return Ok(None);
            }
            if !matches!(crate::test_logs::active_run_id(path), Ok(None)) {
                context.active_worktrees.push(path.clone());
            }
            super::registration::check_time()?;
        }
        for (id, repo, name, source, spec, path, selected) in deployments {
            if shutdown.requested() {
                return Ok(None);
            }
            super::registration::check_time()?;
            // Stopped or failed deployments can still own the current and
            // rollback generations even if their source declaration changed.
            // Docker image and project references have no directory scope.
            // Check those declarations even outside this checkout.
            let global = target.is_some_and(|r| matches!(r.locator, super::Locator::Docker { .. }));
            let current = selected
                || (!global && !overlaps_root(&path))
                || crate::repository_config::list_deployment_names(&path)
                    .map(|names| names.contains(&name))
                    .unwrap_or(true);
            if !current {
                continue;
            }
            context.deployment_repositories.insert(id.clone(), repo);
            context.deployment_names.insert(id.clone(), name);
            if source == "worktree" {
                context.current_paths.push(path.clone());
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&spec) {
                collect_declared(&v, &path, &mut context);
            }
        }
        for (id, path) in generations {
            if context.deployment_repositories.contains_key(&id) {
                context.current_paths.push(path);
            }
        }
        // Candidate origins are selected-generation references even when the
        // declared checkout has since removed its deployment declaration.
        context.current_paths.extend(source_origins);
        // Read after active deployments. Retirement atomically replaces the
        // old checkout hold with its reviewed file, without a protection gap.
        context.retained_process_data = self
            .database
            .read(|c| crate::deployment_state::retained::paths(c))
            .map_err(db_error)?;
        context
            .current_paths
            .extend(context.retained_process_data.iter().cloned());
        for (id, kind, binding) in components {
            if context.deployment_repositories.contains_key(&id) {
                match kind.as_deref() {
                    Some("container") => context.current_container_ids.push(binding),
                    Some("compose") => {
                        context.current_projects.insert(binding, id);
                    }
                    _ => {}
                }
            }
        }
        // A committed rebind retains exact old containers and immutable layer
        // snapshots as recovery data even after its current project changes.
        // Do not widen this protection to labels or an entire Compose project.
        let (retained_containers, retained_images) = self
            .database
            .read(|connection| {
                crate::repository::relocation::compose_rebind::retained_resources(connection)
            })
            .map_err(db_error)?;
        context.current_container_ids.extend(retained_containers);
        context.current_images.extend(retained_images);
        for value in leases {
            let lease: api::Lease = parse(&value)?;
            context.leased_artifacts.extend(lease.artifact_ids);
        }
        let ids = json(&context.leased_artifacts)?;
        let leased = self.database.read(|connection| {
            let mut query=connection.prepare("SELECT projection_resource_key,projection_ancestors FROM storage_artifacts WHERE artifact_id IN (SELECT value FROM jsonb_array_elements_text($1::jsonb))")?;
            Ok(query.query_map([ids],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?)
        }).map_err(db_error)?;
        for (key, ancestors) in leased {
            context.leased_resources.push(key);
            context
                .leased_ancestors
                .extend(parse::<Vec<String>>(&ancestors)?);
        }
        context.current_paths.sort();
        context.current_paths.dedup();
        Ok((!shutdown.requested()).then_some(context))
    }

    pub fn register_legacy(
        &self,
        p: api::LegacyRegister,
        caller: &Caller,
    ) -> Result<api::Job, ProtocolError> {
        super::text(&p.reason, 2000)?;
        let revision = self
            .inventory(api::List {
                limit: Some(1),
                ..Default::default()
            })?
            .revision;
        if revision != p.expected_inventory_revision {
            return Err(conflict("inventory_changed"));
        }
        let key = format!(
            "{}-{}-{}",
            p.deployment_id,
            p.expected_inventory_revision,
            &hash(p.reason.as_bytes())[..16]
        );
        self.queue("legacy_registration", &key, &p, caller, None)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(Self) -> Result<T, ProtocolError> + Send + 'static,
    ) -> Result<T, ProtocolError> {
        let service = self.clone();
        tokio::task::spawn_blocking(move || crate::database::maintenance_context(|| work(service)))
            .await
            .map_err(|_| blocked("storage_worker_interrupted"))?
    }

    pub async fn serve(&self, mut shutdown: watch::Receiver<bool>) {
        let _ = self.blocking(|service| service.recover_jobs()).await;
        let mut workers = tokio::task::JoinSet::new();
        let mut active = BTreeSet::new();
        // A host-wide scan can legitimately walk millions of entries. Do not
        // start one during daemon initialization, and never immediately chain
        // another global scan after a slow run or an event burst.
        let mut next_scan = self.now_ms().saturating_add(super::STORAGE_SCAN_MIN_GAP_MS);
        let mut next_build = self.now_ms();
        let mut next_discovery = self.now_ms();
        let mut last_scan_started: Option<u64> = None;
        let mut event_cursor = None;
        let mut event_retry = Duration::from_secs(1);
        let mut rescan_requested = false;
        loop {
            if *shutdown.borrow() {
                break;
            }
            // Dispatch already accepted requests before unrelated discovery work.
            if let Ok(jobs) = self.blocking(|service| service.pending_jobs()).await {
                for (job, uid) in jobs {
                    if !active.insert(job.job_id.clone()) {
                        continue;
                    }
                    let service = self.clone();
                    let signal = shutdown.clone();
                    let id = job.job_id.clone();
                    workers.spawn(async move {
                        service.run_job(job, uid, signal).await;
                        (id, ())
                    });
                }
            }
            if self
                .discovery_requested
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                let now = self.now_ms();
                next_scan = next_scan.min(scan_after_request(now, last_scan_started));
            }
            let now = self.now_ms();
            let build_event = self
                .build_requested
                .swap(false, std::sync::atomic::Ordering::AcqRel);
            if now >= next_build || build_event {
                let discover = now >= next_discovery;
                let delay = self
                    .blocking(move |service| service.maintain_builds(discover))
                    .await
                    .unwrap_or_else(|error| {
                        tracing::warn!(code=%storage_error_code(&error), "Build storage checks deferred");
                        60_000
                    });
                next_build = now.saturating_add(delay);
                if discover {
                    next_discovery = now.saturating_add(5 * 60_000);
                }
            }
            if self.now_ms() >= next_scan {
                let now = self.now_ms();
                last_scan_started = Some(now);
                let caller = system_caller();
                let scanning = self.blocking(|service| service.database.read(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM storage_jobs WHERE kind='scan' AND state IN ('queued','running') AND (request_json::jsonb->>'repository_id') IS NULL AND (request_json->>'root') IS NULL)",[],|r|r.get::<_,bool>(0)).map_err(DatabaseError::from)).map_err(db_error)).await.unwrap_or(true);
                if scanning {
                    rescan_requested = true;
                } else {
                    let _ = self
                        .blocking(move |service| {
                            service.scan(
                                api::Scan {
                                    root: None,
                                    repository_id: None,
                                    idempotency_key: format!(
                                        "scheduled-{now}-{}",
                                        event_cursor.unwrap_or(0)
                                    ),
                                },
                                &caller,
                            )
                        })
                        .await;
                }
                next_scan = now.saturating_add(super::STORAGE_SCAN_INTERVAL_MS);
            }
            // The observation window and lease end are deadlines, not merely
            // hints for the next hourly scan. Deletion still follows a fresh scan.
            if let Ok(deadline) = self
                .blocking(|service| service.next_eligibility_deadline())
                .await
                && let Some(deadline) = deadline
            {
                next_scan = next_scan.min(deadline);
            }
            let delay = Duration::from_millis(
                next_scan
                    .min(next_build)
                    .saturating_sub(self.now_ms())
                    .clamp(100, 3_600_000),
            );
            let subscription = self
                .blocking(move |service| {
                    service.events.subscribe(
                        devcoordinator2_api::params::EventWait {
                            cursor: event_cursor,
                            limit: 100,
                            filters: vec![devcoordinator2_api::params::EventFilter {
                                filter_id: "storage-lifecycle".into(),
                                categories: vec![
                                    devcoordinator2_api::params::EventCategory::Test,
                                    devcoordinator2_api::params::EventCategory::Deployment,
                                ],
                                kinds: Vec::new(),
                                repository_ids: Vec::new(),
                                deployment_ids: Vec::new(),
                                deadline_at: Some(
                                    (time::OffsetDateTime::now_utc()
                                        + time::Duration::milliseconds(delay.as_millis() as i64))
                                    .format(&time::format_description::well_known::Rfc3339)
                                    .unwrap_or_default(),
                                ),
                            }],
                        },
                        crate::events::EventVisibility::unrestricted(),
                    )
                })
                .await;
            let retry_delay = event_retry;
            event_retry = if subscription.is_ok() {
                Duration::from_secs(1)
            } else {
                (event_retry * 2).min(Duration::from_secs(30))
            };
            let lifecycle = async {
                match subscription {
                    Ok(subscription) => subscription.receive().await.ok(),
                    // Only a denied/unavailable event subscription uses this
                    // service-owned bounded retry. A timeout never means success.
                    Err(_) => {
                        let _ = tokio::time::timeout(retry_delay, self.wake.notified()).await;
                        None
                    }
                }
            };
            tokio::select! {
                _=self.wake.notified()=>{},
                // The event deadline is a wakeup, not proof that the storage
                // clock advanced. Recheck next_scan at the top of the loop.
                event=lifecycle=>{if let Some(event)=event {event_cursor=Some(event.cursor);if !event.events.is_empty(){let now=self.now_ms();next_scan=next_scan.min(scan_after_request(now,last_scan_started));}}},
                result=workers.join_next(),if !workers.is_empty()=>{if let Some(Ok((id,())))=result{active.remove(&id);if rescan_requested {next_scan=scan_after_completion(self.now_ms());rescan_requested=false;}}},
                changed=shutdown.changed()=>{if changed.is_err()||*shutdown.borrow(){break;}},
            }
        }
        while workers.join_next().await.is_some() {}
    }

    pub(crate) fn checkout_review_wait(
        &self,
        id: &str,
    ) -> Result<Option<devcoordinator2_api::project::cleanup::ReviewWait>, ProtocolError> {
        let waits = self.review_waits.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wait) = waits.get(id) {
            let (started, reason, resumes_when) = match wait {
                ReviewWait::Maintenance(started) => (
                    started,
                    "maintenance_queue",
                    "A maintenance worker picks up this step",
                ),
                ReviewWait::Retry(started) => (
                    started,
                    "maintenance_retry",
                    "The maintenance worker retries this step after its delay",
                ),
            };
            return Ok(Some(devcoordinator2_api::project::cleanup::ReviewWait {
                reason: reason.into(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                resumes_when: resumes_when.into(),
            }));
        }
        drop(waits);
        self.capacity.checkout_review_wait(&format!("storage-{id}"))
    }

    async fn run_job(&self, mut job: api::Job, uid: u32, mut shutdown: watch::Receiver<bool>) {
        let run = format!("storage-{}", job.job_id);
        // A manual cleanup has one expiring plan, regardless of which API
        // issued it. Automated jobs and already expired plans take ordinary
        // turns. A priority grant carries no execution authority.
        let deadline = if job.kind == "cleanup"
            && let Some(id) = job.plan_id.clone()
        {
            self.blocking(move |service| {
                service
                    .database
                    .read(|c| {
                        Ok(c.query_row(
                        "SELECT (plan_json#>>'{public,expires_at_ms}')::bigint FROM storage_plans
                         WHERE plan_id=$1 AND plan_json#>>'{public,automatic}'='false'",
                        [id],|r|r.get::<_,u64>(0),
                    ).optional()?)
                    })
                    .map_err(db_error)
            })
            .await
            .unwrap_or(None)
        } else {
            None
        };
        let now = self.now_ms();
        let registration = if job.kind == "checkout_review" {
            self.capacity.register_checkout_review(&run, uid)
        } else if matches!(job.kind.as_str(), "scan" | "revalidate") {
            self.capacity.register_observation(&run, uid)
        } else if let Some(deadline) = deadline.filter(|deadline| *deadline > now) {
            self.capacity.register_expiring_cleanup(
                &run,
                uid,
                Duration::from_millis(deadline - now),
            )
        } else {
            self.capacity.register_run(&run, uid)
        };
        if registration.is_err() {
            return;
        }
        let admitted = self
            .capacity
            .admit_native(&run, "storage", uid, shutdown.clone())
            .await;
        if let Ok(permit) = admitted {
            if *shutdown.borrow() {
                drop(permit);
                let run = run.clone();
                let _ = self
                    .blocking(move |service| service.capacity.unregister_run(&run))
                    .await;
                return;
            }
            let mut permit = Some(permit);
            let begin_id = job.job_id.clone();
            if let Ok(Some(current)) = self
                .blocking(move |service| {
                    let current = service.begin_job(&begin_id)?;
                    if let Some(current) = &current {
                        service.publish(current, "started");
                    }
                    Ok(current)
                })
                .await
            {
                job = current;
                let service = self.clone();
                let id = job.job_id.clone();
                let result =
                    if matches!(job.kind.as_str(), "scan" | "revalidate" | "checkout_review") {
                        let scheduler = self
                            .maintenance_scheduler
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .upgrade();
                        match scheduler {
                            None => Ok(Err(blocked("maintenance_scheduler_unavailable"))),
                            Some(scheduler) => {
                                let scan = std::sync::Arc::new(ScanJob {
                                    service,
                                    id,
                                    cursor: std::sync::Mutex::new(None),
                                    revalidation: job.kind == "revalidate",
                                    target_cursor: std::sync::Mutex::new(None),
                                    checkout_review: job.kind == "checkout_review",
                                    review_cursor: std::sync::Mutex::new(None),
                                });
                                let mut continuation = None;
                                let mut retry_events = scheduler.retry_events();
                                loop {
                                    if *shutdown.borrow() {
                                        break Ok(Err(blocked("storage_scan_interrupted")));
                                    }
                                    let step_permit = match permit.take() {
                                        Some(permit) => permit,
                                        None => match self
                                            .capacity
                                            .admit_native(&run, "storage", uid, shutdown.clone())
                                            .await
                                        {
                                            Ok(permit) => permit,
                                            Err(error) => break Ok(Err(error)),
                                        },
                                    };
                                    // Admission and shutdown can wake the same waiter.
                                    if *shutdown.borrow() {
                                        break Ok(Err(blocked("storage_scan_interrupted")));
                                    }
                                    retry_events.borrow_and_update();
                                    let budget = if scan.checkout_review {
                                        let review = super::native::CheckoutReviewBudget::default();
                                        crate::maintenance::Budget::new(
                                            review.elapsed,
                                            review.entries as u64,
                                            review.bytes as u64,
                                        )
                                    } else {
                                        crate::maintenance::Budget::new(
                                            Duration::from_millis(25),
                                            DISCOVERY_ENTRIES as u64,
                                            256 * 1024,
                                        )
                                    };
                                    scan.set_review_wait(Some(ReviewWait::Maintenance(
                                        std::time::Instant::now(),
                                    )));
                                    let reply = scheduler
                                        .submit_paced(scan.clone(), budget, continuation.clone())
                                        .await;
                                    // Deferred submissions need not call ScanJob::run.
                                    scan.set_review_wait(None);
                                    let retry_at = match reply {
                                        Ok((reply, due)) => match reply.status {
                                            crate::maintenance::JobStatus::Complete => {
                                                if !*shutdown.borrow() {
                                                    step_permit.finish_step();
                                                }
                                                break Ok(Ok(()));
                                            }
                                            crate::maintenance::JobStatus::Deferred {
                                                not_before_ms,
                                            } => Some(not_before_ms),
                                            crate::maintenance::JobStatus::Continue { cursor } => {
                                                continuation = Some(cursor);
                                                permit =
                                                    step_permit.after_step(&mut shutdown).await;
                                                continue;
                                            }
                                            crate::maintenance::JobStatus::Retry { .. } => {
                                                Some(due)
                                            }
                                            crate::maintenance::JobStatus::Failed { reason } => {
                                                break Ok(Err(unavailable(&reason)));
                                            }
                                        },
                                        Err(_) => {
                                            // A full queue, a database outage or another live
                                            // lease is not a completed scan. Keep the accepted
                                            // durable job and retry while the service is active.
                                            None
                                        }
                                    };
                                    // Never hold a slot across a deferral or retry.
                                    drop(step_permit);
                                    scan.set_review_wait(Some(ReviewWait::Retry(
                                        std::time::Instant::now(),
                                    )));
                                    let ready = scheduler
                                        .wait_retry(&mut retry_events, retry_at, &mut shutdown)
                                        .await;
                                    scan.set_review_wait(None);
                                    if !ready {
                                        break Ok(Err(blocked("storage_scan_interrupted")));
                                    }
                                }
                            }
                        }
                    } else if job.kind == "cleanup" {
                        Ok(self
                            .run_cleanup(&run, uid, &id, permit.take(), &mut shutdown)
                            .await)
                    } else {
                        tokio::task::spawn_blocking(move || {
                            crate::database::maintenance_context(|| service.execute_job(&id))
                        })
                        .await
                        .map_err(|error| {
                            ProtocolError::new(
                                devcoordinator2_api::ErrorCode::InternalError,
                                "storage worker interrupted",
                            )
                            .with_detail(error.to_string())
                        })
                    };
                if !(matches!(result, Ok(Ok(())))
                    || matches!(
                        job.kind.as_str(),
                        "scan" | "revalidate" | "checkout_review" | "cleanup"
                    ) && *shutdown.borrow())
                {
                    let failed_job = job.clone();
                    let _ = self
                        .blocking(move |service| {
                            let latest = service.job(&failed_job.job_id).unwrap_or(failed_job);
                            let failure = match result {
                                Ok(Err(e)) => e,
                                _ => unavailable("storage_worker_interrupted"),
                            };
                            if latest.kind == "revalidate" {
                                let value = service
                                    .database
                                    .read(|connection| {
                                        Ok(connection.query_row(
                                            "SELECT request_json FROM storage_jobs WHERE job_id=$1",
                                            [&latest.job_id],
                                            |row| row.get::<_, String>(0),
                                        )?)
                                    })
                                    .map_err(db_error)?;
                                let request: super::revalidate::Request = parse(&value)?;
                                service.commit_revalidation(
                                    &latest.job_id,
                                    &request.bound,
                                    Err(failure),
                                )
                            } else {
                                let state = if latest.receipts.iter().any(|r| r.status == "removed")
                                {
                                    api::JobState::Partial
                                } else {
                                    api::JobState::Failed
                                };
                                service.finish(&latest.job_id, state, Some(failure))
                            }
                        })
                        .await;
                }
            }
            drop(permit);
        }
        let run = run.clone();
        let _ = self
            .blocking(move |service| service.capacity.unregister_run(&run))
            .await;
        self.wake.notify_waiters();
    }

    /// Drive the real queued-to-running admission before finite fixture work.
    /// Test callers cannot bypass the production running-state intent guard.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub(crate) fn execute_queued_job_for_fixture(&self, id: &str) -> Result<(), ProtocolError> {
        if self.begin_job(id)?.is_some() {
            self.execute_job(id)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn begin_checkout_review_for_fixture(&self, id: &str) -> Result<(), ProtocolError> {
        self.checkout_review(id)?;
        self.begin_job(id)?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_checkout_review_for_fixture(
        &self,
        id: &str,
        failure: ProtocolError,
    ) -> Result<(), ProtocolError> {
        self.checkout_review(id)?;
        self.finish(id, api::JobState::Failed, Some(failure))
    }

    /// Finite execution boundary used by the native worker and acceptance fixtures.
    pub fn execute_job(&self, id: &str) -> Result<(), ProtocolError> {
        self.execute_job_until(id, Shutdown::default())
    }

    fn execute_job_until(&self, id: &str, shutdown: Shutdown<'_>) -> Result<(), ProtocolError> {
        if shutdown.requested() {
            return Ok(());
        }
        let job = self.job(id)?;
        let key = id.to_owned();
        let raw = self
            .database
            .read(move |c| {
                c.query_row(
                    "SELECT request_json FROM storage_jobs WHERE job_id=$1",
                    [key],
                    |r| r.get::<_, String>(0),
                )
                .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        match job.kind.as_str() {
            "revalidate" => {
                let mut cursor = None;
                while !self.execute_revalidate_step(
                    id,
                    &mut cursor,
                    super::native::DiscoveryBudget::default(),
                )? {}
            }
            "scan" => {
                let mut cursor = None;
                while !self.execute_scan_step(
                    id,
                    &mut cursor,
                    super::native::DiscoveryBudget::default(),
                )? {}
            }
            "legacy_registration" => {
                let request: api::LegacyRegister = parse(&raw)?;
                let context = self.context()?;
                let records = self.records()?.into_values().collect::<Vec<_>>();
                let ids = self
                    .backend
                    .legacy_group(&request.deployment_id, &records, &context)?;
                let mut owned = ids
                    .iter()
                    .map(|id| self.record(id))
                    .collect::<Result<Vec<_>, _>>()?;
                let _resources = self.lock_resources(&job.job_id, &owned)?;
                let context = self.context()?;
                for r in &owned {
                    self.backend.validate(r, &context, &ids)?;
                }
                for r in &mut owned {
                    r.disposal_approved = true;
                    r.disposal_reason = Some(request.reason.clone());
                    r.artifact.ownership = "cleanup_owned".into();
                    r.blockers
                        .retain(|s| s != "disposal_not_authorized" && s != "ownership_unknown");
                    r.artifact.revision += 1;
                }
                let actor = job.actor.clone();
                let now = self.now_ms();
                self.database.transaction(move |c| {
                    let sequence = super::next_sequence(c)?;
                    for mut r in owned {
                        r.update_sequence = sequence;
                        let id = &r.artifact.artifact_id;
                        let changed = c.execute("UPDATE storage_artifacts SET revision=$1,record_json=$2,updated_at_ms=$3 WHERE artifact_id=$4 AND revision=$5",crate::database::params![r.artifact.revision as i64,json(&r).map_err(DatabaseError::Domain)?,now as i64,id,(r.artifact.revision-1) as i64])?;
                        if changed != 1 { return Err(DatabaseError::Domain(conflict("artifact_changed"))); }
                        super::change(c,Some(id),"legacy_disposal",&actor,now,"{}")?;
                    }
                    Ok(())
                }).map_err(db_error)?;
                self.finish(id, api::JobState::Completed, None)?;
            }
            "cleanup" => self.execute_cleanup(&job, shutdown)?,
            "checkout_review" => {
                let mut cursor = None;
                loop {
                    match self.execute_checkout_review_step(
                        id,
                        &mut cursor,
                        super::native::CheckoutReviewBudget::default(),
                    ) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(error) => {
                            self.finish(id, api::JobState::Failed, Some(error))?;
                            break;
                        }
                    }
                }
            }
            _ => return Err(blocked("unknown_storage_job")),
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn execute_checkout_review_for_fixture(&self, id: &str) -> Result<(), ProtocolError> {
        self.execute_queued_job_for_fixture(id)
    }

    fn execute_group(
        &self,
        job: &api::Job,
        review: &super::StoredPlan,
        plan: &super::StoredPlan,
        can_recheck: bool,
        shutdown: Shutdown<'_>,
    ) -> Result<GroupOutcome, ProtocolError> {
        let selected = plan
            .records
            .iter()
            .map(|r| r.artifact.artifact_id.clone())
            .collect::<Vec<_>>();
        let prior = self.job(&job.job_id)?;
        // Retain the whole group's private definitions before the first
        // destructive step. Existing files are immutable and reused on restart.
        for (index, record) in plan.records.iter().enumerate() {
            if shutdown.requested() {
                return Ok(GroupOutcome::Paused);
            }
            let state = self.job(&job.job_id)?.state;
            if matches!(state, api::JobState::Cancelling | api::JobState::Cancelled) {
                return Ok(GroupOutcome::Settled);
            }
            if !prior
                .receipts
                .iter()
                .any(|r| r.artifact_id == record.artifact.artifact_id && r.status == "removed")
                && let Err(error) = self.backend.save_recovery(record, &job.job_id)
            {
                if cleanup_groups::transient(&error) {
                    return Ok(GroupOutcome::Deferred(error));
                }
                self.hold_group(job, plan, Some(cleanup_groups::Hold::item(index, error)))?;
                return Ok(GroupOutcome::Settled);
            }
        }
        let mut completed_resources = BTreeSet::new();
        for receipt in &prior.receipts {
            if receipt.status == "removed"
                && let Some(r) = plan
                    .records
                    .iter()
                    .find(|r| r.artifact.artifact_id == receipt.artifact_id)
            {
                completed_resources.insert(r.resource_key.clone());
            }
        }
        for (index, original) in plan.records.iter().enumerate() {
            if shutdown.requested() {
                return Ok(GroupOutcome::Paused);
            }
            let latest = self.job(&job.job_id)?;
            if matches!(
                latest.state,
                api::JobState::Cancelling | api::JobState::Cancelled
            ) {
                return Ok(GroupOutcome::Settled);
            }
            let id = &original.artifact.artifact_id;
            if latest.receipts.iter().any(|r| r.artifact_id == *id) {
                continue;
            }
            let record = self.record(id)?;
            let mut attempted = false;
            let mut intent_recorded = false;
            let mut shared_removed = false;
            let mut space_before = None;
            let outcome = (|| {
                if original.fingerprint != record.fingerprint
                    || original.resource_key != record.resource_key
                    || original.artifact.revision != record.artifact.revision
                {
                    return Err(conflict("artifact_changed"));
                }
                let Some(mut context) = self.context_until(None, None, shutdown)? else {
                    return Ok(Step::Paused);
                };
                self.checkout_job_context(review, plan, &latest, id, &mut context)?;
                if let Some((source, output)) = plan
                    .checkout_removal
                    .as_ref()
                    .and_then(|data| data.output(id))
                {
                    if !latest.receipts.iter().any(|r| {
                        r.artifact_id == source.artifact_id
                            && r.status == "removed"
                            && r.code.is_none()
                            && r.removed_at_ms.is_some()
                    }) || !super::fs::absent(&source.binding.path)?
                    {
                        return Err(blocked("checkout_removal_unverified"));
                    }
                    // A contained allocation gets a separate receipt for
                    // verified absence. Never unlink a replacement.
                    if output.disposition == devcoordinator2_api::project::cleanup::ArtifactDisposition::RemoveWithCheckout {
                        if !self.backend.absent(&record,&context)? {
                            return Err(blocked("checkout_artifact_replaced"));
                        }
                        shared_removed = true;
                        return Ok(Step::Complete);
                    }
                }
                if (completed_resources.contains(&record.resource_key)
                    || record
                        .ancestor_keys
                        .iter()
                        .any(|key| completed_resources.contains(key)))
                    && self.backend.absent(&record, &context)?
                {
                    shared_removed = true;
                    return Ok(Step::Complete);
                }
                let resuming = self.has_intent(&job.job_id, &record)?;
                if resuming {
                    if self.backend.absent(&record, &context)? {
                        return Ok(Step::Complete);
                    }
                    if matches!(record.locator, super::model::Locator::Mount { .. })
                        || context
                            .checkout_removals
                            .contains_key(&record.artifact.artifact_id)
                    {
                        attempted = true;
                        self.backend
                            .resume(&record, &context, &selected, &job.job_id)?;
                        if !self.backend.absent(&record, &context)? {
                            return Err(blocked("removal_unverified"));
                        }
                        return Ok(Step::Complete);
                    }
                }
                #[cfg(test)]
                if let Some(target) = context.checkout_removals.get(id) {
                    super::native::checkout_step(target, super::native::CheckoutStep::BeforeGuard);
                }
                self.cleanup_guard(plan, &mut context)?;
                if plan.public.automatic
                    && !self
                        .base_artifacts(&BTreeMap::from([(
                            record.artifact.artifact_id.clone(),
                            record.clone(),
                        )]))?
                        .0
                        .get(&record.artifact.artifact_id)
                        .ok_or_else(|| conflict("artifact_changed"))?
                        .automatic_eligible
                {
                    return Err(blocked("automatic_policy_not_due"));
                }
                if shutdown.requested() {
                    return Ok(Step::Paused);
                }
                self.backend.validate(&record, &context, &selected)?;
                #[cfg(test)]
                if let Some(target) = context.checkout_removals.get(id) {
                    super::native::checkout_step(target, super::native::CheckoutStep::BeforeIntent);
                }
                if shutdown.requested()
                    || matches!(
                        self.persist_intent(&job.job_id, &record, plan, shutdown)?,
                        Step::Paused
                    )
                {
                    return Ok(Step::Paused);
                }
                intent_recorded = true;
                self.backend.save_recovery(&record, &job.job_id)?;
                // Probe a surviving parent on the resource's actual filesystem.
                // A bind-backed Docker volume therefore measures the backing
                // filesystem, rather than counting its data as freed at unmount.
                space_before = record
                    .private_aliases
                    .iter()
                    .filter_map(|p| p.parent())
                    .chain(record.private_aliases.iter().map(|p| p.as_path()))
                    .find_map(|parent| {
                        super::fs::filesystem(parent, self.now_ms(), "Storage")
                            .ok()
                            .filter(|f| {
                                record.artifact.filesystem_id.as_ref() == Some(&f.filesystem_id)
                            })
                            .map(|f| (parent.to_path_buf(), f))
                    });
                self.backend.remove_with_progress(
                    &record,
                    &context,
                    &selected,
                    &job.job_id,
                    &mut attempted,
                )?;
                #[cfg(feature = "root-acceptance")]
                if self
                    .config
                    .unit_prefix
                    .starts_with("devcoordinator2-rustint-")
                    && std::fs::remove_file(
                        self.config.state_dir.join("storage-crash-after-remove"),
                    )
                    .is_ok()
                {
                    // Deliberately stop an isolated acceptance daemon between
                    // the real side effect and its database receipt.
                    std::process::abort();
                }
                if !self.backend.absent(&record, &context)? {
                    return Err(blocked("removal_unverified"));
                }
                Ok(Step::Complete)
            })();
            let now = self.now_ms();
            // A failed final check before the first unlink cannot account
            // for any change in available space on this shared filesystem.
            let space_change = space_before
                .filter(|_| attempted)
                .and_then(|(path, before)| {
                    super::fs::filesystem(&path, now, "Storage")
                        .ok()
                        .filter(|after| after.filesystem_id == before.filesystem_id)
                        .map(|after| api::SpaceChange {
                            filesystem_id: before.filesystem_id,
                            available_before: before.available_bytes,
                            available_after: after.available_bytes,
                            measured_at_ms: now,
                        })
                });
            let mut updated = record.clone();
            updated.artifact.revision += 1;
            let receipt = match outcome {
                Ok(Step::Paused) => return Ok(GroupOutcome::Paused),
                Ok(Step::Complete) => {
                    updated.artifact.removed_at_ms = Some(now);
                    updated.artifact.deletable = false;
                    updated.artifact.automatic_eligible = false;
                    api::ItemReceipt {
                        artifact_id: id.clone(),
                        status: "removed".into(),
                        code: shared_removed.then(|| "removed_shared_reference".into()),
                        measured_bytes_before: record.artifact.allocated_bytes,
                        removed_at_ms: Some(now),
                        space_change: space_change.clone(),
                    }
                }
                // Recheck only before this group's first intent. A durable
                // intent must get a receipt even after a native refusal.
                Err(error)
                    if can_recheck
                        && index == 0
                        && !intent_recorded
                        && !attempted
                        && matches!(error.message.as_str(), "project_changed" | "plan_expired") =>
                {
                    return Ok(GroupOutcome::Recheck);
                }
                Err(error)
                    if !intent_recorded && !attempted && cleanup_groups::transient(&error) =>
                {
                    return Ok(GroupOutcome::Deferred(error));
                }
                Err(error)
                    if !attempted
                        && matches!(
                            error.message.as_str(),
                            "plan_expired"
                                | "policy_changed"
                                | "project_changed"
                                | "artifact_changed"
                                | "cleanup_cancelled"
                        ) =>
                {
                    self.hold_group(job, plan, Some(cleanup_groups::Hold::item(index, error)))?;
                    return Ok(GroupOutcome::Settled);
                }
                Err(error) => {
                    let code = storage_error_code(&error);
                    updated.blockers.push(code.clone());
                    updated.artifact.verified_at_ms = None;
                    api::ItemReceipt {
                        artifact_id: id.clone(),
                        status: if error.message == "cleanup_cancelled" {
                            "cancelled"
                        } else if attempted {
                            "partial"
                        } else {
                            "blocked"
                        }
                        .into(),
                        code: Some(code),
                        measured_bytes_before: record.artifact.allocated_bytes,
                        removed_at_ms: None,
                        space_change: space_change.clone(),
                    }
                }
            };
            let has_backing = record.artifact.kind == api::Kind::Volume
                && plan.records.iter().any(|r| {
                    r.artifact.kind == api::Kind::BackingDirectory
                        && r.resource_key == record.resource_key
                });
            let allocation_bound = if has_backing {
                0
            } else {
                record.artifact.allocated_bytes.unwrap_or(0)
            };
            let added = space_change
                .map(|space| {
                    space
                        .available_after
                        .saturating_sub(space.available_before)
                        .min(allocation_bound)
                })
                .unwrap_or(0);
            let removed = receipt.status == "removed";
            if removed {
                completed_resources.insert(record.resource_key.clone());
            }
            let current = self.commit_item(&job.job_id, updated, receipt, added)?;
            self.publish(&current, "progress");
            if !removed {
                // A failed effect holds every unfinished member of its group.
                self.hold_group(job, plan, None)?;
                break;
            }
        }
        Ok(GroupOutcome::Settled)
    }

    fn queue_due_cleanup(&self, repository_id: Option<&str>) -> Result<(), ProtocolError> {
        let now = self.now_ms();
        let sql = format!(
            "{} SELECT e.artifact_id FROM eligibility e WHERE e.removed_at_ms IS NULL AND ($2::text IS NULL OR e.projection_repository_id=$2) AND e.base_safety='safe' AND e.automatic AND e.eligible_at_ms<=$1::bigint::numeric AND NOT EXISTS(SELECT 1 FROM storage_jobs j JOIN storage_plans p ON p.plan_id=j.job_json->>'plan_id' WHERE j.state IN ('queued','running','cancelling') AND p.plan_json @> jsonb_build_object('public',jsonb_build_object('items',jsonb_build_array(jsonb_build_object('artifact_id',e.artifact_id))))) ORDER BY CASE e.kind WHEN 'backing_directory' THEN 0 WHEN 'volume' THEN 1 ELSE 2 END,e.artifact_id LIMIT 100",
            super::storage_eligibility_projection()
        );
        let due = self
            .database
            .maintenance(|connection| {
                let mut query = connection.prepare(&sql)?;
                Ok(query
                    .query_map(crate::database::params![now, repository_id], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(db_error)?;
        let caller = system_caller();
        for id in due {
            // A previously queued companion may have claimed this artifact
            // since the bounded candidate query.
            if !self.cleanup_claimed(std::slice::from_ref(&id))?.is_empty() {
                continue;
            }
            let plan = match self.plan_for_repository(
                api::PlanRequest {
                    atomic: None,
                    artifact_ids: vec![id],
                    automatic: true,
                    include_persistent_data: true,
                },
                &caller,
                repository_id,
            ) {
                Err(error) if error.message == "automatic_cleanup_outside_scope" => continue,
                result => result?,
            };
            let ids = plan
                .items
                .iter()
                .map(|item| item.artifact_id.clone())
                .collect::<Vec<_>>();
            if plan.ready && self.cleanup_claimed(&ids)?.is_empty() {
                self.start(
                    api::Start {
                        idempotency_key: format!("automatic-{}", plan.plan_id),
                        plan_id: plan.plan_id,
                    },
                    &caller,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn cleanup_claimed(
        &self,
        ids: &[String],
    ) -> Result<BTreeSet<String>, ProtocolError> {
        let encoded = json(ids)?;
        self.database.maintenance(|connection| {
            let mut query=connection.prepare("SELECT candidate.id FROM jsonb_array_elements_text($1::jsonb) candidate(id) WHERE EXISTS(SELECT 1 FROM storage_jobs j JOIN storage_plans p ON p.plan_id=j.job_json->>'plan_id' WHERE j.state IN ('queued','running','cancelling') AND p.plan_json @> jsonb_build_object('public',jsonb_build_object('items',jsonb_build_array(jsonb_build_object('artifact_id',candidate.id)))))")?;
            Ok(query.query_map([encoded],|row|row.get::<_,String>(0))?.collect::<Result<BTreeSet<_>,_>>()?)
        }).map_err(db_error)
    }

    fn next_eligibility_deadline(&self) -> Result<Option<u64>, ProtocolError> {
        let now = self.now_ms();
        let sql = format!(
            "{} SELECT MIN(eligible_at_ms)::text FROM eligibility WHERE removed_at_ms IS NULL AND automatic AND eligible_at_ms>$1::bigint::numeric",
            super::storage_eligibility_projection()
        );
        let value = self
            .database
            .maintenance(|connection| {
                connection
                    .query_row(&sql, [now], |row| row.get::<_, Option<String>>(0))
                    .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        value
            .map(|value| {
                value
                    .parse()
                    .map_err(|_| blocked("storage_eligibility_timestamp_invalid"))
            })
            .transpose()
    }

    fn pending_jobs(&self) -> Result<Vec<(api::Job, u32)>, ProtocolError> {
        // A completed, failed or cancelled scan can leave private pages.
        // Reclaim one bounded batch on this worker wake, including on restart.
        // An older worker cannot infer completion for an unfamiliar kind or
        // state. Leave that operation's private checkpoints to its owner.
        let retired = self
            .database
            .maintenance(|c| {
                c.query_row(
                    "SELECT p.job_id FROM storage_scan_passes p JOIN storage_jobs j USING(job_id)
                 WHERE j.kind='scan' AND j.state IN ('completed','cancelled','failed','partial')
                 ORDER BY p.job_id LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        if let Some(id) = retired {
            super::scan_pages::discard(&self.database, &id)?;
            self.wake.notify_one();
        }
        let rows=self.database.read(|c|{let mut q=c.prepare("SELECT job_json,caller_uid FROM storage_jobs WHERE state IN ('queued','cancelling') ORDER BY created_at_ms")?;Ok(q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u32>(1)?)))?.collect::<Result<Vec<_>,_>>()?)}).map_err(db_error)?;
        rows.into_iter()
            .map(|(r, uid)| parse(&r).map(|r| (r, uid)))
            .collect()
    }

    fn recover_jobs(&self) -> Result<(), ProtocolError> {
        self.database.transaction(|c| {
            c.execute("DELETE FROM storage_resource_locks WHERE job_id IN (SELECT job_id FROM storage_jobs WHERE state NOT IN ('running','queued','cancelling'))",[])?;
            // Recheck the state under the row lock. A cancellation committed
            // during startup must not be overwritten by a stale job snapshot.
            c.execute(
                r#"UPDATE storage_jobs SET state='queued',job_json=jsonb_set(job_json,'{state}','"queued"'::jsonb) WHERE state='running'"#,
                [],
            )?;
            Ok(())
        }).map_err(db_error)
    }

    /// The caller holds the job row FOR UPDATE and persists the resulting
    /// job in this same transaction. Keep completed items exactly as recorded.
    pub(super) fn complete_cancellation(
        c: &crate::database::Transaction<'_>,
        job: &mut api::Job,
        now: u64,
    ) -> Result<(), DatabaseError> {
        job.state = api::JobState::Cancelled;
        job.error_code = None;
        job.completed_at_ms.get_or_insert(now);
        if let Some(plan_id) = &job.plan_id {
            let value = c.query_row(
                "SELECT plan_json FROM storage_plans WHERE plan_id=$1",
                [plan_id],
                |r| r.get::<_, String>(0),
            )?;
            let plan: super::model::StoredPlan = parse(&value).map_err(DatabaseError::Domain)?;
            for item in plan.public.items {
                if job
                    .receipts
                    .iter()
                    .any(|r| r.artifact_id == item.artifact_id)
                {
                    continue;
                }
                let receipt = api::ItemReceipt {
                    artifact_id: item.artifact_id,
                    status: "cancelled".into(),
                    code: Some("cleanup_cancelled".into()),
                    measured_bytes_before: item.allocated_bytes,
                    removed_at_ms: None,
                    space_change: None,
                };
                c.execute(
                    "INSERT INTO storage_item_receipts VALUES($1,$2,$3,$4)",
                    crate::database::params![
                        job.job_id,
                        receipt.artifact_id,
                        job.receipts.len() as i64,
                        json(&receipt).map_err(DatabaseError::Domain)?
                    ],
                )?;
                job.receipts.push(receipt);
            }
        }
        if job.kind == "revalidate" && job.receipts.is_empty() {
            let value = c.query_row(
                "SELECT request_json FROM storage_jobs WHERE job_id=$1",
                [&job.job_id],
                |row| row.get::<_, String>(0),
            )?;
            let request: super::revalidate::Request =
                parse(&value).map_err(DatabaseError::Domain)?;
            let receipt = api::ItemReceipt {
                artifact_id: request.input.artifact_id,
                status: "cancelled".into(),
                code: Some("revalidation_cancelled".into()),
                measured_bytes_before: None,
                removed_at_ms: None,
                space_change: None,
            };
            c.execute(
                "INSERT INTO storage_item_receipts VALUES($1,$2,0,$3)",
                crate::database::params![
                    job.job_id,
                    receipt.artifact_id,
                    json(&receipt).map_err(DatabaseError::Domain)?
                ],
            )?;
            job.receipts.push(receipt);
        }
        // An interrupted worker cannot drop its resource guard after restart.
        c.execute(
            "DELETE FROM storage_resource_locks WHERE job_id=$1",
            [&job.job_id],
        )?;
        Ok(())
    }

    pub(super) fn finish(
        &self,
        id: &str,
        state: api::JobState,
        error: Option<ProtocolError>,
    ) -> Result<(), ProtocolError> {
        let id = id.to_owned();
        let now = self.now_ms();
        let job = self
            .database
            .transaction(move |c| {
                let value = c.query_row(
                    "SELECT job_json FROM storage_jobs WHERE job_id=$1 FOR UPDATE",
                    [&id],
                    |r| r.get::<_, String>(0),
                )?;
                let mut job: api::Job = parse(&value).map_err(DatabaseError::Domain)?;
                let cancelled = matches!(state, api::JobState::Cancelled)
                    || matches!(
                        job.state,
                        api::JobState::Cancelling | api::JobState::Cancelled
                    );
                if cancelled {
                    Self::complete_cancellation(c, &mut job, now)?;
                } else {
                    job.state = state;
                    job.error_code = error.as_ref().map(|error| {
                        if job.kind == "checkout_review" {
                            checkout_error_code(error)
                        } else {
                            storage_error_code(error)
                        }
                    });
                    job.completed_at_ms.get_or_insert(now);
                    // A crash after the last receipt leaves no unfinished
                    // group whose guard could release the previous claim.
                    if job.kind == "cleanup" {
                        c.execute(
                            "DELETE FROM storage_resource_locks WHERE job_id=$1",
                            [&job.job_id],
                        )?;
                    }
                }
                c.execute(
                    "UPDATE storage_jobs SET state=$1,job_json=$2 WHERE job_id=$3",
                    crate::database::params![
                        atom(&job.state),
                        json(&job).map_err(DatabaseError::Domain)?,
                        id
                    ],
                )?;
                Ok(job)
            })
            .map_err(db_error)?;
        self.publish(
            &job,
            if matches!(job.state, api::JobState::Failed | api::JobState::Partial) {
                "failed"
            } else {
                "finished"
            },
        );
        if (matches!(job.state, api::JobState::Completed) && job.kind == "legacy_registration")
            || (matches!(job.state, api::JobState::Completed | api::JobState::Partial)
                && job.kind == "cleanup"
                && job.receipts.iter().any(|r| r.status == "removed"))
        {
            // Completed removal can release another resource's final consumer.
            // Re-observe those dependencies without retrying a cancelled or
            // failed operation in a discovery loop.
            self.request_discovery();
        }
        Ok(())
    }

    pub(super) fn publish(&self, job: &api::Job, event: &str) {
        let now = self
            .clock
            .now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let _ = self.events.publish(NewEvent {
            occurred_at: now,
            dedupe_key: (event != "progress")
                .then(|| format!("storage:{}:{}:{}", job.job_id, event, job.receipts.len())),
            event: OwnedEvent::Other(OtherOwnedEvent {
                review: None,
                kind: format!("storage.job.{event}"),
                repository_id: None,
                deployment_id: None,
                subject_kind: "storage_job".into(),
                subject_id: job.job_id.clone(),
            }),
        });
    }
}

fn collect_declared(v: &serde_json::Value, root: &std::path::Path, context: &mut Context) {
    if let Some(o) = v.as_object() {
        for (k, v) in o {
            match k.as_str() {
                "persistent_paths" => {
                    if let Some(paths) = v.as_array() {
                        for p in paths.iter().filter_map(|p| p.as_str()) {
                            context.current_paths.push(root.join(p));
                        }
                    }
                }
                "image" => {
                    if let Some(image) = v.as_str() {
                        context.current_images.push(image.into());
                    }
                }
                _ => collect_declared(v, root, context),
            }
        }
    } else if let Some(a) = v.as_array() {
        for v in a {
            collect_declared(v, root, context);
        }
    }
}
pub(super) fn system_caller() -> Caller {
    Caller {
        via_edge: false,
        pid: std::process::id(),
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        client_kind: ClientKind::Other,
        model: None,
        effort: None,
        client_session: Some("storage-maintenance".into()),
        work: None,
        identity: None,
    }
}

#[cfg(test)]
mod tests {
    mod observation_turns;
    mod scan_restart;

    use super::*;
    use crate::automation_test_support::{Fixture, FixtureClock};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use tokio::sync::oneshot;

    impl StorageService {
        // Run only the accepted observation. A concurrent scheduled scan
        // could reconcile the missing output before the review reaches it.
        pub(crate) async fn run_paced_observation_for_test(
            &self,
            job: api::Job,
            uid: u32,
            timeout: Duration,
        ) {
            let key = format!("storage:{}", job.job_id);
            let scheduler =
                Arc::new(crate::maintenance::Scheduler::new(self.database.clone(), 1, 4).unwrap());
            self.set_maintenance_scheduler(Arc::downgrade(&scheduler));
            let (_stop, shutdown) = watch::channel(false);
            let result = tokio::time::timeout(timeout, self.run_job(job, uid, shutdown)).await;
            scheduler.shutdown_and_join();
            result.expect("a terminal refusal must finish the accepted job");
            self.database
                .read(|c| {
                    assert!(
                        !c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM coordinator_maintenance WHERE job_key=$1)",
                            [&key],
                            |r| r.get::<_, bool>(0),
                        )?,
                        "a terminal job must release its maintenance lease"
                    );
                    Ok(())
                })
                .unwrap();
            self.recover_jobs().unwrap();
        }
    }

    #[derive(Default)]
    struct ScanDocker {
        calls: AtomicUsize,
        empty_inventory: bool,
        boundary: Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<()>)>>,
    }

    impl crate::docker::DockerControl for ScanDocker {
        fn invoke(
            &self,
            command: crate::docker::DockerInvocation,
        ) -> Result<crate::docker::DockerOutput, crate::docker::DockerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some((entered, release)) = self.boundary.lock().unwrap().take() {
                let _ = entered.send(());
                release.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            if self.empty_inventory && command.args().first().is_some_and(|arg| arg == "ps") {
                return Ok(crate::docker::DockerOutput {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                });
            }
            Err(crate::docker::DockerError::CliUnavailable)
        }

        fn spawn_follow_logs(
            &self,
            _: &crate::docker::ExactContainerId,
        ) -> Result<crate::docker::LogFollower, crate::docker::DockerError> {
            panic!("scan fixture must not follow container logs")
        }
    }

    fn scan_service(fixture: &Fixture, docker: Arc<ScanDocker>) -> StorageService {
        StorageService::with_backend(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(FixtureClock),
            crate::capacity::CapacityBroker::new(
                fixture.database.clone(),
                fixture.config.socket_path.clone(),
            )
            .unwrap(),
            crate::events::EventService::new(fixture.database.clone()).unwrap(),
            Arc::new(super::super::native::HostBackend::with_docker(
                fixture.config.clone(),
                fixture.database.clone(),
                docker,
            )),
        )
    }

    struct FailureBackend {
        code: devcoordinator2_api::ErrorCode,
        message: &'static str,
    }

    impl super::super::native::Backend for FailureBackend {
        fn discover(&self, _context: &Context) -> Result<Discovery, ProtocolError> {
            Err(ProtocolError::new(self.code, self.message))
        }

        fn discover_step(
            &self,
            _context: &Context,
            _cursor: &mut super::super::native::DiscoveryCursor,
            _budget: super::super::native::DiscoveryBudget,
        ) -> Result<Option<Discovery>, ProtocolError> {
            Err(ProtocolError::new(self.code, self.message))
        }

        fn validate_with_worktree_baseline(
            &self,
            _record: &super::super::model::Record,
            _context: &Context,
            _selected: &[String],
        ) -> Result<Option<String>, ProtocolError> {
            Ok(None)
        }

        fn validate_disposal_intent(
            &self,
            _record: &super::super::model::Record,
            _repository_id: &str,
            _now_ms: u64,
            _reviewed_ignored_files: Option<&[api::IgnoredFileReview]>,
        ) -> Result<(String, Option<super::super::model::IgnoredReview>), ProtocolError> {
            Ok(("fixture".into(), None))
        }

        fn remove(
            &self,
            _record: &super::super::model::Record,
            _context: &Context,
            _selected: &[String],
            _job_id: &str,
        ) -> Result<(), ProtocolError> {
            Ok(())
        }

        fn absent(
            &self,
            _record: &super::super::model::Record,
            _context: &Context,
        ) -> Result<bool, ProtocolError> {
            Ok(true)
        }

        fn save_recovery(
            &self,
            _record: &super::super::model::Record,
            _job_id: &str,
        ) -> Result<(), ProtocolError> {
            Ok(())
        }

        fn resume(
            &self,
            _record: &super::super::model::Record,
            _context: &Context,
            _selected: &[String],
            _job_id: &str,
        ) -> Result<(), ProtocolError> {
            Ok(())
        }

        fn legacy_group(
            &self,
            _deployment_id: &str,
            _records: &[super::super::model::Record],
            _context: &Context,
        ) -> Result<Vec<String>, ProtocolError> {
            Ok(Vec::new())
        }
    }

    fn failure_scan_service(
        fixture: &Fixture,
        code: devcoordinator2_api::ErrorCode,
        message: &'static str,
    ) -> StorageService {
        StorageService::with_backend(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(FixtureClock),
            crate::capacity::CapacityBroker::new(
                fixture.database.clone(),
                fixture.config.socket_path.clone(),
            )
            .unwrap(),
            crate::events::EventService::new(fixture.database.clone()).unwrap(),
            Arc::new(FailureBackend { code, message }),
        )
    }

    #[test]
    fn lease_conflicts_name_the_cleanup_claim_and_preserve_every_target() {
        use super::super::read_tests::{record, save};
        let fixture = Fixture::new();
        let service = scan_service(&fixture, Arc::new(ScanDocker::default()));
        let caller = system_caller();
        let mut item = record("owned", service.now_ms());
        let dependency = record("dependency", service.now_ms());
        item.artifact.dependencies.push("dependency".into());
        let parent = record("parent", service.now_ms());
        let safe = record("independent", service.now_ms());
        let mut alias = record("alias", service.now_ms());
        let mut child = record("child", service.now_ms());
        item.ancestor_keys.push(parent.resource_key.clone());
        alias.resource_key.clone_from(&item.resource_key);
        child.ancestor_keys.push(item.resource_key.clone());
        for r in [&item, &parent, &safe, &alias, &child, &dependency] {
            save(&service, r);
        }
        let plan = service
            .plan(
                api::PlanRequest {
                    artifact_ids: vec!["owned".into()],
                    atomic: None,
                    automatic: false,
                    include_persistent_data: false,
                },
                &caller,
            )
            .unwrap();
        assert!(plan.ready, "{plan:?}");
        let selected = service.stored_plan(&plan.plan_id).unwrap().records;
        assert!(
            selected
                .iter()
                .any(|r| r.artifact.artifact_id == "dependency")
        );
        let job = service
            .start(
                api::Start {
                    plan_id: plan.plan_id.clone(),
                    idempotency_key: "lease-race".into(),
                },
                &caller,
            )
            .unwrap();
        assert!(service.begin_job(&job.job_id).unwrap().is_some());
        let guard = service.lock_resources(&job.job_id, &selected).unwrap();
        let protect = |id: &str| {
            service.lease(
                api::LeaseSet {
                    lease_id: None,
                    artifact_ids: vec!["independent".into(), id.into()],
                    duration_seconds: 600,
                },
                &caller,
            )
        };
        for id in ["owned", "parent", "alias", "child", "dependency"] {
            let err = protect(id).unwrap_err();
            assert_eq!(err.code, devcoordinator2_api::ErrorCode::Busy);
            assert_eq!(err.message, "artifact_cleanup_in_progress");
            let advice = err.recovery.expect("wait on the actual cleanup claim");
            assert!(advice.waitable && !advice.retryable);
            assert_eq!(
                advice.options[0].operation.as_deref(),
                Some("storage.job.status")
            );
            assert_eq!(advice.options[0].target.as_ref(), Some(&job.job_id));
            assert_eq!(service.record("independent").unwrap().artifact.revision, 1);
        }
        let reference = api::JobReference {
            job_id: job.job_id.clone(),
        };
        service.cancel(reference, &caller).unwrap();
        assert!(
            protect("owned").is_err(),
            "an unresolved cancellation retains its claim"
        );
        drop(guard);
        service.execute_job(&job.job_id).unwrap();
        assert!(matches!(
            service.job(&job.job_id).unwrap().state,
            api::JobState::Cancelled
        ));
        // An orphaned terminal claim cannot be retried by waiting on a
        // finished job. It also must not permit an edit.
        let stale = service.lock_resources(&job.job_id, &selected).unwrap();
        let held = protect("owned").unwrap_err().recovery.unwrap();
        assert!(!held.waitable && !held.retryable && held.options[0].target.is_none());
        drop(stale);
        // The inverse order must still keep an already admitted group
        // intact when one dependency acquires a lease before its claim.
        let admitted = service
            .start(
                api::Start {
                    plan_id: plan.plan_id,
                    idempotency_key: "leased-dependency".into(),
                },
                &caller,
            )
            .unwrap();
        protect("dependency").unwrap();
        service
            .execute_queued_job_for_fixture(&admitted.job_id)
            .unwrap();
        let result = service.job(&admitted.job_id).unwrap();
        assert!(matches!(result.state, api::JobState::Failed));
        assert_eq!(result.receipts.len(), selected.len());
        assert!(
            result
                .receipts
                .iter()
                .all(|r| r.status == "blocked" && r.removed_at_ms.is_none())
        );
        assert!(
            result.receipts.iter().any(|r| r.artifact_id == "dependency"
                && matches!(r.code.as_deref(), Some("active_lease" | "artifact_changed"))),
            "{:?}",
            result.receipts
        );
        protect("owned").unwrap();
        for id in ["owned", "parent", "alias", "child", "independent"] {
            let held = service.artifact(id).unwrap();
            assert!(
                !held.deletable && held.reasons.iter().any(|r| r == "active_lease"),
                "{id}"
            );
        }
    }

    #[test]
    fn lease_write_cannot_overwrite_a_newer_protection_or_revive_a_removed_target() {
        use super::super::read_tests::{record, save};
        use std::sync::atomic::AtomicU64;

        struct LeaseClock(AtomicU64);
        impl crate::platform::Clock for LeaseClock {
            fn now_utc(&self) -> time::OffsetDateTime {
                time::OffsetDateTime::from_unix_timestamp_nanos(
                    i128::from(self.0.load(Ordering::SeqCst)) * 1_000_000,
                )
                .unwrap()
            }
        }

        let fixture = Fixture::new();
        let mut service = scan_service(&fixture, Arc::new(ScanDocker::default()));
        let caller = system_caller();
        let now = service.now_ms();
        let clock = Arc::new(LeaseClock(AtomicU64::new(now)));
        service.clock = clock.clone();
        for id in ["a-first", "changed"] {
            save(&service, &record(id, now));
        }
        let protect = || {
            service.lease(
                api::LeaseSet {
                    lease_id: Some("short".into()),
                    artifact_ids: vec!["a-first".into(), "changed".into()],
                    duration_seconds: 1,
                },
                &caller,
            )
        };
        enum WaitFor {
            LastPin,
            Renewal,
            Projection,
        }
        let delayed = |target, resume_at| {
            std::thread::scope(|scope| {
                let waiting = fixture.database.transaction(|c| {
                    let lock = match target {
                        WaitFor::LastPin => "SELECT artifact_id FROM storage_artifacts WHERE artifact_id='changed' FOR UPDATE",
                        WaitFor::Renewal => "SELECT lease_id FROM storage_leases WHERE lease_id='short' FOR UPDATE",
                        WaitFor::Projection => "SELECT lease_id FROM dc2_storage_lease_artifacts
                            WHERE lease_id='short' AND artifact_id='changed' FOR UPDATE",
                    };
                    c.query_row(lock, [], |row| row.get::<_, String>(0))?;
                    let attempt = scope.spawn(|| crate::database::maintenance_context(protect));
                    let until = std::time::Instant::now() + Duration::from_secs(3);
                    while !c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
                        [],
                        |r| r.get::<_, bool>(0),
                    )? {
                        assert!(std::time::Instant::now() < until, "lease did not reach the locked row");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    clock.0.store(resume_at, Ordering::SeqCst);
                    if matches!(target, WaitFor::LastPin) {
                        c.execute("UPDATE storage_artifacts SET revision=revision+1,
                              record_json=jsonb_set(jsonb_set(record_json,'{artifact,protected}','true'),'{artifact,revision}',to_jsonb(revision+1))
                              WHERE artifact_id='changed'",[])?;
                    }
                    Ok(attempt)
                }).unwrap();
                waiting.join().unwrap()
            })
        };
        // Spend longer than the requested lifetime on the last pin or
        // the lease row itself, without a wall-clock delay.
        let remaining = [WaitFor::LastPin, WaitFor::Renewal].map(|target| {
            let grant = delayed(target, service.now_ms() + 2000).unwrap();
            let held = ["a-first", "changed"].map(|id| {
                let item = service.artifact(id).unwrap();
                !item.deletable && item.reasons.iter().any(|reason| reason == "active_lease")
            });
            (grant.expires_at_ms.saturating_sub(service.now_ms()), held)
        });
        assert_eq!(remaining, [(1000, [true; 2]); 2], "new lease and renewal");
        let original_expiry = service.now_ms() + 1000;
        // A backward clock cannot turn an extension into a shorter lease.
        let backwards = delayed(WaitFor::Renewal, service.now_ms() - 1).unwrap_err();
        assert_eq!(backwards.message, "lease_clock_changed");
        // A stall inside the write must roll back instead of committing
        // an expired renewal. A later release preserves the actual expiry.
        clock.0.fetch_add(100, Ordering::SeqCst);
        let expired = delayed(WaitFor::Projection, service.now_ms() + 2000).unwrap_err();
        assert_eq!(expired.message, "lease_expired");
        let released = service
            .release_lease(
                api::LeaseRelease {
                    lease_id: "short".into(),
                },
                &caller,
            )
            .unwrap();
        assert_eq!(released.expires_at_ms, original_expiry);
        let mut current = service.record("changed").unwrap();
        assert!(
            current.artifact.protected,
            "a lease must not roll back a newer pin"
        );
        current.artifact.removed_at_ms = Some(service.now_ms());
        save(&service, &current);
        let refused = protect().expect_err("removed records cannot be leased");
        assert_eq!(refused.message, "artifact_changed");
        assert_eq!(
            service.record("changed").unwrap().artifact.removed_at_ms,
            Some(service.now_ms())
        );
    }

    #[test]
    fn cancelled_storage_scan_stops_before_another_native_step() {
        let fixture = Fixture::new();
        let docker = Arc::new(ScanDocker::default());
        let service = scan_service(&fixture, docker.clone());
        let caller = system_caller();
        let scan = service
            .scan(
                api::Scan {
                    root: None,
                    repository_id: Some("project-alpha".into()),
                    idempotency_key: "cancel-initialized-scan".into(),
                },
                &caller,
            )
            .unwrap();
        assert!(service.begin_job(&scan.job_id).unwrap().is_some());
        let mut cursor = None;
        let budget = super::super::native::DiscoveryBudget::default();
        assert!(
            !service
                .execute_scan_step(&scan.job_id, &mut cursor, budget)
                .unwrap()
        );
        assert!(cursor.is_some());
        let progress = service.job(&scan.job_id).unwrap().scan_progress.unwrap();
        assert_eq!(progress.phase, "container_snapshot");
        assert_eq!(progress.steps_completed, 1);
        assert!(progress.last_success_at_ms.is_some());
        assert!(progress.retry_reason.is_none());
        service
            .cancel(
                api::JobReference {
                    job_id: scan.job_id.clone(),
                },
                &caller,
            )
            .unwrap();
        let complete = service
            .execute_scan_step(&scan.job_id, &mut cursor, budget)
            .unwrap();
        let job = service.job(&scan.job_id).unwrap();
        assert!(
            complete,
            "a cancelled scan must finish at its next batch boundary"
        );
        assert!(cursor.is_none());
        assert!(matches!(job.state, api::JobState::Cancelled));
        assert!(job.scan_progress.is_none());
        assert!(job.completed_at_ms.is_some());
        assert_eq!(docker.calls.load(Ordering::SeqCst), 0);
        fixture
            .database
            .read(|c| {
                let observed: Option<u64> = c.query_row(
                    "SELECT last_scan_at_ms FROM storage_scan_state WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(observed, None, "incomplete discovery must not be published");
                Ok(())
            })
            .unwrap();

        check_cleanup_cancellation(&fixture, &service, &caller);
        for (reason, next) in [
            ("active_process", "storage.artifact.get"),
            ("plan_expired", "storage.cleanup.plan"),
        ] {
            check_final_receipt_recovery(&fixture, &service, &caller, reason, next);
        }
    }

    fn check_final_receipt_recovery(
        fixture: &Fixture,
        service: &StorageService,
        caller: &Caller,
        reason: &str,
        next: &str,
    ) {
        use super::super::read_tests::{record, save};
        let key = format!("crash-after-last-receipt-{reason}");
        let mut item = record(&key, service.now_ms());
        save(service, &item);
        let plan = service
            .plan(
                api::PlanRequest {
                    artifact_ids: vec![item.artifact.artifact_id.clone()],
                    atomic: None,
                    automatic: false,
                    include_persistent_data: false,
                },
                caller,
            )
            .unwrap();
        let job = service
            .start(
                api::Start {
                    plan_id: plan.plan_id,
                    idempotency_key: key,
                },
                caller,
            )
            .unwrap();
        assert!(service.begin_job(&job.job_id).unwrap().is_some());
        // A crash after the last committed receipt leaves a durable claim.
        // Recovery must not repeat removal, replace the receipt or block the
        // next operation until a second daemon restart.
        fixture.database.call(|c| {
            c.execute("INSERT INTO storage_resource_locks (resource_key,job_id,exclusive) VALUES ($1,$2,1)",
                [&item.resource_key, &job.job_id])?;
            Ok(())
        }).unwrap();
        item.artifact.revision += 1;
        let receipt = api::ItemReceipt {
            artifact_id: item.artifact.artifact_id.clone(),
            status: "blocked".into(),
            code: Some(reason.into()),
            measured_bytes_before: Some(64),
            removed_at_ms: None,
            space_change: None,
        };
        service
            .commit_item(&job.job_id, item, receipt.clone(), 0)
            .unwrap();
        let restarted = super::super::read_tests::service(fixture);
        restarted.recover_jobs().unwrap();
        restarted
            .execute_queued_job_for_fixture(&job.job_id)
            .unwrap();
        let final_job = restarted.job(&job.job_id).unwrap();
        assert!(matches!(final_job.state, api::JobState::Failed));
        let advice = final_job.recovery.as_ref().expect("known terminal hold");
        assert_eq!(advice.reason, reason);
        assert!(!advice.retryable && !advice.waitable);
        assert_eq!(advice.options[0].operation.as_deref(), Some(next));
        assert_eq!(
            advice.options[0].target.as_ref(),
            (next == "storage.artifact.get").then_some(&receipt.artifact_id)
        );
        let history = restarted
            .history(api::HistoryRequest {
                artifact_id: Some(receipt.artifact_id.clone()),
                limit: Some(5),
                ..Default::default()
            })
            .unwrap();
        let sealed = history
            .jobs
            .iter()
            .find(|row| row.job_id == job.job_id)
            .unwrap();
        assert!(sealed.recovery.is_none());
        assert_eq!(
            sealed.error_code.as_deref(),
            Some("cleanup_has_blocked_items")
        );
        assert_eq!(
            json(&final_job.receipts).unwrap(),
            json(&vec![receipt]).unwrap()
        );
        // A pre-upgrade record can lack a reliable discriminator. Expiry
        // alone cannot distinguish a checkout from artifact cleanup.
        fixture.database.call(|c| {
            c.execute("UPDATE storage_plans SET plan_json=plan_json-'checkout_removal' WHERE plan_id=$1", [job.plan_id.as_ref().unwrap()])?;
            Ok(())
        }).unwrap();
        let unbound = restarted.job(&job.job_id).unwrap();
        assert!(unbound.recovery.is_none());
        assert_eq!(
            json(&unbound.receipts).unwrap(),
            json(&final_job.receipts).unwrap()
        );
        fixture
            .database
            .read(|c| {
                assert!(
                    !c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM storage_resource_locks WHERE job_id=$1)",
                        [&job.job_id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "finished cleanup left its claim behind"
                );
                Ok(())
            })
            .unwrap();
    }

    // A terminal cancellation and every item receipt must survive together,
    // including a worker trying to start the job during the receipt write.
    fn check_cleanup_cancellation(fixture: &Fixture, service: &StorageService, caller: &Caller) {
        use super::super::read_tests::{record, save};
        let ids = ["cancel-a", "cancel-b"];
        for id in ids {
            save(service, &record(id, service.now_ms()));
        }
        let plan = service
            .plan(
                api::PlanRequest {
                    atomic: None,
                    artifact_ids: ids.map(String::from).into(),
                    automatic: false,
                    include_persistent_data: false,
                },
                caller,
            )
            .unwrap();
        assert!(plan.ready, "{plan:?}");
        let queue = |key: &str| {
            let job = service
                .start(
                    api::Start {
                        plan_id: plan.plan_id.clone(),
                        idempotency_key: key.into(),
                    },
                    caller,
                )
                .unwrap();
            api::JobReference { job_id: job.job_id }
        };
        let queued = queue("cancel-during-admission");
        let count_receipts = |id: &str| {
            fixture
                .database
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT count(*) FROM storage_item_receipts WHERE job_id=$1",
                        [id],
                        |r| r.get::<_, u64>(0),
                    )?)
                })
                .unwrap()
        };
        let check_receipts = |job: api::Job, first_status: &str| {
            assert!(matches!(job.state, api::JobState::Cancelled));
            assert!(job.completed_at_ms.is_some());
            assert_eq!(
                job.receipts
                    .iter()
                    .map(|r| r.artifact_id.as_str())
                    .collect::<Vec<_>>(),
                ids
            );
            assert_eq!(job.receipts[0].status, first_status);
            assert_eq!(job.receipts[1].status, "cancelled");
            assert_eq!(job.receipts[1].code.as_deref(), Some("cleanup_cancelled"));
            assert_eq!(count_receipts(&job.job_id), 2);
        };
        // A database interruption on the second item must roll back the first
        // item AND the terminal job. A retry can then complete normally.
        fixture.database.call(|c| {
            c.execute("ALTER TABLE storage_item_receipts ADD CONSTRAINT fixture_cancel CHECK (artifact_id <> 'cancel-b')", [])?;
            Ok(())
        }).unwrap();
        assert!(service.cancel(queued.clone(), caller).is_err());
        assert_eq!(count_receipts(&queued.job_id), 0);
        assert!(matches!(
            service.job(&queued.job_id).unwrap().state,
            api::JobState::Queued
        ));
        fixture
            .database
            .call(|c| {
                c.execute(
                    "ALTER TABLE storage_item_receipts DROP CONSTRAINT fixture_cancel",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let cancelled = std::thread::scope(|scope| {
            let (cancel, attempt) = fixture.database.transaction(|connection| {
                connection.execute("LOCK TABLE storage_item_receipts IN SHARE MODE", [])?;
                let wait = |sql: &str| -> Result<(), DatabaseError> {
                    let until = std::time::Instant::now() + Duration::from_secs(2);
                    while !connection.query_row(sql, [], |row| row.get::<_, bool>(0))? {
                        assert!(std::time::Instant::now() < until, "missing expected PostgreSQL lock wait");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(())
                };
                let cancel = scope.spawn(|| service.cancel(queued.clone(), caller));
                wait("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))")?;
                let attempt = scope.spawn(|| {
                    crate::database::maintenance_context(|| service.begin_job(&queued.job_id))
                });
                wait("SELECT EXISTS(SELECT 1 FROM pg_locks cancel, pg_locks claim
                      WHERE NOT cancel.granted AND NOT claim.granted
                      AND pg_backend_pid()=ANY(pg_blocking_pids(cancel.pid))
                      AND cancel.pid=ANY(pg_blocking_pids(claim.pid)))")?;
                Ok((cancel, attempt))
            }).unwrap();
            assert!(
                attempt.join().unwrap().unwrap().is_none(),
                "worker revived a cancelled queued job"
            );
            cancel.join().unwrap().unwrap()
        });
        assert_eq!(cancelled.started_at_ms, None);
        check_receipts(cancelled, "cancelled");
        check_receipts(service.cancel(queued.clone(), caller).unwrap(), "cancelled");

        // The inverse ordering can leave an interrupted running job in
        // cancelling state. Recover without doing any further native work.
        let interrupted = queue("cancel-before-restart");
        assert!(service.begin_job(&interrupted.job_id).unwrap().is_some());
        assert!(matches!(
            service.cancel(interrupted.clone(), caller).unwrap().state,
            api::JobState::Cancelling
        ));
        // The worker had already checked one item when cancellation arrived.
        // Commit that result and leave its resource lock as a crash would.
        let mut item = service.record(ids[0]).unwrap();
        fixture.database.call(|c| {
            c.execute("INSERT INTO storage_resource_locks (resource_key,job_id,exclusive) VALUES ($1,$2,1)",
                [&item.resource_key, &interrupted.job_id])?;
            Ok(())
        }).unwrap();
        item.artifact.revision += 1;
        let checked = service
            .commit_item(
                &interrupted.job_id,
                item,
                api::ItemReceipt {
                    artifact_id: ids[0].into(),
                    status: "blocked".into(),
                    code: Some("artifact_changed".into()),
                    measured_bytes_before: Some(64),
                    removed_at_ms: None,
                    space_change: None,
                },
                0,
            )
            .unwrap();
        assert!(matches!(checked.state, api::JobState::Cancelling));
        let restarted = super::super::read_tests::service(fixture);
        restarted.recover_jobs().unwrap();
        assert!(restarted.begin_job(&interrupted.job_id).unwrap().is_none());
        check_receipts(restarted.job(&queued.job_id).unwrap(), "cancelled");
        check_receipts(restarted.job(&interrupted.job_id).unwrap(), "blocked");
        assert_eq!(
            restarted
                .history(api::HistoryRequest {
                    artifact_id: Some(ids[1].into()),
                    ..Default::default()
                })
                .unwrap()
                .jobs
                .len(),
            2
        );
        fixture
            .database
            .read(|c| {
                assert!(!c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_resource_locks WHERE job_id=$1)",
                    [&interrupted.job_id],
                    |r| r.get::<_, bool>(0)
                )?);
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn permanent_discovery_error_finishes_scan_with_terminal_state() {
        for (message, expected) in [
            ("fixture_discovery_failed", "fixture_discovery_failed"),
            ("private /fixture/output\nnot a code", "storage_unavailable"),
        ] {
            check_terminal_scan(message, expected).await;
        }
    }

    async fn check_terminal_scan(message: &'static str, expected: &str) {
        let fixture = Fixture::new();
        let service = failure_scan_service(
            &fixture,
            devcoordinator2_api::ErrorCode::StorageUnavailable,
            message,
        );
        let caller = system_caller();
        let scan = service
            .scan(
                api::Scan {
                    root: None,
                    repository_id: None,
                    idempotency_key: "permanent-discovery-error".into(),
                },
                &caller,
            )
            .unwrap();
        service
            .run_paced_observation_for_test(scan.clone(), caller.uid, Duration::from_secs(5))
            .await;
        let service = scan_service(&fixture, Arc::new(ScanDocker::default()));
        let job = service.job(&scan.job_id).unwrap();
        assert!(matches!(job.state, api::JobState::Failed));
        assert_eq!(job.job_id, scan.job_id);
        assert!(job.completed_at_ms.is_some());
        assert_eq!(job.error_code.as_deref(), Some(expected));
        assert!(service.pending_jobs().unwrap().is_empty());
    }

    #[test]
    fn database_unavailable_scan_error_remains_retryable() {
        use devcoordinator2_api::ErrorCode;
        check_scan_retry(
            ErrorCode::StorageUnavailable,
            "storage_database_unavailable",
            "storage_database_unavailable",
        );
        check_scan_retry(ErrorCode::Busy, "busy /fixture/private", "ownership_busy");
    }

    fn check_scan_retry(
        code: devcoordinator2_api::ErrorCode,
        message: &'static str,
        expected: &str,
    ) {
        let fixture = Fixture::new();
        let service = failure_scan_service(&fixture, code, message);
        let caller = system_caller();
        let scan = service
            .scan(
                api::Scan {
                    root: None,
                    repository_id: None,
                    idempotency_key: "database-unavailable-scan".into(),
                },
                &caller,
            )
            .unwrap();
        let job = scan_job_for_test(service.clone(), scan.job_id.clone(), None);
        let mut saw_retry = false;
        for _ in 0..100 {
            let result = job.run(
                &mut crate::maintenance::Budget::new(Duration::from_millis(25), 256, 256 * 1024),
                None,
            );
            match result.status {
                crate::maintenance::JobStatus::Continue { .. } => {}
                crate::maintenance::JobStatus::Retry { reason } => {
                    assert!(crate::maintenance::is_error_code(&reason));
                    saw_retry = true;
                    break;
                }
                status => panic!("database outage must not terminalize scan: {status:?}"),
            }
        }
        assert!(saw_retry);
        let progress = service.job(&scan.job_id).unwrap().scan_progress.unwrap();
        assert_eq!(progress.retry_reason.as_deref(), Some(expected));
        assert_eq!(progress.steps_completed, 1);
        assert!(progress.last_success_at_ms.is_some());
        assert!(matches!(
            service.job(&scan.job_id).unwrap().state,
            api::JobState::Running
        ));
    }

    // The real storage worker, native discovery and maintenance scheduler use
    // PostgreSQL here. Only the Docker adapter pauses one bounded step; no host
    // daemon, container or live authority database participates in this test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn storage_scan_yields_capacity_to_waiting_cleanup_admission() {
        use std::{future::Future, task::Poll};

        let fixture = Fixture::new();
        let (entered, ready) = oneshot::channel();
        let (release, receiver) = mpsc::channel();
        let docker = Arc::new(ScanDocker {
            boundary: Mutex::new(Some((entered, receiver))),
            ..Default::default()
        });
        let service = scan_service(&fixture, docker.clone());
        let caller = system_caller();
        service.capacity.set_cap(Some(1), "fixture").unwrap();
        let scheduler =
            Arc::new(crate::maintenance::Scheduler::new(fixture.database.clone(), 1, 4).unwrap());
        service.set_maintenance_scheduler(Arc::downgrade(&scheduler));
        let scan = service
            .scan(
                api::Scan {
                    root: None,
                    repository_id: Some("project-alpha".into()),
                    idempotency_key: "yield-scan-capacity".into(),
                },
                &caller,
            )
            .unwrap();
        let (_stop, shutdown) = watch::channel(false);
        let worker = tokio::spawn({
            let service = service.clone();
            let scan = scan.clone();
            let shutdown = shutdown.clone();
            async move { service.run_job(scan, caller.uid, shutdown).await }
        });
        tokio::time::timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        // The worker is blocked in the actual native step. Status must
        // remain available independently of the private discovery cursor.
        let active = service.job(&scan.job_id).unwrap().scan_progress.unwrap();
        assert_eq!(active.phase, "container_snapshot");
        assert_eq!(active.steps_completed, 1);
        assert!(active.last_success_at_ms.is_some());
        service
            .capacity
            .register_run("cleanup-admission", caller.uid)
            .unwrap();
        let mut admission = Box::pin(service.capacity.admit_native(
            "cleanup-admission",
            "storage",
            caller.uid,
            shutdown,
        ));
        assert!(matches!(
            std::future::poll_fn(|cx| Poll::Ready(admission.as_mut().poll(cx))).await,
            Poll::Pending
        ));
        assert_eq!(service.capacity.snapshot().unwrap().waiting, 1);
        release.send(()).unwrap();
        let permit = tokio::time::timeout(Duration::from_secs(5), admission)
            .await
            .unwrap()
            .unwrap();
        let state_when_admitted = service.job(&scan.job_id).unwrap().state;
        service
            .cancel(
                api::JobReference {
                    job_id: scan.job_id.clone(),
                },
                &caller,
            )
            .unwrap();
        drop(permit);
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        service
            .capacity
            .unregister_run("cleanup-admission")
            .unwrap();
        scheduler.shutdown_and_join();
        assert!(
            matches!(state_when_admitted, api::JobState::Running),
            "cleanup must receive capacity before discovery finishes"
        );
        assert!(matches!(
            service.job(&scan.job_id).unwrap().state,
            api::JobState::Cancelled
        ));
        assert_eq!(
            docker.calls.load(Ordering::SeqCst),
            1,
            "cancelled discovery must not start another native batch"
        );
        assert_eq!(service.capacity.snapshot().unwrap().active, 0);
    }

    #[test]
    fn storage_scan_requests_are_delayed_after_a_large_run() {
        assert_eq!(scan_after_request(1_000, None), 2_000);
        assert_eq!(scan_after_request(1_000, Some(900_000)), 1_200_000);
        assert_eq!(scan_after_completion(1_000), 301_000);
    }
}
