//! Job-private, durable scan observations. Only final reconciliation writes
//! the catalogue, after discovery has established the whole recovery cohort.
use super::{StorageService, db_error, json, model::Record, parse};
use crate::database::{Database, DatabaseError, OptionalExtension, params};
use devcoordinator2_api::ProtocolError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub(super) const PAGE: usize = 32;
/// A directory stamp is a bounded path and metadata digest, much smaller than
/// an artifact record. Its own limit keeps directory-only walks from yielding
/// a maintenance turn every 32 entries. Capture also bounds encoded bytes.
pub(super) const DIRECTORY_PAGE: usize = 128;

/// Scheduling only. An interrupted attempt is deliberately not a receipt.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum SourcePriority {
    Started(i64),
    Observed(u64),
    Configured,
}

/// Flat-root receipts remain readable in both directions. Git keys carry their
/// own version and never collide with an earlier unbound source page.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Coverage {
    Flat(Vec<String>),
    Source {
        witness: Option<String>,
        records: usize,
        tracked_pages: usize,
        directory_pages: usize,
        gaps: Vec<String>,
    },
}

impl Coverage {
    pub fn gaps(&mut self) -> &mut Vec<String> {
        match self {
            Self::Flat(gaps) | Self::Source { gaps, .. } => gaps,
        }
    }
}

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
                 WHERE storage_scan_pages.pass<>excluded.pass OR (
                   storage_scan_pages.captured_pass<>excluded.pass
                   AND starts_with(storage_scan_pages.root_key,'source/')
                   AND NOT EXISTS(SELECT 1 FROM storage_scan_roots r
                     WHERE r.job_id=storage_scan_pages.job_id AND r.root_key=storage_scan_pages.root_key
                       AND r.pass=storage_scan_pages.captured_pass))")?;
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

    /// Scheduling hints only. Reattachment separately verifies freshness,
    /// current ownership and the complete captured incarnation.
    pub(super) fn source_priorities(
        &self,
        db: &Database,
        keys: &[String],
    ) -> Result<BTreeMap<String, SourcePriority>, ProtocolError> {
        debug_assert!(keys.len() <= PAGE);
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let keys = json(keys)?;
        db.maintenance(|c| {
            // Before the start marker existed, only an unsealed directory,
            // tracked or artifact page might identify an interrupted root.
            // Seek its first chunk by key, never enumerate a giant subtree.
            let mut query = c.prepare(
                "SELECT k,
                    (SELECT captured_at_ms FROM storage_scan_roots
                     WHERE job_id=$1 AND pass<$2 AND root_key=k),
                    GREATEST(
                        (SELECT max(pass) FROM storage_scan_roots
                         WHERE job_id=$1 AND pass<$2
                           AND root_key IN (k||'/started',k||'/directories/0',k||'/tracked/0')),
                        (SELECT pass FROM storage_scan_pages
                         WHERE job_id=$1 AND root_key=k AND pass<$2
                         ORDER BY pass DESC LIMIT 1))
                 FROM jsonb_array_elements_text($3::jsonb) AS wanted(k)",
            )?;
            let mut priorities = BTreeMap::new();
            for row in query.query_map(params![self.job, self.number, keys], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<u64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })? {
                let (key, observed, started) = row?;
                if let Some(priority) = observed
                    .map(SourcePriority::Observed)
                    .or_else(|| started.map(SourcePriority::Started))
                {
                    priorities.insert(key, priority);
                }
            }
            Ok(priorities)
        })
        .map_err(db_error)
    }

    /// Keep a private scheduling hint even if interrupted before the first
    /// page. It has a distinct key, cannot seal any artifact and is reclaimed
    /// with the job's other private pages.
    pub(super) fn start_source(
        &self,
        db: &Database,
        root: &str,
        now: u64,
    ) -> Result<(), ProtocolError> {
        db.maintenance_transaction(|c| {
            if self.number > 1 {
                c.execute(
                    "DELETE FROM storage_scan_roots WHERE job_id=$1 AND root_key=$2 AND pass<=$3",
                    params![self.job, root, self.number],
                )?;
            }
            c.execute(
                "INSERT INTO storage_scan_roots VALUES($1,$2||'/started',$3,'null'::jsonb,$4)
                 ON CONFLICT(job_id,root_key) DO UPDATE SET
                    pass=excluded.pass,captured_at_ms=excluded.captured_at_ms",
                params![self.job, root, self.number, now as i64],
            )?;
            Ok(())
        })
        .map_err(db_error)
    }

    pub(super) fn finish_root(
        &self,
        db: &Database,
        root: &str,
        coverage: &Coverage,
        now: u64,
    ) -> Result<(), ProtocolError> {
        self.write_coverage(db, root, json(coverage)?, now)
    }

    fn write_coverage(
        &self,
        db: &Database,
        root: &str,
        coverage: String,
        now: u64,
    ) -> Result<(), ProtocolError> {
        db.maintenance_transaction(|c|{
            c.execute("INSERT INTO storage_scan_roots VALUES($1,$2,$3,$4,$5)
                ON CONFLICT(job_id,root_key) DO UPDATE SET
                  pass=excluded.pass,coverage=excluded.coverage,captured_at_ms=excluded.captured_at_ms",params![self.job,root,self.number,coverage,now as i64])?;
            Ok(())
        }).map_err(db_error)
    }

    /// The per-pass tracked index is deliberately mutable. Keep the underlying
    /// root coverage in bounded chunks so a second interruption during adoption
    /// cannot lose exceptions or attach another checkout's tracked paths.
    pub fn save_tracked_coverage(
        &self,
        db: &Database,
        root: &str,
        page: usize,
        paths: &BTreeSet<PathBuf>,
        now: u64,
    ) -> Result<(), ProtocolError> {
        debug_assert!(!paths.is_empty() && paths.len() <= PAGE);
        self.write_coverage(db, &format!("{root}/tracked/{page}"), json(paths)?, now)
    }

    pub fn tracked_coverage(
        &self,
        db: &Database,
        root: &str,
        page: usize,
    ) -> Result<Option<BTreeSet<PathBuf>>, ProtocolError> {
        Ok(self
            .coverage_chunk(db, root, &format!("{root}/tracked/{page}"))?
            .filter(|paths: &BTreeSet<PathBuf>| !paths.is_empty() && paths.len() <= PAGE))
    }

    pub fn save_directories(
        &self,
        db: &Database,
        root: &str,
        page: usize,
        paths: &BTreeMap<PathBuf, String>,
        now: u64,
    ) -> Result<(), ProtocolError> {
        debug_assert!(!paths.is_empty() && paths.len() <= DIRECTORY_PAGE);
        self.write_coverage(db, &format!("{root}/directories/{page}"), json(paths)?, now)
    }

    pub fn directories(
        &self,
        db: &Database,
        root: &str,
        page: usize,
    ) -> Result<Option<BTreeMap<PathBuf, String>>, ProtocolError> {
        Ok(self
            .coverage_chunk(db, root, &format!("{root}/directories/{page}"))?
            .filter(|paths: &BTreeMap<PathBuf, String>| {
                !paths.is_empty() && paths.len() <= DIRECTORY_PAGE
            }))
    }

    fn coverage_chunk<T: serde::de::DeserializeOwned>(
        &self,
        db: &Database,
        root: &str,
        key: &str,
    ) -> Result<Option<T>, ProtocolError> {
        let raw = db
            .maintenance(|c| {
                c.query_row(
                    "SELECT t.coverage FROM storage_scan_roots t
                 JOIN storage_scan_roots r USING(job_id,pass)
                 WHERE t.job_id=$1 AND t.root_key=$2 AND r.root_key=$3 AND r.pass<=$4",
                    params![self.job, key, root, self.number],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub(super) fn resume_root(
        &self,
        db: &Database,
        root: &str,
        now: u64,
    ) -> Result<Option<(Coverage, u64)>, ProtocolError> {
        if self.number == 1 {
            return Ok(None);
        }
        let raw = db
            .maintenance(|c| {
                c.query_row(
                    "SELECT coverage,captured_at_ms FROM storage_scan_roots
             WHERE job_id=$1 AND root_key=$2 AND pass<$3 AND captured_at_ms BETWEEN $4 AND $5",
                    params![
                        self.job,
                        root,
                        self.number,
                        now.saturating_sub(super::OBSERVATION_FRESH_MS) as i64,
                        now as i64
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
                )
                .optional()
                .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        Ok(raw.and_then(|(raw, observed)| {
            serde_json::from_str(&raw)
                .ok()
                .map(|value| (value, observed))
        }))
    }

    pub fn invalidate_root(&self, db: &Database, root: &str) -> Result<(), ProtocolError> {
        db.maintenance_transaction(|c| {
            c.execute(
                "DELETE FROM storage_scan_roots WHERE job_id=$1 AND root_key=$2 AND pass<=$3",
                params![self.job, root, self.number],
            )?;
            Ok(())
        })
        .map_err(db_error)
    }

    /// Read, without publishing, exactly the rows still owned by this receipt.
    /// A partial recapture, an alias or a relocation may have replaced some.
    pub fn captured_page(
        &self,
        db: &Database,
        root: &str,
        after: &str,
    ) -> Result<Vec<Record>, ProtocolError> {
        let rows = db
            .maintenance(|c| {
                let mut q = c.prepare(
                    "SELECT p.record_json FROM storage_scan_pages p
                 JOIN storage_scan_roots r USING(job_id,root_key)
                 WHERE p.job_id=$1 AND p.root_key=$2 AND p.captured_pass=r.pass
                   AND p.pass<$4 AND p.artifact_id>$3
                 ORDER BY p.artifact_id LIMIT 32",
                )?;
                Ok(
                    q.query_map(params![self.job, root, after, self.number], |r| {
                        r.get::<_, String>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?,
                )
            })
            .map_err(db_error)?;
        rows.iter().map(|raw| parse(raw)).collect()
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
                      AND p.pass<$4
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
                    "SELECT p.record_json FROM storage_scan_pages p
                 WHERE p.job_id=$1 AND p.pass=$2 AND p.artifact_id>$3
                   AND (p.root_key IS NULL OR NOT starts_with(p.root_key,'source/') OR EXISTS(
                     SELECT 1 FROM storage_scan_roots r WHERE r.job_id=p.job_id
                       AND r.root_key=p.root_key AND r.pass=p.captured_pass))
                 ORDER BY p.artifact_id LIMIT 32",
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
        db.maintenance(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM storage_scan_pages p
            WHERE p.job_id=$1 AND p.artifact_id=$2 AND p.pass=$3
              AND (p.root_key IS NULL OR NOT starts_with(p.root_key,'source/') OR EXISTS(
                   SELECT 1 FROM storage_scan_roots r WHERE r.job_id=p.job_id
                     AND r.root_key=p.root_key AND r.pass=p.captured_pass)))",
                params![self.job, id, self.number],
                |r| r.get(0),
            )
            .map_err(DatabaseError::from)
        })
        .map_err(db_error)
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
