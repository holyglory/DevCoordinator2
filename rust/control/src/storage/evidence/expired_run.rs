//! Authority proof and exact observation reconciliation for a run removed by retention.
use super::*;
use crate::database::{Connection, DatabaseError};
use devcoordinator2_api::storage::{ItemReceipt, Job, JobState};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::path::{Path, PathBuf};

const MAX_BYTES: i64 = 256 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub repository_id: String,
    pub worktree_id: String,
    pub original_root: PathBuf,
    pub run_id: String,
    pub job_id: String,
    pub completed_at_ms: u64,
    // Include row generations as well as content: deleting/reinserting a
    // same-looking authority row must invalidate an already prepared receipt.
    pub(crate) authority_sha256: String,
}

fn invalid() -> DatabaseError {
    DatabaseError::Domain(unavailable("terminal_run_retention_receipt_unverified"))
}

pub(crate) fn capture(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    original_root: &Path,
    run_id: &str,
) -> Result<Proof, DatabaseError> {
    inspect(
        connection,
        repository_id,
        worktree_id,
        original_root,
        run_id,
        None,
    )
}

/// Reconcile only an existing removal job and its original artifact identities.
/// No files, jobs, item receipts, or project history are created or removed.
pub(crate) fn reconcile(
    transaction: &crate::database::Transaction<'_>,
    repository_id: &str,
    worktree_id: &str,
    original_root: &Path,
    run_id: &str,
) -> Result<Proof, DatabaseError> {
    let mut repairs = Vec::new();
    let proof = inspect(
        transaction,
        repository_id,
        worktree_id,
        original_root,
        run_id,
        Some(&mut repairs),
    )?;
    if repairs.is_empty() {
        return Ok(proof);
    }
    let raw = original_root
        .join(".devcoordinator/test/logs/runs")
        .join(run_id);
    let absent = || -> Result<(), DatabaseError> {
        if Path::new(run_id).file_name().and_then(|v| v.to_str()) != Some(run_id)
            || !super::super::fs::absent(&raw).map_err(DatabaseError::Domain)?
        {
            return Err(invalid());
        }
        Ok(())
    };
    absent()?;
    if super::run_is_protected_on(transaction, original_root, run_id)? {
        return Err(invalid());
    }
    for (rowid, mut record) in repairs {
        let revision = record.artifact.revision;
        record.artifact.revision += 1;
        record.update_sequence = super::super::next_sequence(transaction)?;
        record.artifact.removed_at_ms = Some(proof.completed_at_ms);
        record.artifact.automatic_eligible = false;
        record.artifact.deletable = false;
        let count = transaction.execute(
            "UPDATE storage_artifacts SET removed_at_ms=$1, revision=$2, record_json=$3, updated_at_ms=GREATEST(updated_at_ms,$1) WHERE rowid=$4 AND artifact_id=$5 AND revision=$6 AND removed_at_ms IS NULL",
            (proof.completed_at_ms,record.artifact.revision,super::super::json(&record).map_err(DatabaseError::Domain)?,rowid,&record.artifact.artifact_id,revision),
        )?;
        if count != 1 {
            return Err(invalid());
        }
    }
    let result = capture(
        transaction,
        repository_id,
        worktree_id,
        original_root,
        run_id,
    )?;
    absent()?;
    Ok(result)
}

fn inspect(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    original_root: &Path,
    run_id: &str,
    mut repairs: Option<&mut Vec<(i64, Record)>>,
) -> Result<Proof, DatabaseError> {
    let path = original_root.to_str().ok_or_else(invalid)?;
    let registered: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_id=$1 AND repository_id=$2 AND worktree_path=$3)",
        (worktree_id, repository_id, path), |r|r.get(0),
    )?;
    if !registered || !original_root.is_absolute() || run_id.is_empty() {
        return Err(invalid());
    }
    let job_id =
        super::super::stable_id("sj", format!("log-retention\0{path}\0{run_id}").as_bytes());
    let row=connection.query_row(
        "SELECT rowid,kind,state,idempotency_key,request_sha256,actor,caller_uid,created_at_ms,CASE WHEN octet_length(job_json::text)<=$2 THEN job_json::text ELSE NULL END,request_json::text FROM storage_jobs WHERE job_id=$1 AND octet_length(request_json::text)<=4096",
        (&job_id,MAX_BYTES),|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,i64>(6)?,r.get::<_,u64>(7)?,r.get::<_,Option<String>>(8)?,r.get::<_,String>(9)?)),
    ).optional()?.ok_or_else(invalid)?;
    if row.1 != "retention"
        || row.2 != "completed"
        || row.3 != job_id
        || row.4 != super::super::hash(job_id.as_bytes())
        || row.5 != "retention"
        || row.6 != 0
        || row.9 != "{}"
    {
        return Err(invalid());
    }
    let encoded = row.8.as_ref().ok_or_else(invalid)?;
    let job: Job = serde_json::from_str(encoded).map_err(|_| invalid())?;
    let completed = job.completed_at_ms.ok_or_else(invalid)?;
    if job.job_id != job_id
        || job.kind != "retention"
        || !matches!(job.state, JobState::Completed)
        || job.actor != "retention"
        || job.created_at_ms != row.7
        || completed < row.7
        || job.error_code.is_some()
        || job.plan_id.is_some()
        || job.receipts.is_empty()
        || job.receipts.len() > 64
    {
        return Err(invalid());
    }
    let mut hash = sha2::Sha256::new();
    hash.update(super::super::json(&row).map_err(DatabaseError::Domain)?);
    let items=connection.prepare("SELECT rowid,artifact_id,step,CASE WHEN octet_length(receipt_json::text)<=8192 THEN receipt_json::text ELSE NULL END FROM storage_item_receipts WHERE job_id=$1 ORDER BY step,artifact_id LIMIT 65")?.query_map([&job_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,u64>(2)?,r.get::<_,Option<String>>(3)?)))?.collect::<Result<Vec<_>,_>>()?;
    if items.len() != job.receipts.len() {
        return Err(invalid());
    }
    let fallback = Locator::Evidence {
        worktree: original_root.to_owned(),
        run_id: run_id.to_owned(),
        leaf: "run".into(),
    };
    let fallback_id = super::super::stable_id(
        "sa",
        super::super::json(&fallback)
            .map_err(DatabaseError::Domain)?
            .as_bytes(),
    );
    for (index, (item, expected)) in items.iter().zip(&job.receipts).enumerate() {
        let receipt: ItemReceipt =
            serde_json::from_str(item.3.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let removed = receipt.removed_at_ms.ok_or_else(invalid)?;
        if item.1 != expected.artifact_id
            || item.2 != index as u64
            || receipt.artifact_id != item.1
            || receipt.status != "removed"
            || receipt.code.is_some()
            || removed != completed
            || serde_json::to_value(&receipt).map_err(|_| invalid())?
                != serde_json::to_value(expected).map_err(|_| invalid())?
        {
            return Err(invalid());
        }
        hash.update(super::super::json(item).map_err(DatabaseError::Domain)?);
        let record=connection.query_row("SELECT rowid,repository_id,kind,revision,removed_at_ms,CASE WHEN octet_length(record_json::text)<=$2 THEN record_json::text ELSE NULL END FROM storage_artifacts WHERE artifact_id=$1",(&item.1,MAX_BYTES),|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,u64>(3)?,r.get::<_,Option<u64>>(4)?,r.get::<_,Option<String>>(5)?))).optional()?;
        if let Some(record) = record {
            let stored: Record = serde_json::from_str(record.5.as_deref().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            if record.1.as_deref() != Some(repository_id)
                || record.2 != "evidence"
                || record.3 != stored.artifact.revision
                || stored.artifact.artifact_id != item.1
                || stored.artifact.repository_id.as_deref() != Some(repository_id)
                || !matches!(&stored.locator,Locator::Evidence{worktree,run_id:record_run,..} if worktree==original_root&&record_run==run_id)
            {
                return Err(invalid());
            }
            if record.4 != Some(removed) || stored.artifact.removed_at_ms != Some(removed) {
                let Some(repairs) = repairs.as_deref_mut() else {
                    return Err(invalid());
                };
                let locator_id = super::super::stable_id(
                    "sa",
                    super::super::json(&stored.locator)
                        .map_err(DatabaseError::Domain)?
                        .as_bytes(),
                );
                if locator_id != item.1
                    || record.4.is_some()
                    || stored.artifact.removed_at_ms.is_some()
                    || stored.artifact.ownership != "retention_owned"
                    || stored.artifact.protected
                    || !stored.artifact.dependencies.is_empty()
                    || stored.artifact.observed_since_ms > removed
                {
                    return Err(invalid());
                }
                repairs.push((record.0, stored));
            }
            hash.update(super::super::json(&record).map_err(DatabaseError::Domain)?);
        } else if item.1 != fallback_id {
            return Err(invalid());
        }
    }
    Ok(Proof {
        repository_id: repository_id.to_owned(),
        worktree_id: worktree_id.to_owned(),
        original_root: original_root.to_owned(),
        run_id: run_id.to_owned(),
        job_id,
        completed_at_ms: completed,
        authority_sha256: super::super::hex(&hash.finalize()),
    })
}

pub(crate) fn unchanged(connection: &Connection, expected: &Proof) -> Result<(), DatabaseError> {
    if capture(
        connection,
        &expected.repository_id,
        &expected.worktree_id,
        &expected.original_root,
        &expected.run_id,
    )? != *expected
    {
        return Err(invalid());
    }
    Ok(())
}
