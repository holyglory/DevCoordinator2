//! Branch observations are published in the caller's inventory transaction.
//! Bound each metadata read and write independently of the size of the source.
use super::{LocalBranch, Pending, Physical, api, conflict, empty_branch, from_json, json, new_id};
use crate::database::{Connection, DatabaseError, Row, Statement, params};
use std::collections::BTreeMap;

const BATCH: usize = 256;

pub(super) fn reconcile_head(row: &mut api::Branch) {
    if row
        .merge_proof
        .as_ref()
        .is_some_and(|proof| Some(&proof.head_sha) != row.head.as_ref())
    {
        row.merge_proof = None;
        if matches!(row.lifecycle.as_str(), "merged" | "retired") {
            row.lifecycle = "unreviewed".into();
        }
    }
    if row
        .pr
        .as_ref()
        .is_some_and(|pr| Some(&pr.head_sha) != row.head.as_ref())
    {
        row.pr = None;
    }
}

fn locked_branch(record: &Row<'_>, source: &str) -> Result<api::Branch, DatabaseError> {
    let branch: api::Branch = from_json(&record.get::<_, String>(2)?)?;
    if branch.repository_id != source
        || branch.branch_id != record.get::<_, String>(0)?
        || branch.branch_name != record.get::<_, String>(1)?
    {
        return Err(conflict().into());
    }
    Ok(branch)
}

// Existing rows were locked before decoding. If another writer created a
// missing name in the meantime, the identity guard skips it and the count
// check aborts the transaction instead of overwriting its metadata.
const SAVE: &str = r#"
    WITH saved AS (
        INSERT INTO project_branches AS b
            (project_id, branch_id, repository_id, branch_name, head, local_present,
             remote_present, lifecycle, revision, record_json, observed_at, updated_at, updated_by)
        SELECT $1, item->>'branch_id', $2, item->>'branch_name', item->>'head',
               (item->>'local_present')::boolean, (item->>'remote_present')::boolean,
               item->>'lifecycle', (item->>'revision')::bigint, item, $4, $4, $5
        FROM jsonb_array_elements($3::jsonb) AS entries(item)
        ON CONFLICT (project_id, repository_id, branch_name) DO UPDATE SET
            head = excluded.head, local_present = excluded.local_present,
            remote_present = excluded.remote_present, lifecycle = excluded.lifecycle,
            revision = excluded.revision, record_json = excluded.record_json,
            observed_at = excluded.observed_at, updated_at = excluded.updated_at,
            updated_by = excluded.updated_by
        WHERE b.branch_id = excluded.branch_id
        RETURNING project_id, branch_id, head, record_json->>'upstream' AS upstream
    ), observations AS (
        INSERT INTO project_branch_observations
            (project_id, branch_id, physical_repository_id, head, upstream, local_present, observed_at)
        SELECT project_id, branch_id, $6::text, head, upstream, true, $4
        FROM saved WHERE $6::text IS NOT NULL
        ON CONFLICT (project_id, branch_id, physical_repository_id) DO UPDATE SET
            head = excluded.head, upstream = excluded.upstream, local_present = true,
            observed_at = excluded.observed_at
    )
    SELECT count(*) FROM saved"#;

fn save(
    statement: &mut Statement<'_>,
    p: &Pending,
    source: &str,
    physical: Option<&str>,
    rows: &mut [api::Branch],
    now: &str,
) -> Result<(), DatabaseError> {
    // Like persist_branch, observation alone leaves an editor's revision valid.
    for row in rows.iter_mut() {
        let lifecycle = row.lifecycle.clone();
        reconcile_head(row);
        row.revision = row
            .revision
            .saturating_add(u32::from(row.lifecycle != lifecycle));
    }
    let saved = statement.query_row(
        params![p.project, source, json(&rows)?, now, p.actor, physical],
        |r| r.get::<_, i64>(0),
    )?;
    if saved != rows.len() as i64 {
        return Err(conflict().into());
    }
    Ok(())
}

pub(super) fn publish_local(
    c: &Connection,
    p: &Pending,
    physical: &Physical,
    refs: &[LocalBranch],
    now: &str,
) -> Result<BTreeMap<String, String>, DatabaseError> {
    let mut ids = BTreeMap::new();
    let mut load = c.prepare(
        "SELECT branch_id, branch_name, record_json::text FROM project_branches
         WHERE project_id=$1 AND repository_id=$2
           AND branch_name IN (SELECT jsonb_array_elements_text($3::jsonb))
         ORDER BY branch_id FOR UPDATE",
    )?;
    let mut write = c.prepare(SAVE)?;
    for chunk in refs.chunks(BATCH) {
        let names: Vec<_> = chunk.iter().map(|branch| &branch.name).collect();
        let mut current = load.query(params![p.project, physical.source, json(&names)?])?;
        let mut locked = BTreeMap::new();
        while let Some(record) = current.next()? {
            let row = locked_branch(record, &physical.source)?;
            locked.insert(row.branch_name.clone(), row);
        }
        let mut rows = Vec::with_capacity(chunk.len());
        for branch in chunk {
            let mut row = match locked.remove(&branch.name) {
                Some(row) => row,
                None => empty_branch(&new_id("branch")?, &physical.source, &branch.name),
            };
            row.head = Some(branch.head.clone());
            row.upstream.clone_from(&branch.upstream);
            row.local_present = true;
            if ids
                .insert(branch.name.clone(), row.branch_id.clone())
                .is_some()
            {
                return Err(conflict().into());
            }
            rows.push(row);
        }
        save(
            &mut write,
            p,
            &physical.source,
            Some(&physical.id),
            &mut rows,
            now,
        )?;
    }
    // Only the complete ID set can establish absence. Retain the last head
    // and upstream, including when the authorized clone now has no branches.
    let present: Vec<_> = ids.values().collect();
    c.execute(
        "UPDATE project_branch_observations SET local_present=false, observed_at=$3
         WHERE project_id=$1 AND physical_repository_id=$2
           AND branch_id NOT IN (SELECT jsonb_array_elements_text($4::jsonb))",
        params![p.project, physical.id, now, json(&present)?],
    )?;
    Ok(ids)
}

/// Called only after recording the last successful page of this job's remote
/// inventory. Keep the last remote head for history and leave all clones alone.
pub(super) fn mark_remote_absent(
    c: &Connection,
    p: &Pending,
    source: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    let mut load = c.prepare(
        "SELECT b.branch_id, b.branch_name, b.record_json::text FROM project_branches b
         WHERE b.project_id=$1 AND b.repository_id=$2
           AND b.remote_present IS DISTINCT FROM false
           AND ($4::text IS NULL OR b.branch_id > $4)
           AND NOT EXISTS (
               SELECT 1 FROM project_remote_observations o
               WHERE o.job_id=$3 AND o.repository_id=b.repository_id AND o.branch_name=b.branch_name
           )
         ORDER BY b.branch_id LIMIT $5 FOR UPDATE OF b",
    )?;
    let mut write = c.prepare(SAVE)?;
    let mut after = None::<String>;
    loop {
        let mut current = load.query(params![p.project, source, p.id, after, BATCH])?;
        let mut rows = Vec::with_capacity(BATCH);
        while let Some(record) = current.next()? {
            let mut row = locked_branch(record, source)?;
            row.remote_present = Some(false);
            rows.push(row);
        }
        let Some(last) = rows.last() else { break };
        after = Some(last.branch_id.clone());
        save(&mut write, p, source, None, &mut rows, now)?;
        if rows.len() < BATCH {
            break;
        }
    }
    Ok(())
}
