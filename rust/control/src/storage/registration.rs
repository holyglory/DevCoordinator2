//! Synchronous storage.register must finish inside the ordinary ten second
//! transport window. The same absolute deadline follows the blocking worker
//! through all probes, coordination waits, and the final transaction.
use super::{
    Caller, Record, StorageService, blocked, change, conflict, db_error, hash, invalid, json,
    locks, next_sequence, parse, text, unavailable,
};
use crate::database::{Connection, DatabaseError, OptionalExtension, params};
use devcoordinator2_api::{
    ErrorCode, ProtocolError,
    recovery::{Action, Class, Guidance, RecoveryOption},
    storage as api,
};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

const WORK: Duration = Duration::from_secs(7);
thread_local! { static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) }; }

#[derive(Clone, Copy)]
pub(crate) struct Deadline(Instant);

impl Deadline {
    pub(crate) fn new(age: Duration) -> Self {
        Self(Instant::now() + WORK.saturating_sub(age))
    }

    /// Waiting for one lock must never grant the next step a fresh budget.
    /// Also bound idle time while checking the no-follow directory identity.
    fn arm(
        self,
        c: &Connection,
        config: &crate::database::DatabaseConfig,
    ) -> Result<(), DatabaseError> {
        let left = self
            .0
            .checked_duration_since(Instant::now())
            .filter(|left| left.as_millis() > 0)
            .ok_or_else(|| unavailable("registration_deadline_exceeded"))?;
        c.execute_batch(&format!(
            "SET LOCAL statement_timeout={}; SET LOCAL lock_timeout={}; SET LOCAL idle_in_transaction_session_timeout={}",
            left.min(config.statement_timeout).as_millis().max(1),
            left.min(config.lock_timeout).as_millis().max(1),
            left.min(config.idle_transaction_timeout).as_millis().max(1)
        ))?;
        if Instant::now() >= self.0 {
            return Err(unavailable("registration_deadline_exceeded").into());
        }
        Ok(())
    }

    pub(crate) fn response_at(self) -> tokio::time::Instant {
        // Allow rollback, serialization and the bridge poll before transport timeout.
        (self.0 + Duration::from_secs(1)).into()
    }

    /// The daemon runs synchronous operations on reusable blocking workers.
    /// Restore the previous scope on return, refusal or panic. Direct service
    /// callers use the same guard and can never extend a transport deadline.
    pub(crate) fn run<T>(
        self,
        work: impl FnOnce() -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        struct Reset(Option<Instant>);
        impl Drop for Reset {
            fn drop(&mut self) {
                DEADLINE.set(self.0);
            }
        }
        let prior = DEADLINE.get();
        let _guard = Reset(prior);
        DEADLINE.set(Some(prior.map_or(self.0, |at| at.min(self.0))));
        check_time()?;
        work()
    }
}

pub(super) fn deadline() -> Option<Instant> {
    DEADLINE.get()
}

pub(super) fn remaining(max: Duration) -> Result<Duration, ProtocolError> {
    let Some(deadline) = deadline() else {
        return Ok(max);
    };
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .map(|left| left.min(max))
        .ok_or_else(|| unavailable("registration_deadline_exceeded"))
}

pub(super) fn check_time() -> Result<(), ProtocolError> {
    remaining(WORK).map(|_| ())
}

pub(crate) fn target(params: &serde_json::Value) -> Option<String> {
    params
        .get("artifact_id")
        .and_then(|id| id.as_str())
        .filter(|id| valid_id(id))
        .map(str::to_owned)
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("sa")
        .is_some_and(|tail| tail.len() == 24 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A missing transport reply cannot say whether a commit was accepted.
pub(crate) fn inspect(error: ProtocolError, id: Option<String>) -> ProtocolError {
    let mut guidance = Guidance::transient(
        "Check the current artifact, ownership, revision and protection reasons before deciding what remains to be done.",
        if matches!(
            error.code,
            ErrorCode::StorageUnavailable | ErrorCode::StorageConflict | ErrorCode::Busy
        ) {
            &error.message
        } else {
            "registration_outcome_unconfirmed"
        },
    );
    guidance.waitable = false;
    if error.code == ErrorCode::StorageConflict {
        guidance.class = Class::Conflict;
    }
    let caution = "Keep the original decision. Do not replay a registration or assume approval from a missing reply.";
    guidance.options.push(RecoveryOption {
        id: "inspect-registration".into(),
        action: Action::Inspect,
        operation: Some("storage.artifact.get".into()),
        effect: "Read this artifact without changing disposal authority.".into(),
        target: id.filter(|id| valid_id(id)),
        cost: None,
        risk: None,
        prerequisites: vec![caution.into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    error.with_recovery(guidance)
}

/// A digest over typed parameters gives omitted and null optional fields the
/// same meaning. Only this digest enters the disposal audit record.
fn request_digest(p: &api::Register) -> Result<String, ProtocolError> {
    let mut normalized = p.clone();
    if let Some(files) = &mut normalized.reviewed_ignored_files {
        for file in files.iter_mut() {
            file.sha256.make_ascii_lowercase();
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    let encoded = json(&normalized)?;
    if encoded.len() > devcoordinator2_api::MAX_REQUEST_BYTES {
        return Err(invalid("registration_request_too_large"));
    }
    Ok(hash(encoded.as_bytes()))
}

/// Compare the exact owner and root at both ends of native validation. Linked
/// checkouts can have another main repository or a separate enclosing owner.
/// Changes to unrelated repository timestamps must not invalidate a decision.
fn ownership(c: &Connection, r: &Record, p: &api::Register) -> Result<String, DatabaseError> {
    let owner = p
        .repository_id
        .as_ref()
        .or(r.artifact.repository_id.as_ref());
    let git = match &r.locator {
        super::Locator::Directory { git_root, .. } => {
            git_root.as_deref().and_then(|path| path.to_str())
        }
        _ => None,
    };
    let query = "WITH paths(path) AS (SELECT jsonb_array_elements_text($1::jsonb)),
         related AS (
             SELECT worktree_id,repository_id,worktree_path FROM worktrees w
             WHERE EXISTS(SELECT 1 FROM paths WHERE path=w.worktree_path
                 OR starts_with(path,w.worktree_path||'/') OR starts_with(w.worktree_path,path||'/'))
         ),
         selected(kind,deployment_id,number,path) AS (
             SELECT 'generation',g.deployment_id,g.number,g.path
             FROM generations g JOIN deployments d USING(deployment_id)
             WHERE g.number IN (d.current_generation,d.previous_generation)
             UNION ALL
             SELECT 'origin',o.deployment_id,o.number,o.path
             FROM generation_source_origins o JOIN deployments d USING(deployment_id)
             WHERE o.number IN (d.current_generation,d.previous_generation)
         )
         SELECT jsonb_build_array(
             (SELECT jsonb_agg(jsonb_build_array(repository_id,root_path,display_name,registered_by_uid,archived_at,merged_into_repository_id) ORDER BY repository_id)
              FROM repositories r WHERE r.repository_id=$2 OR r.root_path=$3 OR r.repository_id IN (SELECT repository_id FROM related)
              OR EXISTS(SELECT 1 FROM paths WHERE path=r.root_path OR starts_with(path,r.root_path||'/') OR starts_with(r.root_path,path||'/'))),
             (SELECT jsonb_agg(jsonb_build_array(worktree_id,repository_id,worktree_path) ORDER BY worktree_id) FROM related),
             (SELECT jsonb_build_array(revision,root_json) FROM storage_roots WHERE root_id=$4),
             (SELECT jsonb_agg(jsonb_build_array(deployment_id,worktree_id,source,spec_fingerprint,current_generation,previous_generation) ORDER BY deployment_id)
              FROM deployments WHERE worktree_id IN (SELECT worktree_id FROM related) OR deployment_id=$5),
             (SELECT jsonb_agg(jsonb_build_array(kind,deployment_id,number,path) ORDER BY deployment_id,number,kind,path)
              FROM selected s WHERE EXISTS(SELECT 1 FROM paths p WHERE p.path=s.path
                  OR starts_with(p.path,s.path||'/') OR starts_with(s.path,p.path||'/')))
         )::text";
    let facts = c.query_row(
        query,
        params![
            json(&r.related_paths())?,
            owner,
            git,
            r.artifact.group_id,
            r.owner_deployment
        ],
        |row| row.get::<_, String>(0),
    )?;
    Ok(hash(facts.as_bytes()))
}

fn locked_record(c: &Connection, bound: &Record) -> Result<Record, DatabaseError> {
    let (raw, revision) = c
        .query_row(
            "SELECT record_json,revision FROM storage_artifacts
         WHERE artifact_id=$1 AND removed_at_ms IS NULL FOR UPDATE",
            [&bound.artifact.artifact_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
        )
        .optional()?
        .ok_or_else(|| conflict("artifact_changed"))?;
    let current: Record = parse(&raw)?;
    if current.artifact.artifact_id != bound.artifact.artifact_id
        || current.artifact.revision != revision
        || current.resource_key != bound.resource_key
        || current.ancestor_keys != bound.ancestor_keys
    {
        return Err(conflict("artifact_changed").into());
    }
    Ok(current)
}

fn save_approval(
    c: &Connection,
    approved: &Record,
    bound: &Record,
    now: u64,
) -> Result<(), DatabaseError> {
    let count = c.execute(
        "UPDATE storage_artifacts SET revision=$1,record_json=$2,updated_at_ms=$3,repository_id=$4
         WHERE artifact_id=$5 AND revision=$6 AND COALESCE((record_json->>'update_sequence')::bigint,0)=$7",
        params![
            approved.artifact.revision,
            json(approved)?,
            now,
            approved.artifact.repository_id,
            bound.artifact.artifact_id,
            bound.artifact.revision,
            bound.update_sequence,
        ],
    )?;
    if count != 1 {
        return Err(conflict("artifact_changed").into());
    }
    Ok(())
}

fn prior_decision(
    c: &Connection,
    r: &Record,
    p: &api::Register,
    actor: &str,
    digest: &str,
    authority: &str,
) -> Result<bool, DatabaseError> {
    if p.expected_revision.checked_add(1) != Some(r.artifact.revision)
        || r.artifact.removed_at_ms.is_some()
        || !r.disposal_approved
        || r.artifact.ownership != "cleanup_owned"
        || r.artifact.effect != p.effect
        || r.disposal_reason.as_ref() != Some(&p.reason)
        || p.repository_id
            .as_ref()
            .is_some_and(|id| r.artifact.repository_id.as_ref() != Some(id))
    {
        return Ok(false);
    }
    Ok(c.query_row(
        "SELECT actor=$2 AND change_json=$3::jsonb FROM storage_changes
         WHERE artifact_id=$1 AND kind='disposal' ORDER BY sequence DESC LIMIT 1",
        params![
            r.artifact.artifact_id,
            actor,
            receipt(r, digest, authority)?
        ],
        |row| row.get::<_, bool>(0),
    )
    .optional()?
    .unwrap_or(false))
}

fn receipt(r: &Record, digest: &str, authority: &str) -> Result<String, ProtocolError> {
    json(&serde_json::json!({
        "request_sha256": digest,
        "ownership_sha256": authority,
        "revision": r.artifact.revision,
        "update_sequence": r.update_sequence,
    }))
}

impl StorageService {
    pub fn register(
        &self,
        p: api::Register,
        caller: &Caller,
    ) -> Result<api::Artifact, ProtocolError> {
        Deadline::new(Duration::ZERO)
            .run(|| self.register_exact(&p, &caller.actor()))
            .map_err(|error| {
                if matches!(
                    error.code,
                    ErrorCode::StorageUnavailable | ErrorCode::StorageConflict | ErrorCode::Busy
                ) {
                    inspect(error, Some(p.artifact_id))
                } else {
                    error
                }
            })
    }

    fn register_exact(
        &self,
        p: &api::Register,
        actor: &str,
    ) -> Result<api::Artifact, ProtocolError> {
        text(&p.reason, 2000)?;
        let digest = request_digest(p)?;
        let bound = self.record(&p.artifact_id)?;
        if bound.artifact.artifact_id != p.artifact_id
            || p.expected_revision >= i64::MAX as u64
            || ![p.expected_revision, p.expected_revision + 1].contains(&bound.artifact.revision)
        {
            return Err(conflict("artifact_changed"));
        }
        check_time()?;
        let proposal = if p.expected_revision == bound.artifact.revision {
            let authority = self
                .database
                .read(|c| ownership(c, &bound, p))
                .map_err(db_error)?;
            check_time()?;
            Some((self.validate_registration(bound.clone(), p)?, authority))
        } else {
            // A lost successful reply can only be read back under the same
            // resource and row locks. It cannot authorize another write.
            None
        };
        check_time()?;
        let deadline = Deadline(DEADLINE.get().expect("registration deadline"));
        let (artifact, changed) = self
            .database
            .transaction(|tx| {
                let arm = || deadline.arm(tx, self.database.persistence().config());
                arm()?;
                locks::ensure_tree_editable(tx, &bound.resource_key, &bound.ancestor_keys, None)?;
                arm()?;
                let current = locked_record(tx, &bound)?;
                let changed = current.artifact.revision == p.expected_revision;
                let authority = if changed {
                    let Some((mut approved, original)) = proposal else {
                        return Err(conflict("artifact_changed").into());
                    };
                    // A scan may change observation order without changing the
                    // public revision. Never replace that newer proof.
                    if json(&current)? != json(&bound)? {
                        return Err(conflict("artifact_changed").into());
                    }
                    arm()?;
                    approved.update_sequence = next_sequence(tx)?;
                    approved.artifact.revision = p.expected_revision + 1;
                    arm()?;
                    save_approval(tx, &approved, &bound, self.now_ms())?;
                    arm()?;
                    let audit = receipt(&approved, &digest, &original)?;
                    change(
                        tx,
                        Some(&p.artifact_id),
                        "disposal",
                        actor,
                        self.now_ms(),
                        &audit,
                    )?;
                    // PostgreSQL may run deferred triggers during COMMIT, after
                    // statement_timeout can cancel them. Drain those checks now,
                    // while this transaction can still refuse and roll back.
                    arm()?;
                    tx.execute_batch("SET CONSTRAINTS ALL IMMEDIATE")?;
                    original
                } else {
                    let authority = ownership(tx, &current, p)?;
                    if !prior_decision(tx, &current, p, actor, &digest, &authority)? {
                        return Err(conflict("artifact_changed").into());
                    }
                    authority
                };
                // Project before commit. A lease or pin on any related identity
                // rolls back the provisional write and its audit row together.
                arm()?;
                let now = self.now_ms();
                let row = Self::artifact_row(tx, &p.artifact_id, now)?;
                if changed && row.active_lease {
                    return Err(blocked("active_lease").into());
                }
                if changed && row.shared_protection {
                    return Err(blocked("protected_shared_data").into());
                }
                let scope = api::Scope {
                    repository_id: row.record.artifact.repository_id.clone(),
                };
                let artifact = self.project_with_policy(row, now, Self::policy_in(tx, scope)?)?;

                // Ownership may have changed while waiting for the inventory
                // revision, receipt or projection. Check after those waits.
                arm()?;
                if let super::Locator::Directory {
                    path,
                    device,
                    inode,
                    ..
                } = &current.locator
                    && !super::fs::identity(path)
                        .is_ok_and(|identity| identity == (*device, *inode))
                {
                    return Err(conflict("artifact_changed").into());
                }
                if ownership(tx, &current, p)? != authority {
                    return Err(conflict("artifact_changed").into());
                }
                if changed
                    && current
                        .contains_retained_data(&crate::deployment_state::retained::paths(tx)?)
                {
                    return Err(blocked("retained_process_data").into());
                }
                arm()?;
                Ok((artifact, changed))
            })
            .map_err(db_error)?;
        if changed {
            self.request_discovery();
        }
        Ok(artifact)
    }

    fn validate_registration(
        &self,
        mut r: Record,
        p: &api::Register,
    ) -> Result<Record, ProtocolError> {
        if r.artifact.removed_at_ms.is_some() {
            return Err(blocked("already_removed"));
        }
        if r.cargo_build.is_some() {
            return Err(blocked("build_already_managed"));
        }
        if p.effect == api::Effect::Unknown {
            return Err(invalid("disposal_effect_required"));
        }
        if r.next_output_baseline.is_some()
            && (p.effect != api::Effect::Rebuildable
                || p.repository_id.is_none()
                || p.repository_id != r.artifact.repository_id)
        {
            return Err(blocked("next_build_inputs_unverified"));
        }
        let bounded_worktree = r.artifact.kind == api::Kind::Worktree
            && (r.artifact.ownership == "recognized"
                || (r.artifact.ownership == "cleanup_owned"
                    && r.disposal_approved
                    && r.artifact.effect == api::Effect::SourceWorktree))
            && r.discovered_effect == api::Effect::SourceWorktree
            && p.effect == api::Effect::SourceWorktree
            && p.repository_id.is_some()
            && r.artifact.repository_id == p.repository_id;
        if p.reviewed_ignored_files.is_some() && !bounded_worktree {
            return Err(blocked("ignored_review_requires_recognized_worktree"));
        }
        if bounded_worktree {
            // This fast path can approve ignored files without a native scan.
            if r.contains_retained_data(
                &self
                    .database
                    .read(|c| crate::deployment_state::retained::paths(c))
                    .map_err(db_error)?,
            ) {
                return Err(blocked("retained_process_data"));
            }
            let repository_id = p
                .repository_id
                .as_deref()
                .expect("bounded worktree registration has a repository");
            let (repository_name, ignored_review) = self.backend.validate_disposal_intent(
                &r,
                repository_id,
                self.now_ms(),
                p.reviewed_ignored_files.as_deref(),
            )?;
            r.artifact.repository_name = Some(repository_name);
            if p.reviewed_ignored_files.is_some() {
                r.ignored_review = ignored_review;
                r.artifact.verified_at_ms = None;
                if !r
                    .blockers
                    .iter()
                    .any(|blocker| blocker == "ignored_review_pending")
                {
                    r.blockers.push("ignored_review_pending".into());
                }
            }
        } else {
            let context = self.context_for_artifact(&r, p.repository_id.as_deref())?;
            check_time()?;
            self.backend.validate(&r, &context, &[])?;
            if let Some(repo) = p.repository_id.clone() {
                let owner = context
                    .repositories
                    .iter()
                    .find(|x| x.id == repo)
                    .ok_or_else(|| invalid("repository_not_registered"))?;
                if r.artifact
                    .repository_id
                    .as_ref()
                    .is_some_and(|id| id != &repo)
                {
                    return Err(blocked("ownership_conflict"));
                }
                r.artifact.repository_id = Some(repo);
                r.artifact.repository_name = Some(owner.name.clone());
            }
        }
        r.disposal_approved = true;
        r.disposal_reason = Some(p.reason.clone());
        r.artifact.effect = p.effect;
        r.artifact.ownership = "cleanup_owned".into();
        r.blockers
            .retain(|s| s != "ownership_unknown" && s != "disposal_not_authorized");
        Ok(r)
    }
}
