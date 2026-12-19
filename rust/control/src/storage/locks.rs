use super::{
    StorageService, db_error, fs,
    model::{Locator, Record},
};
use crate::database::{Connection, Database, DatabaseError, OptionalExtension, params};
use devcoordinator2_api::{ErrorCode, ProtocolError};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct ResourceGuard {
    database: Database,
    job: Option<String>,
}

impl ResourceGuard {
    /// Keep a crashed job's unresolved claim durable across another stop.
    /// Startup reacquires it for the same job. Terminal writes also clear it.
    pub(super) fn retain_for_recovery(mut self) {
        self.job = None;
    }
}
impl Drop for ResourceGuard {
    fn drop(&mut self) {
        let Some(job) = self.job.take() else {
            return;
        };
        let _ = self.database.call(move |c| {
            c.execute("DELETE FROM storage_resource_locks WHERE job_id=$1", [job])?;
            Ok(())
        });
    }
}

fn acquire(c: &Connection, key: &str) -> Result<(), DatabaseError> {
    c.query_row(
        "SELECT 1 FROM pg_advisory_xact_lock(hashtextextended($1,0))",
        [format!("devcoordinator2.storage-resource:{key}")],
        |r| r.get::<_, i32>(0),
    )?;
    Ok(())
}

impl StorageService {
    pub(super) fn lock_resources(
        &self,
        job: &str,
        records: &[Record],
    ) -> Result<ResourceGuard, ProtocolError> {
        let mut claims = BTreeMap::<String, bool>::new();
        for record in records {
            claims.insert(record.resource_key.clone(), true);
            if let Some(lineage) = &record.recovery_lineage {
                claims.insert(format!("backup-lineage:{lineage}"), true);
            }
            if matches!(record.locator, Locator::Mount { .. }) {
                claims.insert("host-mount-configuration".into(), true);
            }
            for ancestor in &record.ancestor_keys {
                claims.entry(ancestor.clone()).or_insert(false);
            }
            // Shared ancestor claims allow sibling cleanup while preventing a
            // parent tree and one of its descendants from being removed together
            // by independent jobs. Inode keys also coordinate bind aliases.
            for alias in &record.private_aliases {
                let mut path = alias.parent();
                while let Some(parent) = path {
                    if let Ok((device, inode)) = fs::identity(parent) {
                        claims
                            .entry(format!("fs:{device}:{inode}"))
                            .or_insert(false);
                    }
                    path = parent.parent();
                }
            }
        }
        let id = job.to_owned();
        self.database.transaction(move|c|{
            for (key,exclusive) in &claims {
                acquire(c,key)?;
                let conflict=c.query_row("SELECT EXISTS(SELECT 1 FROM storage_resource_locks WHERE resource_key=$1 AND job_id<>$2 AND (exclusive=1 OR $3=1))",crate::database::params![key,id,*exclusive],|r|r.get::<_,bool>(0))?;
                if conflict{return Err(DatabaseError::Domain(ProtocolError::new(ErrorCode::Busy,"artifact_cleanup_in_progress")));}
            }
            for (key,exclusive) in claims {c.execute("INSERT INTO storage_resource_locks VALUES($1,$2,$3) ON CONFLICT(resource_key,job_id) DO UPDATE SET exclusive=excluded.exclusive",crate::database::params![key,id,exclusive])?;}
            Ok(())
        }).map_err(db_error)?;
        Ok(ResourceGuard {
            database: self.database.clone(),
            job: Some(job.into()),
        })
    }
}

pub(super) fn ensure_tree_editable(
    c: &crate::database::Connection,
    resource: &str,
    ancestors: &[String],
    job: Option<&str>,
) -> Result<(), DatabaseError> {
    for key in std::iter::once(resource)
        .chain(ancestors.iter().map(String::as_str))
        .collect::<BTreeSet<_>>()
    {
        acquire(c, key)?;
    }
    ensure_editable(c, resource, job)?;
    for ancestor in ancestors {
        let busy=c.query_row("SELECT EXISTS(SELECT 1 FROM storage_resource_locks WHERE resource_key=$1 AND exclusive=1 AND ($2::text IS NULL OR job_id<>$2))",crate::database::params![ancestor,job],|r|r.get::<_,bool>(0))?;
        if busy {
            return Err(DatabaseError::Domain(ProtocolError::new(
                ErrorCode::Busy,
                "artifact_cleanup_in_progress",
            )));
        }
    }
    Ok(())
}

pub(super) fn ensure_editable(
    c: &crate::database::Connection,
    resource: &str,
    job: Option<&str>,
) -> Result<(), DatabaseError> {
    acquire(c, resource)?;
    let busy=c.query_row("SELECT EXISTS(SELECT 1 FROM storage_resource_locks WHERE resource_key=$1 AND ($2::text IS NULL OR job_id<>$2))",crate::database::params![resource,job],|r|r.get::<_,bool>(0))?;
    if busy {
        return Err(DatabaseError::Domain(ProtocolError::new(
            ErrorCode::Busy,
            "artifact_cleanup_in_progress",
        )));
    }
    Ok(())
}

enum Change {
    Build,
    Protect,
    Lease,
}

// Like ensure_tree_editable, block every claim on the target and exclusive
// claims on its ancestors. Build changes never qualify for the read exception.
pub(super) fn guard_build(
    c: &Connection,
    resource: &str,
    ancestors: &[String],
) -> Result<(), DatabaseError> {
    let mut keys = BTreeMap::new();
    keys.insert(resource, true);
    for parent in ancestors {
        keys.entry(parent.as_str()).or_insert(false);
    }
    guard_change(c, &keys, Change::Build)
}

/// Lease changes serialize with the same tree claims as cleanup. Only a
/// protection that leaves all active coverage intact can cross a reader.
/// A claim on an ancestor shared by independent siblings is not a conflict.
pub(super) fn guard_lease(
    c: &Connection,
    keys: &BTreeMap<&str, bool>,
    protects_only: bool,
) -> Result<(), DatabaseError> {
    guard_change(
        c,
        keys,
        if protects_only {
            Change::Protect
        } else {
            Change::Lease
        },
    )
}

fn guard_change(
    c: &Connection,
    keys: &BTreeMap<&str, bool>,
    change: Change,
) -> Result<(), DatabaseError> {
    for key in keys.keys() {
        acquire(c, key)?;
    }
    let conflict = c.query_row(
        "WITH claims AS (
            SELECT l.job_id,j.kind,j.state,
                COALESCE(j.job_json->>'job_id'=l.job_id AND j.job_json->>'kind'=j.kind
                    AND j.job_json->>'state'=j.state AND j.state IN ('queued','running','cancelling'),false) live,
                COALESCE(j.kind='revalidate'
                    AND j.request_json#>>'{input,artifact_id}'=j.request_json#>>'{bound,artifact,artifact_id}'
                    AND ((l.exclusive=1 AND j.request_json#>>'{bound,resource_key}'=l.resource_key)
                       OR (l.exclusive=0 AND j.request_json#>'{bound,ancestor_keys}' @> jsonb_build_array(l.resource_key)))
                    AND NOT EXISTS(SELECT 1 FROM storage_item_intents i WHERE i.job_id=l.job_id),false) reader
            FROM jsonb_each($1::jsonb) k
            JOIN storage_resource_locks l ON l.resource_key=k.key
            LEFT JOIN storage_jobs j USING(job_id)
            WHERE l.exclusive=1 OR k.value='true'::jsonb
        )
        SELECT CASE WHEN live THEN job_id END,
               CASE WHEN live THEN kind END,CASE WHEN live THEN state END
        FROM claims WHERE NOT ($2::boolean AND live AND reader)
        ORDER BY reader,job_id LIMIT 1",
        params![super::json(keys).map_err(DatabaseError::Domain)?, matches!(change, Change::Protect)],
        |r| Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
        )),
    ).optional()?;
    if let Some((id, kind, state)) = conflict {
        return Err(DatabaseError::Domain(claim_conflict(
            change,
            id,
            kind.as_deref(),
            state,
        )));
    }
    Ok(())
}

fn claim_conflict(
    change: Change,
    job: Option<String>,
    kind: Option<&str>,
    state: Option<String>,
) -> ProtocolError {
    use devcoordinator2_api::{
        OperationId,
        recovery::{Action, Class, Guidance, RecoveryOption},
    };
    let reason = match kind {
        Some("cleanup") => "artifact_cleanup_in_progress",
        Some("revalidate") => "artifact_revalidation_in_progress",
        _ => "artifact_storage_claimed",
    };
    // Build, lease operations and storage.job.status require server admin.
    // Return only the public status subject, never a resource key or path.
    let mut guidance = Guidance::transient(reason, "storage_claim");
    guidance.state = state;
    let prerequisite = if matches!(change, Change::Build) {
        guidance.retryable = job.is_some();
        "No build change was applied. After the claim ends, verify the target and its ownership before retrying the same action."
    } else {
        "No lease changes were applied. Check the original selection with storage.artifact.get before requesting protection again. Never use a removed or replaced target."
    };
    let (action, operation, effect) = if job.is_some() {
        (
            Action::Wait,
            OperationId::StorageJobStatus,
            "Follow the named job to a terminal state. Leave cleanup and all current protections intact.",
        )
    } else {
        guidance.waitable = false;
        guidance.class = Class::Conflict;
        (
            Action::Inspect,
            OperationId::StorageArtifactGet,
            "The resource claim has no confirmed active job. Inspect the selected artifacts and resolve the claim with the storage administrator.",
        )
    };
    guidance.options.push(RecoveryOption {
        id: "inspect-storage-claim".into(),
        action,
        operation: Some(operation.name().into()),
        effect: effect.into(),
        target: job,
        cost: None,
        risk: None,
        prerequisites: vec![prerequisite.into()],
        independent_work_safe: true,
        user_action_required: false,
    });
    ProtocolError::new(ErrorCode::Busy, reason).with_recovery(guidance)
}
