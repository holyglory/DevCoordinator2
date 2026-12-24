//! A cleanup job has one request and receipt stream. Each independent
//! component gets its own claims, whole-component preflight and final checks.
use super::*;
use crate::storage::{
    OBSERVATION_FRESH_MS, Record, SAFETY_FRESH_MS, StoredPlan, change, cleanup,
    native::{DiscoveryBudget, ReobserveCursor},
    new_id,
};

pub(super) struct Hold {
    item: Option<usize>,
    error: ProtocolError,
    failed_observation: bool,
}

pub(super) enum GroupOutcome {
    Settled,
    Recheck,
    Deferred(ProtocolError),
    Paused,
}

/// Shutdown suspends an admitted job. It is neither a failed probe nor a
/// request to cancel the remaining items. Finite execution has no signal.
#[derive(Clone, Copy, Default)]
pub(super) struct Shutdown<'a>(Option<&'a watch::Receiver<bool>>);

impl Shutdown<'_> {
    pub(super) fn requested(self) -> bool {
        self.0.is_some_and(|signal| *signal.borrow())
    }
}

pub(super) enum Step {
    Complete,
    Paused,
}

impl From<ProtocolError> for Hold {
    fn from(error: ProtocolError) -> Self {
        Self {
            item: None,
            error,
            failed_observation: false,
        }
    }
}

impl Hold {
    pub(super) fn item(index: usize, error: ProtocolError) -> Self {
        Self {
            item: Some(index),
            error,
            failed_observation: false,
        }
    }

    fn observation(index: usize, error: ProtocolError) -> Self {
        Self {
            item: Some(index),
            error,
            failed_observation: true,
        }
    }
}

// A competing resource claim and an unavailable authority are temporary.
// Actual consumers, leases, pins, and native probe failures are final holds.
pub(super) fn transient(error: &ProtocolError) -> bool {
    use devcoordinator2_api::ErrorCode;
    matches!(
        (error.code, error.message.as_str()),
        (ErrorCode::Busy, "artifact_cleanup_in_progress")
            | (
                ErrorCode::StorageUnavailable,
                "storage_database_unavailable"
            )
    )
}

impl StorageService {
    pub(super) async fn run_cleanup(
        &self,
        run: &str,
        uid: u32,
        id: &str,
        mut permit: Option<crate::capacity::NativePermit>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), ProtocolError> {
        loop {
            if *shutdown.borrow() {
                // Startup recovery resumes the durable job and its intents.
                return Ok(());
            }
            let step = match permit.take() {
                Some(permit) => permit,
                None => {
                    self.capacity
                        .admit_native(run, "storage", uid, shutdown.clone())
                        .await?
                }
            };
            let id = id.to_owned();
            let signal = shutdown.clone();
            let result = self
                .blocking(move |service| service.execute_job_until(&id, Shutdown(Some(&signal))))
                .await;
            drop(step);
            if *shutdown.borrow() {
                return Ok(());
            }
            let Err(error) = &result else {
                return result;
            };
            if !transient(error) {
                return result;
            }
            // Do not retain a capacity slot or any resource claims while
            // waiting. Every pass goes through native admission and rereads
            // the authoritative job, completed receipts and original plan.
            let scheduler = self
                .maintenance_scheduler
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .upgrade()
                .ok_or_else(|| blocked("maintenance_scheduler_unavailable"))?;
            if !scheduler
                .wait_retry(&mut scheduler.retry_events(), None, shutdown)
                .await
            {
                return Ok(());
            }
        }
    }

    pub(super) fn execute_cleanup(
        &self,
        job: &api::Job,
        shutdown: Shutdown<'_>,
    ) -> Result<(), ProtocolError> {
        let plan = self.stored_plan(
            job.plan_id
                .as_deref()
                .ok_or_else(|| blocked("cleanup_plan_missing"))?,
        )?;
        let (uid, local, approved, pending) = self
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT caller_uid, request_json @> '{\"local_revalidation\":true}',
                        request_json->>'approval_receipt_id' IS NOT NULL,
                        COALESCE((SELECT jsonb_agg(i.artifact_id)
                            FROM storage_item_intents i WHERE i.job_id=j.job_id AND NOT EXISTS
                              (SELECT 1 FROM storage_item_receipts r WHERE r.job_id=i.job_id
                                 AND r.artifact_id=i.artifact_id)), '[]'::jsonb)::text
                 FROM storage_jobs j WHERE j.job_id=$1",
                    [&job.job_id],
                    |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            r.get::<_, bool>(1)?,
                            r.get::<_, bool>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )?)
            })
            .map_err(db_error)?;
        let local = local
            && !approved
            && !plan.public.automatic
            && plan.local_uid == Some(uid)
            && job.actor == format!("uid:{uid}");
        let atomic = plan.public.atomic || approved;
        // A crash can leave a claim and intent outside normal selection order.
        // Reconcile that effect first, while its original claim is still held.
        let pending: BTreeSet<String> = parse(&pending)?;
        let mut groups = plan.groups(atomic);
        if !pending.is_empty() {
            groups.sort_by_key(|group| {
                !group
                    .iter()
                    .any(|i| pending.contains(&plan.records[*i].artifact.artifact_id))
            });
        }
        let mut deferred = None;
        for indices in groups {
            if shutdown.requested() {
                return Ok(());
            }
            let latest = self.job(&job.job_id)?;
            if !matches!(latest.state, api::JobState::Running) {
                break;
            }
            let mut group = plan.group(&indices);
            group.public.atomic = atomic;
            let belongs = |receipt: &&api::ItemReceipt| {
                group
                    .records
                    .iter()
                    .any(|record| record.artifact.artifact_id == receipt.artifact_id)
            };
            let completed = latest.receipts.iter().filter(belongs).collect::<Vec<_>>();
            if completed.len() == group.records.len() {
                continue;
            }
            if completed.iter().any(|receipt| receipt.status != "removed")
                || group
                    .public
                    .items
                    .iter()
                    .any(|item| !item.blockers.is_empty())
                || (!approved
                    && group.checkout_removal.as_ref().is_some_and(|data| {
                        data.targets
                            .iter()
                            .any(|target| !target.observed.possible_data_loss.is_empty())
                    }))
            {
                self.hold_group(&latest, &group, None)?;
                continue;
            }
            // A previously started effect first needs the exact intent/absence
            // protocol. Reissuing a plan must never explain an unverified loss.
            let recovering = group
                .records
                .iter()
                .any(|record| pending.contains(&record.artifact.artifact_id));
            let started = !completed.is_empty() || recovering;
            let refresh = local && plan.disposable(&indices);
            if !started && !refresh && self.now_ms() >= group.public.expires_at_ms {
                self.hold_group(&latest, &group, Some(blocked("plan_expired").into()))?;
                continue;
            }
            let claims = match self.lock_resources(&job.job_id, &group.records) {
                Ok(guard) => guard,
                Err(error) if started && transient(&error) => return Err(error),
                Err(error) if transient(&error) => {
                    deferred = Some(error);
                    continue;
                }
                Err(error) => {
                    self.hold_group(&latest, &group, Some(error.into()))?;
                    continue;
                }
            };
            // Context discovery and native validation can outlive a project
            // revision. Keep the claims and allow one fresh comparison of
            // the entire unstarted component against the original review.
            let mut can_recheck = !started && refresh;
            loop {
                if !started {
                    match self.prepare_group(&latest, &plan, &mut group, refresh, shutdown) {
                        Ok(Step::Complete) => {}
                        Ok(Step::Paused) => return Ok(()),
                        Err(hold) => {
                            if transient(&hold.error) {
                                deferred = Some(hold.error);
                            } else {
                                self.hold_group(&latest, &group, Some(hold))?;
                            }
                            break;
                        }
                    }
                }
                match self.execute_group(&latest, &plan, &group, can_recheck, shutdown)? {
                    GroupOutcome::Recheck => {
                        can_recheck = false;
                        continue;
                    }
                    GroupOutcome::Settled => {}
                    GroupOutcome::Deferred(error) => deferred = Some(error),
                    GroupOutcome::Paused => {
                        if recovering {
                            claims.retain_for_recovery();
                        }
                        return Ok(());
                    }
                }
                break;
            }
        }

        let latest = self.job(&job.job_id)?;
        if matches!(latest.state, api::JobState::Running)
            && let Some(error) = deferred
        {
            return Err(error);
        }
        let failed = latest.receipts.iter().any(|r| r.status != "removed");
        let state = if !failed {
            api::JobState::Completed
        } else if latest
            .receipts
            .iter()
            .any(|r| matches!(r.status.as_str(), "removed" | "partial"))
        {
            api::JobState::Partial
        } else {
            api::JobState::Failed
        };
        self.finish(
            &job.job_id,
            state,
            failed.then(|| blocked("cleanup_has_blocked_items")),
        )
    }

    /// Only an item whose own native observation failed loses its safe
    /// inventory label. A skipped sibling gets just its receipt.
    pub(super) fn hold_group(
        &self,
        job: &api::Job,
        group: &StoredPlan,
        hold: Option<Hold>,
    ) -> Result<(), ProtocolError> {
        let updated = self
            .database
            .transaction(|c| {
                let value = c.query_row(
                    "SELECT job_json FROM storage_jobs WHERE job_id=$1 FOR UPDATE",
                    [&job.job_id],
                    |r| r.get::<_, String>(0),
                )?;
                let mut current: api::Job = parse(&value).map_err(DatabaseError::Domain)?;
                if !matches!(current.state, api::JobState::Running) {
                    return Ok(None);
                }
                if let Some(Hold {
                    item: Some(index),
                    error,
                    failed_observation: true,
                }) = &hold
                    && group
                        .checkout_removal
                        .as_ref()
                        .is_none_or(|d| *index >= d.targets.len())
                {
                    Self::invalidate_failed_observation(
                        c,
                        &group.records[*index],
                        &storage_error_code(error),
                        self.now_ms(),
                    )?;
                }
                let before = current.receipts.len();
                for (index, item) in group.public.items.iter().enumerate() {
                    if current
                        .receipts
                        .iter()
                        .any(|r| r.artifact_id == item.artifact_id)
                    {
                        continue;
                    }
                    let loss = group.checkout_removal.as_ref().is_some_and(|data| {
                        data.targets
                            .get(index)
                            .is_some_and(|t| !t.observed.possible_data_loss.is_empty())
                    });
                    let code = item
                        .blockers
                        .first()
                        .map(|code| storage_reason(code).unwrap_or("storage_blocked").to_owned())
                        .or_else(|| {
                            hold.as_ref()
                                .filter(|h| h.item.is_none_or(|i| i == index))
                                .map(|h| storage_error_code(&h.error))
                        })
                        .unwrap_or_else(|| {
                            if loss && !group.public.atomic {
                                "exact_data_loss_approval_required".into()
                            } else {
                                cleanup::held_code(group.public.atomic).into()
                            }
                        });
                    let receipt = api::ItemReceipt {
                        artifact_id: item.artifact_id.clone(),
                        status: "blocked".into(),
                        code: Some(code),
                        measured_bytes_before: item.allocated_bytes,
                        removed_at_ms: None,
                        space_change: None,
                    };
                    c.execute(
                        "INSERT INTO storage_item_receipts VALUES($1,$2,$3,$4)",
                        crate::database::params![
                            job.job_id,
                            item.artifact_id,
                            current.receipts.len() as i64,
                            json(&receipt).map_err(DatabaseError::Domain)?
                        ],
                    )?;
                    current.receipts.push(receipt);
                }
                if before == current.receipts.len() {
                    return Ok(None);
                }
                c.execute(
                    "UPDATE storage_jobs SET job_json=$1 WHERE job_id=$2",
                    crate::database::params![
                        json(&current).map_err(DatabaseError::Domain)?,
                        job.job_id
                    ],
                )?;
                Ok(Some(current))
            })
            .map_err(db_error)?;
        if let Some(current) = updated {
            self.publish(&current, "progress");
        }
        Ok(())
    }

    fn invalidate_failed_observation(
        c: &crate::database::Transaction<'_>,
        checked: &Record,
        reason: &str,
        now: u64,
    ) -> Result<(), DatabaseError> {
        // Dynamic guards have their own authoritative state. Never replace
        // it, or a more recent observation, with an earlier failed check.
        if matches!(
            reason,
            "active_lease"
                | "explicitly_protected"
                | "protected_shared_data"
                | "cleanup_cancelled"
                | "plan_expired"
        ) {
            return Ok(());
        }
        let id = &checked.artifact.artifact_id;
        let value = c
            .query_row(
                "SELECT record_json FROM storage_artifacts WHERE artifact_id=$1 FOR UPDATE",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let Some(value) = value else { return Ok(()) };
        let mut current: Record = parse(&value).map_err(DatabaseError::Domain)?;
        if current.update_sequence != checked.update_sequence
            || require_unchanged(checked, &current).is_err()
        {
            return Ok(());
        }
        if !current.blockers.iter().any(|b| b == reason) {
            current.blockers.push(reason.to_owned());
        }
        current.artifact.verified_at_ms = None;
        current.artifact.revision += 1;
        current.update_sequence = crate::storage::next_sequence(c)?;
        c.execute(
            "UPDATE storage_artifacts SET revision=$1,record_json=$2,updated_at_ms=$3
             WHERE artifact_id=$4 AND revision=$5",
            crate::database::params![
                current.artifact.revision,
                json(&current).map_err(DatabaseError::Domain)?,
                now,
                id,
                checked.artifact.revision
            ],
        )?;
        Ok(())
    }

    fn check_cleanup_policy(&self, plan: &StoredPlan) -> Result<(), ProtocolError> {
        for (scope, revision) in &plan.policies {
            if self
                .policy(api::Scope {
                    repository_id: (!scope.is_empty()).then_some(scope.clone()),
                })?
                .revision
                != *revision
            {
                return Err(conflict("policy_changed"));
            }
        }
        Ok(())
    }

    pub(super) fn cleanup_guard(
        &self,
        plan: &StoredPlan,
        context: &mut Context,
    ) -> Result<(), ProtocolError> {
        self.check_cleanup_policy(plan)?;
        if let Some(data) = &plan.checkout_removal {
            self.database
                .transaction(|c| Self::checkout_execution_revision(c, data, false))
                .map_err(db_error)?;
        }
        if plan
            .checkout_removal
            .as_ref()
            .is_none_or(|d| plan.records.len() > d.targets.len())
        {
            self.database
                .read(|c| plan.require_owners(c))
                .map_err(db_error)?;
            let now = self.now_ms();
            if now > plan.public.expires_at_ms {
                return Err(blocked("plan_expired"));
            }
            context.cleanup_deadline =
                Some((std::time::Instant::now(), plan.public.expires_at_ms - now));
        }
        Ok(())
    }

    fn prepare_group(
        &self,
        job: &api::Job,
        plan: &StoredPlan,
        group: &mut StoredPlan,
        refresh: bool,
        shutdown: Shutdown<'_>,
    ) -> Result<Step, Hold> {
        if shutdown.requested() {
            return Ok(Step::Paused);
        }
        self.check_cleanup_policy(group)?;
        let now = self.now_ms();
        let expired = now >= group.public.expires_at_ms;
        if expired && !refresh {
            return Err(blocked("plan_expired").into());
        }
        // Leave room for a complete native probe at the irreversible step.
        // A non-renewable approval or persistent target keeps its exact limit.
        let mut reissue = refresh
            && group.public.expires_at_ms.saturating_sub(now)
                <= crate::storage::native::PROBE_TIMEOUT.as_millis() as u64;
        let ids = group
            .records
            .iter()
            .map(|record| record.artifact.artifact_id.clone())
            .collect::<Vec<_>>();
        let current = if let Some(data) = &group.checkout_removal {
            let revision = self
                .database
                .transaction(|c| Self::checkout_execution_revision(c, data, refresh))
                .map_err(db_error)?;
            reissue |= revision != data.public.project_revision;
            if group.records.len() > data.targets.len() {
                self.database
                    .read(|c| group.require_owners(c))
                    .map_err(db_error)?;
                let outputs = &ids[data.targets.len()..];
                if self.plan_records(outputs)?.values().any(|r| {
                    r.artifact.removed_at_ms.is_none() && !outputs.contains(&r.artifact.artifact_id)
                }) {
                    return Err(conflict("artifact_changed").into());
                }
            }
            self.reconcile_matches(&ids)?
        } else {
            // A newly nested artifact or dependency was never selected.
            self.database
                .read(|c| group.require_owners(c))
                .map_err(db_error)?;
            let records = self.plan_records(&ids)?;
            if records.values().any(|r| {
                r.artifact.removed_at_ms.is_none() && !ids.contains(&r.artifact.artifact_id)
            }) {
                return Err(conflict("artifact_changed").into());
            }
            records
        };
        let source_count = group
            .checkout_removal
            .as_ref()
            .map_or(0, |d| d.targets.len());
        let observed = if source_count == 0 {
            self.base_artifacts(&current)?.0
        } else if source_count < ids.len() {
            let outputs = current
                .iter()
                .filter(|(id, _)| ids[source_count..].contains(id))
                .map(|(id, r)| (id.clone(), r.clone()))
                .collect();
            self.base_artifacts(&outputs)?.0
        } else {
            BTreeMap::new()
        };
        for (i, bound) in group.records.iter_mut().enumerate() {
            if shutdown.requested() {
                return Ok(Step::Paused);
            }
            let check = || -> Result<bool, ProtocolError> {
                let current = current
                    .get(&ids[i])
                    .ok_or_else(|| conflict("artifact_changed"))?;
                require_unchanged(bound, current)?;
                let item = &group.public.items[i];
                let mut revalidate = item.requires_revalidation;
                if i >= source_count {
                    let row = observed
                        .get(&ids[i])
                        .ok_or_else(|| conflict("artifact_changed"))?;
                    if !row.deletable {
                        if row.reasons != ["checks_expired"] {
                            return Err(blocked(
                                row.reasons
                                    .first()
                                    .map_or("artifact_changed", String::as_str),
                            ));
                        }
                        revalidate = true;
                    }
                    if group.public.automatic && !row.automatic_eligible {
                        return Err(blocked("automatic_policy_not_due"));
                    }
                    if revalidate && !(refresh && cleanup::targeted(current)) {
                        return Err(blocked("checks_expired"));
                    }
                    return Ok(revalidate || (expired && cleanup::targeted(current)));
                }
                Ok(false)
            };
            if check().map_err(|error| Hold::item(i, error))? {
                let Some(refreshed) = self
                    .observe_for_cleanup(job, &current[&ids[i]], shutdown)
                    .map_err(|error| Hold::observation(i, error))?
                else {
                    return Ok(Step::Paused);
                };
                bound.artifact.verified_at_ms = refreshed.artifact.verified_at_ms;
                reissue = true;
            }
        }
        if !reissue && group.records.len() == 1 {
            return Ok(Step::Complete);
        }
        for (i, record) in group.records.iter().enumerate() {
            if shutdown.requested() {
                return Ok(Step::Paused);
            }
            let check = || -> Result<Option<Context>, ProtocolError> {
                let latest = self.job(&job.job_id)?;
                if !matches!(latest.state, api::JobState::Running) {
                    return Err(blocked("cleanup_cancelled"));
                }
                let Some(mut context) = self.context_until(None, None, shutdown)? else {
                    return Ok(None);
                };
                self.checkout_job_context(plan, group, &latest, &ids[i], &mut context)?;
                if reissue && let Some(target) = context.checkout_removals.get_mut(&ids[i]) {
                    // This context is solely for the read-only comparison. It
                    // has no remaining lifetime and cannot be used to unlink.
                    target.expires_at_ms = context.now_ms;
                    context.checkout_sampled_at = None;
                }
                Ok(Some(context))
            };
            let Some(context) = check().map_err(|error| Hold::item(i, error))? else {
                return Ok(Step::Paused);
            };
            if shutdown.requested() {
                return Ok(Step::Paused);
            }
            self.backend
                .validate(record, &context, &ids)
                .map_err(|error| Hold::observation(i, error))?;
        }
        if shutdown.requested() {
            return Ok(Step::Paused);
        }
        if reissue {
            self.publish_refresh(job, group)?;
        }
        Ok(Step::Complete)
    }

    fn observe_for_cleanup(
        &self,
        job: &api::Job,
        bound: &Record,
        shutdown: Shutdown<'_>,
    ) -> Result<Option<Record>, ProtocolError> {
        let mut cursor = ReobserveCursor::default();
        let Some(mut context) = self.context_until(None, None, shutdown)? else {
            return Ok(None);
        };
        loop {
            if shutdown.requested() {
                return Ok(None);
            }
            if !matches!(self.job(&job.job_id)?.state, api::JobState::Running) {
                return Err(blocked("cleanup_cancelled"));
            }
            if cursor.needs_context() {
                let Some(fresh) = self.context_until(None, None, shutdown)? else {
                    return Ok(None);
                };
                context = fresh;
            }
            if let Some(candidate) = self.backend.reobserve_step(
                bound,
                &context,
                &mut cursor,
                DiscoveryBudget::default(),
            )? {
                if let Some(code) = candidate.blockers.first() {
                    return Err(blocked(code));
                }
                require_unchanged(bound, &candidate)?;
                if candidate
                    .artifact
                    .verified_at_ms
                    .is_none_or(|t| self.now_ms().saturating_sub(t) > OBSERVATION_FRESH_MS)
                {
                    return Err(blocked("checks_expired"));
                }
                return Ok(Some(candidate));
            }
        }
    }

    fn successor(
        group: &StoredPlan,
        revision: Option<u64>,
        now: u64,
    ) -> Result<StoredPlan, ProtocolError> {
        let mut fresh = if let Some(data) = &group.checkout_removal {
            let (mut plan, review) = Self::checkout_build_review(
                &data.public.project_id,
                group.public.atomic,
                revision.ok_or_else(|| conflict("project_changed"))?,
                &group.records,
                data.targets.clone(),
                None,
                now,
            )?;
            if !review.ready || review.requires_approval || !review.blockers.is_empty() {
                return Err(conflict("checkout_plan_changed"));
            }
            plan.checkout_removal
                .as_mut()
                .expect("checked review")
                .witnesses = data.witnesses.clone();
            plan.storage_witnesses = group.storage_witnesses.clone();
            plan.policies = group.policies.clone();
            plan
        } else {
            let mut plan = group.clone();
            plan.public.plan_id = new_id("sp")?;
            plan.public.created_at_ms = now;
            plan.public.expires_at_ms = now.saturating_add(SAFETY_FRESH_MS);
            for item in &mut plan.public.items {
                item.requires_revalidation = false;
            }
            plan
        };
        fresh.predecessor_id = Some(group.public.plan_id.clone());
        fresh.local_uid = None;
        Ok(fresh)
    }

    fn publish_refresh(&self, job: &api::Job, group: &mut StoredPlan) -> Result<(), ProtocolError> {
        self.check_cleanup_policy(group)?;
        let fresh =
            self.database
                .transaction(|c| {
                    let (raw, uid, authorized) = c.query_row(
                "SELECT job_json, caller_uid, request_json @> '{\"local_revalidation\":true}'
                    AND request_json->>'approval_receipt_id' IS NULL
                 FROM storage_jobs WHERE job_id=$1 FOR UPDATE",
                [&job.job_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, bool>(2)?)),
            )?;
                    let mut current: api::Job = parse(&raw).map_err(DatabaseError::Domain)?;
                    if !matches!(current.state, api::JobState::Running) {
                        return Err(DatabaseError::Domain(blocked("cleanup_cancelled")));
                    }
                    if !authorized
                        || group.local_uid != Some(uid)
                        || current.actor != job.actor
                        || current.plan_id.as_ref() != Some(&group.public.plan_id)
                    {
                        return Err(DatabaseError::Domain(conflict("plan_expired")));
                    }
                    let revision = group
                        .checkout_removal
                        .as_ref()
                        .map(|data| Self::checkout_execution_revision(c, data, true))
                        .transpose()?;
                    group.require_owners(c)?;
                    for bound in &group.records {
                        let value = c.query_row(
                    "SELECT record_json FROM storage_artifacts WHERE artifact_id=$1 FOR UPDATE",
                    [&bound.artifact.artifact_id],
                    |r| r.get::<_, String>(0),
                )?;
                        let record: Record = parse(&value).map_err(DatabaseError::Domain)?;
                        require_unchanged(bound, &record).map_err(DatabaseError::Domain)?;
                    }
                    let now = self.now_ms();
                    let fresh =
                        Self::successor(group, revision, now).map_err(DatabaseError::Domain)?;
                    let value = json(&fresh).map_err(DatabaseError::Domain)?;
                    c.execute(
                        "INSERT INTO storage_plans(plan_id,plan_json,created_at_ms,actor)
                 VALUES($1,$2,$3,$4)",
                        crate::database::params![fresh.public.plan_id, value, now, job.actor],
                    )?;
                    let detail = serde_json::json!({
                        "job_id": job.job_id,
                        "prior_plan_id": group.public.plan_id,
                        "plan_id": fresh.public.plan_id,
                    });
                    change(
                        c,
                        None,
                        "cleanup_plan_refreshed",
                        &job.actor,
                        now,
                        &detail.to_string(),
                    )?;
                    current
                        .refreshed_plan_ids
                        .push(fresh.public.plan_id.clone());
                    c.execute(
                        "UPDATE storage_jobs SET job_json=$1 WHERE job_id=$2",
                        crate::database::params![
                            json(&current).map_err(DatabaseError::Domain)?,
                            job.job_id
                        ],
                    )?;
                    Ok(fresh)
                })
                .map_err(db_error)?;
        // Preserve the request's original id and fingerprint for the final
        // authorization check. Only this worker's comparison has a new deadline.
        group.public.expires_at_ms = fresh.public.expires_at_ms;
        if let (Some(data), Some(checked)) = (&mut group.checkout_removal, fresh.checkout_removal) {
            data.public.project_revision = checked.public.project_revision;
            data.targets = checked.targets;
        }
        Ok(())
    }
}

fn require_unchanged(bound: &Record, current: &Record) -> Result<(), ProtocolError> {
    let a = &bound.artifact;
    let b = &current.artifact;
    if b.protected {
        return Err(blocked("explicitly_protected"));
    }
    if bound.worktree_baseline != current.worktree_baseline {
        return Err(blocked("git_baseline_changed"));
    }
    if bound.configured_checkout != current.configured_checkout {
        return Err(blocked(if bound.configured_checkout.is_some() {
            "worktree_membership_changed"
        } else {
            "configured_checkout_revalidation_required"
        }));
    }
    if bound.activity_changed(current) {
        return Err(blocked("activity_changed"));
    }
    if a.artifact_id != b.artifact_id
        || a.revision != b.revision
        || b.removed_at_ms.is_some()
        || a.kind != b.kind
        || a.effect != b.effect
        || a.repository_id != b.repository_id
        || a.ownership != b.ownership
        || a.group_id != b.group_id
        || a.filesystem_id != b.filesystem_id
        || a.accounting_id != b.accounting_id
        || a.allocated_bytes != b.allocated_bytes
        || a.dependencies != b.dependencies
        || a.last_used_at_ms != b.last_used_at_ms
        || bound.fingerprint != current.fingerprint
        || bound.resource_key != current.resource_key
        || bound.locator != current.locator
        || bound.ancestor_keys != current.ancestor_keys
        || bound.discovered_effect != current.discovered_effect
        || bound.private_aliases != current.private_aliases
        || bound.owner_deployment != current.owner_deployment
        || bound.recovery_lineage != current.recovery_lineage
        || bound.recovery_verified != current.recovery_verified
        || bound.recovery_created_at_ms != current.recovery_created_at_ms
        || bound.retention_eligible != current.retention_eligible
        || bound.cargo_build != current.cargo_build
        || bound.ignored_review != current.ignored_review
        || bound.next_output_baseline != current.next_output_baseline
        || bound.disposal_approved != current.disposal_approved
        || bound.disposal_reason != current.disposal_reason
    {
        return Err(conflict("artifact_changed"));
    }
    Ok(())
}
