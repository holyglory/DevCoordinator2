//! Job-private, durable scan observations. Only final reconciliation writes
//! the catalogue, after discovery has established the whole recovery cohort.
use super::{StorageService, db_error, json, model::Record, parse};
use crate::database::{Database, DatabaseError, OptionalExtension, params};
use devcoordinator2_api::ProtocolError;
use std::path::PathBuf;

pub(super) const PAGE: usize = 32;

#[derive(Clone, Debug)]
pub(crate) struct ScanPass {
    pub job: String,
    pub number: i64,
    pub sequence: u64,
}

impl ScanPass {
    pub fn open(service: &StorageService, id: &str) -> Result<Self, ProtocolError> {
        service
            .database
            .maintenance_transaction(|connection| {
                let existing = connection
                    .query_row(
                        "UPDATE storage_scan_passes SET pass=pass+1
                 WHERE job_id=$1 RETURNING sequence,pass",
                        [id],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()?;
                let (sequence, number) = match existing {
                    Some((sequence, number)) => (sequence as u64, number),
                    None => {
                        let sequence = super::next_sequence(connection)?;
                        connection.execute(
                            "INSERT INTO storage_scan_passes VALUES($1,$2,1)",
                            params![id, sequence as i64],
                        )?;
                        (sequence, 1)
                    }
                };
                Ok(Self {
                    job: id.to_owned(),
                    number,
                    sequence,
                })
            })
            .map_err(db_error)
    }

    pub fn save(
        &self,
        db: &Database,
        root: Option<&str>,
        records: &[Record],
        tracked: &std::collections::BTreeSet<PathBuf>,
        measurements: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), ProtocolError> {
        db.maintenance_transaction(|connection| {
            let mut save=connection.prepare(
                "INSERT INTO storage_scan_pages
                   (job_id,artifact_id,pass,record_json,lineage,created_at_ms,root_key,captured_pass,measurement)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$3,$8)
                 ON CONFLICT(job_id,artifact_id) DO UPDATE SET
                   pass=excluded.pass,captured_pass=excluded.captured_pass,
                   measurement=excluded.measurement,record_json=excluded.record_json,
                   lineage=excluded.lineage,created_at_ms=excluded.created_at_ms,root_key=excluded.root_key
                 WHERE storage_scan_pages.pass<>excluded.pass")?;
            for row in records {
                let lineage=row.recovery_lineage.as_ref().filter(|_|row.recovery_verified);
                let encoded=json(row).map_err(DatabaseError::Domain)?;
                let id=&row.artifact.artifact_id;
                save.execute(params![
                    self.job,id,self.number,encoded,lineage,
                    row.recovery_created_at_ms.map(|v|v as i64),root,measurements.get(id)
                ])?;
            }
            for path in tracked {
                let path=path.to_str().ok_or_else(|| DatabaseError::Domain(super::blocked("non_utf8_path")))?;
                connection.execute(
                    "INSERT INTO storage_scan_tracked VALUES($1,$2,$3)
                     ON CONFLICT(job_id,path) DO UPDATE SET pass=excluded.pass",
                    params![self.job,path,self.number]
                )?;
            }
            Ok(())
        }).map_err(db_error)
    }

    pub fn resume_measurement(
        &self,
        db: &Database,
        root: &str,
        measurement: &str,
        now: u64,
    ) -> Result<bool, ProtocolError> {
        if self.number == 1 {
            return Ok(false);
        }
        let cutoff = now.saturating_sub(super::SAFETY_FRESH_MS) as i64;
        db.maintenance_transaction(|c| {
            Ok(c.execute(
                "UPDATE storage_scan_pages SET pass=$4,captured_pass=$4
            WHERE job_id=$1 AND root_key=$2 AND measurement=$3 AND pass<$4
              AND (record_json#>>'{artifact,verified_at_ms}')::bigint >= $5",
                params![self.job, root, measurement, self.number, cutoff],
            )? == 1)
        })
        .map_err(db_error)
    }

    pub fn finish_root(
        &self,
        db: &Database,
        root: &str,
        gaps: &[String],
        now: u64,
    ) -> Result<(), ProtocolError> {
        db.maintenance_transaction(|c|{
            c.execute("INSERT INTO storage_scan_roots VALUES($1,$2,$3,$4,$5)
                ON CONFLICT(job_id,root_key) DO UPDATE SET
                  pass=excluded.pass,coverage=excluded.coverage,captured_at_ms=excluded.captured_at_ms",params![self.job,root,self.number,json(&gaps).map_err(DatabaseError::Domain)?,now as i64])?;
            Ok(())
        }).map_err(db_error)
    }

    pub fn resume_root(
        &self,
        db: &Database,
        root: &str,
        now: u64,
    ) -> Result<Option<Vec<String>>, ProtocolError> {
        if self.number == 1 {
            return Ok(None);
        }
        let raw = db
            .maintenance(|c| {
                c.query_row(
                    "SELECT coverage FROM storage_scan_roots
             WHERE job_id=$1 AND root_key=$2 AND pass<$3 AND captured_at_ms>=$4",
                    params![
                        self.job,
                        root,
                        self.number,
                        now.saturating_sub(super::OBSERVATION_FRESH_MS) as i64
                    ],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        raw.map(|s| parse(&s)).transpose()
    }

    pub fn adopt_root(
        &self,
        db: &Database,
        root: &str,
        after: &str,
    ) -> Result<Option<String>, ProtocolError> {
        db.maintenance_transaction(|c|{
            // Only observations belonging to a fully captured incarnation of
            // this root are reusable. A partial replacement never qualifies.
            let mut q=c.prepare("WITH batch AS (
                    SELECT p.artifact_id FROM storage_scan_pages p JOIN storage_scan_roots r USING(job_id,root_key)
                    WHERE p.job_id=$1 AND p.root_key=$2 AND p.captured_pass=r.pass AND p.artifact_id>$3
                    ORDER BY p.artifact_id LIMIT 32
                 ) UPDATE storage_scan_pages p SET pass=$4 FROM batch
                   WHERE p.job_id=$1 AND p.artifact_id=batch.artifact_id RETURNING p.artifact_id")?;
            let ids=q.query_map(params![self.job,root,after,self.number],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
            Ok(if ids.len()==PAGE {ids.into_iter().max()} else {None})
        }).map_err(db_error)
    }

    pub fn page(&self, db: &Database, after: &str) -> Result<Vec<Record>, ProtocolError> {
        let rows = db
            .maintenance(|c| {
                let mut q = c.prepare(
                    "SELECT record_json FROM storage_scan_pages
                 WHERE job_id=$1 AND pass=$2 AND artifact_id>$3 ORDER BY artifact_id LIMIT 32",
                )?;
                Ok(q.query_map(params![self.job, self.number, after], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(db_error)?;
        rows.iter().map(|raw| parse(raw)).collect()
    }

    pub fn seen(&self, db: &Database, id: &str) -> Result<bool, ProtocolError> {
        db.maintenance(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM storage_scan_pages WHERE job_id=$1 AND artifact_id=$2 AND pass=$3)",params![self.job,id,self.number],|r|r.get(0)).map_err(DatabaseError::from)).map_err(db_error)
    }

    pub fn tracked(&self, db: &Database, path: &std::path::Path) -> Result<bool, ProtocolError> {
        db.maintenance(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM storage_scan_tracked WHERE job_id=$1 AND path=$2 AND pass=$3)",params![self.job,path.to_str(),self.number],|r|r.get(0)).map_err(DatabaseError::from)).map_err(db_error)
    }

    pub fn required(&self, service: &StorageService, row: &Record) -> Result<bool, ProtocolError> {
        let Some(lineage) = row
            .recovery_lineage
            .as_ref()
            .filter(|_| row.recovery_verified)
        else {
            return Ok(false);
        };
        let policy = service.policy(devcoordinator2_api::storage::Scope {
            repository_id: row.artifact.repository_id.clone(),
        })?;
        service.database.maintenance(|connection|{
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM (
                    SELECT p.artifact_id FROM storage_scan_pages p
                    WHERE p.job_id=$1 AND p.pass=$2 AND p.lineage=$3
                    AND NOT EXISTS (
                        SELECT 1 FROM storage_artifacts a WHERE a.artifact_id=p.artifact_id
                        AND (COALESCE((a.record_json->>'update_sequence')::bigint,0)>$6
                             OR (a.removed_at_ms IS NOT NULL AND COALESCE((a.record_json->>'update_sequence')::bigint,0)=$6)))
                    ORDER BY created_at_ms DESC NULLS LAST,p.artifact_id LIMIT $4
                ) kept WHERE artifact_id=$5)",
                params![self.job,self.number,lineage,policy.minimum_verified_backups as i64,row.artifact.artifact_id,self.sequence as i64],
                |r|r.get(0)
            )?)
        }).map_err(db_error)
    }
}

/// Retire the private spool in the same bounded units as its producer. Remove
/// resumable root checkpoints first so a crash cannot adopt a truncated page.
pub(super) fn discard(db: &Database, job: &str) -> Result<bool, ProtocolError> {
    db.maintenance_transaction(|c| {
        for (table,key) in [("storage_scan_roots","root_key"),("storage_scan_tracked","path"),("storage_scan_pages","artifact_id")]{
            let sql=format!("DELETE FROM {table} WHERE job_id=$1 AND {key} IN (SELECT {key} FROM {table} WHERE job_id=$1 ORDER BY {key} LIMIT 32)");
            if c.execute(&sql,[job])? !=0 {return Ok(false);}
        }
        c.execute("DELETE FROM storage_scan_passes WHERE job_id=$1",[job])?;
        Ok(true)
    }).map_err(db_error)
}

/// Hold the registered revision against concurrent edits during each publish
/// transaction. A physically replaced bind also requires a fresh observation.
pub(super) fn verify_publication_root(
    c: &crate::database::Connection,
    context: &super::model::Context,
    scope: &Option<devcoordinator2_api::storage::ScanRoot>,
) -> Result<(), DatabaseError> {
    let Some(scope) = scope else { return Ok(()) };
    let root = context
        .roots
        .iter()
        .find(|r| r.root.root_id == scope.root_id)
        .ok_or_else(|| DatabaseError::Domain(super::not_found("storage_root_not_found")))?;
    let revision = c
        .query_row(
            "SELECT revision FROM storage_roots WHERE root_id=$1 FOR SHARE",
            [&scope.root_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    if revision != Some(scope.expected_revision as i64) {
        return Err(DatabaseError::Domain(super::conflict("root_changed")));
    }
    if super::fs::identity(&root.path).ok() != Some((root.device, root.inode)) {
        return Err(DatabaseError::Domain(super::blocked(
            "configured_root_identity_changed",
        )));
    }
    Ok(())
}
