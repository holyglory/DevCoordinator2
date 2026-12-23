//! Build filesystem pressure is measured live, independently of discovery.
//! Only the bounded aggregate inventory and scheduler diagnostics leave the server.
use super::{OBSERVATION_FRESH_MS, STORAGE_SCAN_INTERVAL_MS, StorageService, db_error, parse};
use crate::database::{DatabaseError, params};
use devcoordinator2_api::{
    ProtocolError,
    storage_capacity::{Failure, Filesystem, Pressure, Report},
};
use std::{collections::BTreeMap, path::Path};

#[cfg(target_os = "linux")]
const RESERVE_BYTES: u64 = 2_000_000_000_000;

fn diagnostic_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[cfg(target_os = "linux")]
fn classify(capacity: u64, used: u64, available: u64) -> Pressure {
    let percent = u128::from(used) * 100;
    let size = u128::from(capacity);
    if percent >= size * 85 || (capacity >= RESERVE_BYTES * 4 && available < RESERVE_BYTES) {
        Pressure::Urgent
    } else if percent >= size * 75 {
        Pressure::Accelerated
    } else {
        Pressure::Normal
    }
}

#[cfg(target_os = "linux")]
fn observe(path: &Path) -> Result<Filesystem, ProtocolError> {
    use std::os::unix::fs::MetadataExt;
    let directory = super::fs::open_directory(path)?;
    let device = directory
        .metadata()
        .map_err(|_| super::unavailable("filesystem_metadata_unavailable"))?
        .dev();
    let stat = rustix::fs::fstatvfs(&directory)
        .map_err(|_| super::unavailable("filesystem_size_unavailable"))?;
    let capacity = stat.f_blocks.saturating_mul(stat.f_frsize);
    if capacity == 0 || stat.f_bfree > stat.f_blocks || stat.f_bavail > stat.f_bfree {
        return Err(super::unavailable("filesystem_size_unavailable"));
    }
    let used = (stat.f_blocks - stat.f_bfree).saturating_mul(stat.f_frsize);
    let available = stat.f_bavail.saturating_mul(stat.f_frsize);
    Ok(Filesystem {
        filesystem_id: format!("fs-{device}"),
        build_roots: 1,
        capacity_bytes: capacity,
        used_bytes: used,
        available_bytes: available,
        pressure: classify(capacity, used, available),
        last_measured_bytes: 0,
        fresh_measured_bytes: 0,
        expired_resources: 0,
        unmeasured_resources: 0,
        unaccounted_bytes_estimate: used,
        overcount_bytes: 0,
    })
}

#[cfg(not(target_os = "linux"))]
fn observe(_: &Path) -> Result<Filesystem, ProtocolError> {
    Err(super::unavailable("storage_filesystem_requires_linux"))
}

pub(super) fn pressure(path: &Path) -> Result<u8, ProtocolError> {
    Ok(match observe(path)?.pressure {
        Pressure::Normal => 0,
        Pressure::Accelerated => 1,
        Pressure::Urgent => 2,
    })
}

// Select the most recent measurement per physical resource. Use every alias to
// find enclosing resources. An expired or unmeasured parent must not hide a
// freshly measured child in the fresh total. Aggregate in PostgreSQL so the
// request never fetches the host inventory or runs the deletion safety graph.
// OFFSET 0 keeps descendant probes on storage_artifacts_ancestors_live
// instead of expanding and sorting every ancestor of every artifact.
const TOTALS: &str = r#"
WITH live AS MATERIALIZED (
    SELECT projection_filesystem_id AS fs, projection_resource_key AS resource,
           artifact_id, updated_at_ms,
           projection_verified_at_ms AS verified,
           (record_json#>>'{artifact,allocated_bytes}')::numeric AS bytes
    FROM storage_artifacts
    WHERE removed_at_ms IS NULL AND projection_resource_key IS NOT NULL
      AND projection_filesystem_id IN (SELECT jsonb_array_elements_text($1::jsonb))
), measured AS MATERIALIZED (
    SELECT DISTINCT ON (fs,resource) fs,resource,bytes,
           COALESCE(verified >= $2::bigint, false) AS fresh
    FROM live
    ORDER BY fs,resource,(bytes IS NOT NULL) DESC,verified DESC NULLS LAST,updated_at_ms DESC,artifact_id
), nested AS (
    SELECT parent.fs,child.resource,bool_or(parent.fresh) AS fresh
    FROM measured parent CROSS JOIN LATERAL (
        SELECT projection_resource_key AS resource FROM storage_artifacts
        WHERE removed_at_ms IS NULL AND projection_filesystem_id = parent.fs
          AND projection_resource_key <> parent.resource
          AND projection_ancestors @> jsonb_build_array(parent.resource)
        OFFSET 0
    ) child
    WHERE parent.bytes IS NOT NULL
    GROUP BY parent.fs,child.resource
)
SELECT m.fs, COALESCE(sum(m.bytes) FILTER (WHERE n.resource IS NULL),0)::bigint,
       COALESCE(sum(m.bytes) FILTER (WHERE m.fresh AND NOT COALESCE(n.fresh,false)),0)::bigint,
       count(*) FILTER (WHERE NOT m.fresh AND m.bytes IS NOT NULL),
       count(*) FILTER (WHERE m.bytes IS NULL)
FROM measured m LEFT JOIN nested n USING (fs,resource)
GROUP BY m.fs
"#;

impl StorageService {
    pub fn capacity(&self) -> Result<Report, ProtocolError> {
        let now = self.now_ms();
        let roots = self
            .database
            .read(|c| {
                let paths = c
                    .prepare("SELECT absolute_path FROM project_roots WHERE kind='build'")?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<crate::database::Result<Vec<_>>>()?;
                Ok(paths)
            })
            .map_err(db_error)?;
        let mut filesystems = BTreeMap::<String, Filesystem>::new();
        let mut unavailable_build_roots = 0;
        for root in roots {
            match observe(Path::new(&root)) {
                Ok(sample) => {
                    filesystems
                        .entry(sample.filesystem_id.clone())
                        .and_modify(|f| f.build_roots += 1)
                        .or_insert(sample);
                }
                Err(_) => unavailable_build_roots += 1,
            }
        }
        let ids = super::json(&filesystems.keys().collect::<Vec<_>>())?;
        let cutoff = now.saturating_sub(OBSERVATION_FRESH_MS);
        self.database
            .read_transaction(move |c| {
                // PostgreSQL greatly overestimates the number of matches per
                // ancestor. Keep JIT startup off this transaction's read path.
                c.execute_batch("SET LOCAL jit=off")?;
                let mut statement = c.prepare(TOTALS)?;
                let rows = statement.query_map(params![ids, cutoff], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, u64>(2)?,
                        row.get::<_, u64>(3)?,
                        row.get::<_, u64>(4)?,
                    ))
                })?;
                for item in rows {
                    let (id, measured, fresh, expired, unknown) = item?;
                    if let Some(fs) = filesystems.get_mut(&id) {
                        fs.last_measured_bytes = measured;
                        fs.fresh_measured_bytes = fresh;
                        fs.expired_resources = expired;
                        fs.unmeasured_resources = unknown;
                        fs.unaccounted_bytes_estimate = fs.used_bytes.saturating_sub(fresh);
                        fs.overcount_bytes = fresh.saturating_sub(fs.used_bytes);
                    }
                }
                let (last_scan_at_ms, coverage) = c.query_row(
                    "SELECT last_scan_at_ms,coverage_json FROM storage_scan_state WHERE singleton=1",
                    [],
                    |row| Ok((row.get::<_, Option<u64>>(0)?, row.get::<_, String>(1)?)),
                )?;
                let scan_age_ms = last_scan_at_ms.map(|at| now.saturating_sub(at));
                let (queued_scans, running_scans, overdue_scans, oldest) = c.query_row(
                    "SELECT count(*) FILTER (WHERE state='queued'),
                            count(*) FILTER (WHERE state<>'queued'),
                            count(*) FILTER (WHERE created_at_ms<$1),min(created_at_ms)
                     FROM storage_jobs WHERE kind='scan' AND state IN ('queued','running','cancelling')",
                    [cutoff],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, Option<u64>>(3)?)),
                )?;
                let recent_failures = c.prepare(
                    "SELECT job_id,kind,state,(job_json->>'completed_at_ms')::bigint AS completed,
                            job_json->>'error_code'
                     FROM storage_jobs WHERE state IN ('failed','partial') AND kind IN ('cleanup','revalidate','scan')
                       AND (job_json->>'completed_at_ms')::bigint >= $1
                     ORDER BY completed DESC,job_id LIMIT 20",
                )?
                .query_map([now.saturating_sub(86_400_000)], |row| {
                    Ok(Failure {
                        job_id: row.get(0)?,
                        kind: row.get(1)?,
                        state: row.get(2)?,
                        completed_at_ms: row.get(3)?,
                        error_code: row.get::<_,Option<String>>(4)?.filter(|s| diagnostic_code(s)),
                    })
                })?
                .collect::<crate::database::Result<Vec<_>>>()?;
                Ok(Report {
                    measured_at_ms: now,
                    unavailable_build_roots,
                    filesystems: filesystems.into_values().collect(),
                    last_scan_at_ms,
                    scan_age_ms,
                    scan_overdue: scan_age_ms.is_none_or(|age| age > STORAGE_SCAN_INTERVAL_MS),
                    scan_stale: scan_age_ms.is_none_or(|age| age > OBSERVATION_FRESH_MS),
                    coverage_gaps: parse::<Vec<String>>(&coverage).map_err(DatabaseError::Domain)?
                        .into_iter().map(|s| if diagnostic_code(&s) { s } else { "discovery_incomplete".into() }).collect(),
                    queued_scans,
                    running_scans,
                    overdue_scans,
                    oldest_pending_scan_age_ms: oldest.map(|t| now.saturating_sub(t)),
                    recent_failures,
                })
            })
            .map_err(db_error)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        automation_test_support::Fixture,
        storage::read_tests::{record, save, service},
    };

    #[test]
    fn ten_tb_pressure_thresholds_keep_small_devices_usable() {
        let tb = 1_000_000_000_000;
        let capacity = 10 * tb;
        let test = |used| classify(capacity, used, capacity - used);
        assert_eq!(test(75 * capacity / 100 - 1), Pressure::Normal);
        assert_eq!(test(75 * capacity / 100), Pressure::Accelerated);
        assert_eq!(test(8 * tb), Pressure::Accelerated);
        assert_eq!(test(8 * tb + 1), Pressure::Urgent);
        assert_eq!(classify(8 * tb, 6 * tb, 2 * tb - 1), Pressure::Urgent);
        assert_eq!(classify(tb, tb / 2, tb / 2), Pressure::Normal);
        assert_eq!(classify(tb, 85 * tb / 100, 15 * tb / 100), Pressure::Urgent);
        assert_eq!(
            classify(u64::MAX, u64::MAX / 2, u64::MAX / 2),
            Pressure::Normal
        );
    }

    #[test]
    fn build_capacity_counts_distinct_roots_and_resources_and_exposes_overdue_jobs() {
        let fixture = Fixture::new();
        let storage = service(&fixture);
        let now = storage.now_ms();
        let root = fixture._temporary.path();
        let link = root.join("refuse-link");
        std::os::unix::fs::symlink(&fixture.repository, &link).unwrap();
        assert!(pressure(&link).is_err());
        let device = observe(root).unwrap().filesystem_id;
        let expired = now - OBSERVATION_FRESH_MS - 1;
        fixture.database.transaction(|db| {
            db.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by)
                VALUES('capacity','Capacity','capacity','t','t','fixture')",[])?;
            for (i,p) in [root,fixture.repository.as_path(),&link].iter().enumerate() {
                db.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path)
                    VALUES('capacity',$1,'build','Build',$2)",params![i.to_string(),p.to_str().unwrap()])?;
            }
            db.execute("UPDATE storage_scan_state SET last_scan_at_ms=$1,coverage_json='[\"discovery_failed\"]' WHERE singleton=1",[expired])?;
            for (id,kind,state,time) in [
                ("s1","scan","running",expired),("s2","scan","queued",now),
                ("c1","cleanup","partial",now),("r1","revalidate","failed",now),
                ("r2","revalidate","failed",now-86_400_001),
            ] {
                let code = if id=="r1" {root.to_str().unwrap()} else {"fixture_blocked"};
                let body = serde_json::json!({"completed_at_ms":time,"error_code":code}).to_string();
                db.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,
                    caller_uid,job_json,request_json,created_at_ms) VALUES($1,$2,$3,$1,'request','fixture',0,$4,'{}',$5)",
                    params![id,kind,state,body,time])?;
            }
            Ok(())
        }).unwrap();
        for (id, key, parent, size, at) in [
            ("a", "outer", None, Some(300), now),
            ("b", "outer", None, Some(350), expired),
            ("c", "child", Some("outer"), Some(100), now),
            ("d", "old", None, Some(200), expired),
            ("e", "new", Some("old"), Some(120), now),
            ("f", "unknown", None, None, now),
            ("g", "leaf", Some("unknown"), Some(40), now),
            ("h", "removed", None, Some(800), now),
        ] {
            let mut item = record(id, at);
            item.artifact.filesystem_id = Some(device.clone());
            item.artifact.allocated_bytes = size;
            item.resource_key = key.into();
            item.ancestor_keys = parent.into_iter().map(str::to_owned).collect();
            if key == "removed" {
                item.artifact.removed_at_ms = Some(now);
            }
            save(&storage, &item);
        }
        let report = storage.capacity().unwrap();
        assert_eq!(report.unavailable_build_roots, 1);
        assert_eq!(report.filesystems.len(), 1);
        let fs = &report.filesystems[0];
        assert_eq!(fs.filesystem_id, device);
        assert_eq!(fs.build_roots, 2);
        assert_eq!(fs.last_measured_bytes, 540);
        assert_eq!(fs.fresh_measured_bytes, 460);
        assert_eq!(
            fs.unaccounted_bytes_estimate,
            fs.used_bytes.saturating_sub(460)
        );
        assert_eq!(fs.expired_resources, 1);
        assert_eq!(fs.unmeasured_resources, 1);
        assert!(report.scan_overdue);
        assert!(report.scan_stale);
        assert_eq!(report.coverage_gaps, ["discovery_failed"]);
        assert_eq!(
            (
                report.running_scans,
                report.queued_scans,
                report.overdue_scans
            ),
            (1, 1, 1)
        );
        assert_eq!(report.oldest_pending_scan_age_ms, Some(now - expired));
        assert_eq!(report.recent_failures.len(), 2);
        assert_eq!(report.recent_failures[0].job_id, "c1");
        assert_eq!(report.recent_failures[1].job_id, "r1");
        assert_eq!(
            report.recent_failures[0].error_code.as_deref(),
            Some("fixture_blocked")
        );
        assert_eq!(report.recent_failures[1].error_code, None);
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains(root.to_str().unwrap())
        );
    }
}
