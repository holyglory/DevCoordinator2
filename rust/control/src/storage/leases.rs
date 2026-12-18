//! A lease changes its selection and the last use of every affected artifact
//! in one transaction. Resource locks must precede the final artifact reads.
use super::{
    MAX_SELECTION, Record, StorageService, change, conflict, db_error, invalid, json, locks,
    next_sequence, not_found, parse,
};
use crate::{
    access::Caller,
    database::{Connection, DatabaseError, OptionalExtension, Transaction, params},
};
use devcoordinator2_api::{ProtocolError, storage as api};
use std::collections::{BTreeMap, BTreeSet};

impl StorageService {
    pub fn lease(&self, p: api::LeaseSet, caller: &Caller) -> Result<api::Lease, ProtocolError> {
        if p.artifact_ids.is_empty()
            || p.artifact_ids.len() > MAX_SELECTION
            || !(1..=86_400).contains(&p.duration_seconds)
        {
            return Err(invalid("invalid_lease"));
        }
        let id = p.lease_id.unwrap_or(super::new_id("sl")?);
        self.change_lease(id, Some((p.artifact_ids, p.duration_seconds)), caller)
    }

    pub fn release_lease(
        &self,
        p: api::LeaseRelease,
        caller: &Caller,
    ) -> Result<api::Lease, ProtocolError> {
        self.change_lease(p.lease_id, None, caller)
    }

    fn change_lease(
        &self,
        id: String,
        set: Option<(Vec<String>, u64)>,
        caller: &Caller,
    ) -> Result<api::Lease, ProtocolError> {
        let actor = caller.actor();
        let releasing = set.is_none();
        let lease =
            self.database
                .transaction(|c| {
                    let previous = lock_lease(c, &id)?;
                    let prior = previous.as_ref().map(|(lease, _)| lease);
                    let now = self.now_ms();
                    let mut lease = match set {
                        Some((artifact_ids, seconds)) => api::Lease {
                            lease_id: id,
                            artifact_ids,
                            expires_at_ms: now.saturating_add(seconds * 1000),
                        },
                        None => {
                            let mut lease = prior.cloned().ok_or_else(|| {
                                DatabaseError::Domain(not_found("lease_not_found"))
                            })?;
                            lease.expires_at_ms = lease.expires_at_ms.min(now);
                            lease
                        }
                    };
                    // Admit against the earliest possible expiry. Waiting for
                    // records must never justify weakening an active protection.
                    remember_use(c, prior, (!releasing).then_some(&lease), now)?;
                    if !releasing {
                        if prior.is_some() {
                            // Build updates take artifact rows before the lease row.
                            // Match their order and start the duration after both waits.
                            c.query_row(
                                "SELECT 1 FROM storage_leases WHERE lease_id=$1 FOR UPDATE",
                                [&lease.lease_id],
                                |r| r.get::<_, i32>(0),
                            )
                            .optional()?
                            .ok_or_else(|| DatabaseError::Domain(conflict("lease_changed")))?;
                        }
                        let elapsed = self.now_ms().checked_sub(now).ok_or_else(|| {
                            DatabaseError::Domain(conflict("lease_clock_changed"))
                        })?;
                        lease.expires_at_ms = lease.expires_at_ms.saturating_add(elapsed);
                    }
                    // Automatic build leases also use this table. Never replace a
                    // different value committed while acquiring the resource keys.
                    let written = c.execute(
                        "INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms)
                 VALUES($1,$2,$3,$4) ON CONFLICT(lease_id) DO UPDATE SET
                    lease_json=excluded.lease_json,expires_at_ms=excluded.expires_at_ms
                 WHERE storage_leases.lease_json=$5::jsonb",
                        params![
                            lease.lease_id,
                            actor,
                            json(&lease).map_err(DatabaseError::Domain)?,
                            lease.expires_at_ms,
                            previous.map(|(_, raw)| raw)
                        ],
                    )?;
                    if written != 1 {
                        return Err(conflict("lease_changed").into());
                    }
                    if releasing {
                        change(c, None, "lease_released", &actor, now, "{}")?;
                    } else if self.now_ms() >= lease.expires_at_ms {
                        return Err(conflict("lease_expired").into());
                    }
                    Ok(lease)
                })
                .map_err(db_error)?;
        self.wake.notify_one();
        // A slow commit may itself outlast a very short grant.
        if !releasing && self.now_ms() >= lease.expires_at_ms {
            return Err(conflict("lease_expired"));
        }
        Ok(lease)
    }
}

// Serialize replacements and releases, including two writers creating
// the same caller-supplied ID before a row exists.
fn lock_lease(c: &Connection, id: &str) -> Result<Option<(api::Lease, String)>, DatabaseError> {
    c.query_row(
        "SELECT 1 FROM pg_advisory_xact_lock(hashtextextended($1,0))",
        [format!("devcoordinator2.storage-lease:{id}")],
        |r| r.get::<_, i32>(0),
    )?;
    let Some((raw, expiry)) = c
        .query_row(
            "SELECT lease_json::text,expires_at_ms FROM storage_leases WHERE lease_id=$1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let prior = parse::<api::Lease>(&raw).map_err(DatabaseError::Domain)?;
    if prior.lease_id != id
        || prior.artifact_ids.len() > MAX_SELECTION
        || prior.expires_at_ms != expiry
    {
        return Err(conflict("lease_changed").into());
    }
    Ok(Some((prior, raw)))
}

fn remember_use(
    c: &Transaction<'_>,
    old: Option<&api::Lease>,
    requested: Option<&api::Lease>,
    now: u64,
) -> Result<(), DatabaseError> {
    let selected: BTreeSet<_> = requested
        .into_iter()
        .flat_map(|lease| &lease.artifact_ids)
        .collect();
    let protects_only = requested.is_some_and(|new| {
        old.is_none_or(|previous| {
            previous.expires_at_ms <= now
                || (new.expires_at_ms >= previous.expires_at_ms
                    && previous.artifact_ids.iter().all(|id| selected.contains(id)))
        })
    });
    let ids = selected
        .iter()
        .copied()
        .chain(old.into_iter().flat_map(|lease| &lease.artifact_ids))
        .collect::<BTreeSet<_>>();
    let ids = json(&ids).map_err(DatabaseError::Domain)?;
    // First read only the claim scope. Do not retain an editable record
    // across a wait on the current reader, a concurrent pin or a cleanup.
    let mut scope = BTreeMap::new();
    for row in c
        .prepare(
            "SELECT artifact_id,projection_resource_key,projection_ancestors,removed_at_ms
             FROM storage_artifacts WHERE artifact_id IN (SELECT jsonb_array_elements_text($1::jsonb))",
        )?
        .query_map([&ids], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<u64>>(3)?,
            ))
        })?
    {
        let (id, resource, parents, removed) = row?;
        if removed.is_some() {
            if selected.contains(&id) {
                return Err(conflict("artifact_changed").into());
            }
            continue;
        }
        scope.insert(
            id,
            (
                resource,
                parse::<Vec<String>>(&parents).map_err(DatabaseError::Domain)?,
            ),
        );
    }
    if selected.iter().any(|id| !scope.contains_key(*id)) {
        return Err(not_found("artifact_not_found").into());
    }
    let mut keys = BTreeMap::new();
    for (resource, parents) in scope.values() {
        keys.insert(resource.as_str(), true);
        for parent in parents {
            keys.entry(parent.as_str()).or_insert(false);
        }
    }
    locks::guard_lease(c, &keys, protects_only)?;
    // Match the acquisition order of cleanup. Reread the latest row under
    // its database lock so a concurrent protection cannot be overwritten.
    for (id, (key, parents)) in scope {
        let (raw, revision) = c
            .query_row(
                "SELECT record_json,revision FROM storage_artifacts
                 WHERE artifact_id=$1 AND removed_at_ms IS NULL FOR UPDATE",
                [&id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
            )
            .optional()?
            .ok_or_else(|| DatabaseError::Domain(conflict("artifact_changed")))?;
        let mut current: Record = parse(&raw).map_err(DatabaseError::Domain)?;
        if current.artifact.artifact_id != id
            || current.artifact.revision != revision
            || current.artifact.removed_at_ms.is_some()
            || current.resource_key != key
            || current.ancestor_keys != parents
        {
            return Err(conflict("artifact_changed").into());
        }
        let used_at = if selected.contains(&id) {
            now
        } else {
            old.map_or(now, |lease| lease.expires_at_ms.min(now))
        };
        if current
            .artifact
            .last_used_at_ms
            .is_some_and(|t| t >= used_at)
        {
            continue;
        }
        current.artifact.last_used_at_ms = Some(used_at);
        current.artifact.revision += 1;
        current.update_sequence = next_sequence(c)?;
        c.execute(
            "UPDATE storage_artifacts SET revision=$1,record_json=$2,updated_at_ms=$3 WHERE artifact_id=$4",
            params![
                current.artifact.revision,
                json(&current).map_err(DatabaseError::Domain)?,
                now,
                id
            ],
        )?;
    }
    Ok(())
}

// The final native observation may have finished immediately before the
// lease arrived. Recheck under the resource guards, including a different
// artifact ID for the same inode, a leased parent or a leased descendant.
pub(super) fn active(c: &Connection, record: &Record, now: u64) -> Result<bool, DatabaseError> {
    let parents = json(&record.ancestor_keys).map_err(DatabaseError::Domain)?;
    Ok(c.query_row("WITH owned(artifact_id) AS (
        SELECT $1::text
        UNION SELECT artifact_id FROM storage_artifacts WHERE removed_at_ms IS NULL AND projection_resource_key=$2
        UNION SELECT artifact_id FROM storage_artifacts WHERE removed_at_ms IS NULL AND projection_ancestors @> jsonb_build_array($2)
        UNION SELECT artifact_id FROM storage_artifacts WHERE removed_at_ms IS NULL AND projection_resource_key IN (SELECT jsonb_array_elements_text($3::jsonb))
    ) SELECT EXISTS(SELECT 1 FROM owned JOIN dc2_storage_lease_artifacts l USING(artifact_id) WHERE l.expires_at_ms>$4)",
        params![record.artifact.artifact_id,record.resource_key,parents,now],|r|r.get(0))?)
}
