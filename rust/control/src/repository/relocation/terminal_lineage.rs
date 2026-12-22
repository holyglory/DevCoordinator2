//! Validate the retained run against the committed, current alias projection.
//! A historical path is a database key only. Never open it to establish trust.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Origin {
    pub run_id: String,
    pub original_root: PathBuf,
    pub plan_sha256: String,
    pub evidence_sha256: String,
}

struct Hop {
    old: String,
    revision: u64,
    fingerprint: String,
    proof: Option<String>,
    valid: bool,
}

fn refusal() -> DatabaseError {
    blocked("the terminal run no longer has one verified chain of committed moves for this plan and checkout. Preserve the run and review its original relocation receipts").into()
}

/// Under the existing relocation admission lock, walk backwards from the
/// registered source, requiring one predecessor per path. A return consumes
/// only the oldest active alias in that same chain. All receipts stay intact.
pub(super) fn verify(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
) -> Result<(), DatabaseError> {
    let Some(origin) = native.terminal_origin.as_ref() else {
        return Ok(());
    };
    let worktree = &receipt.worktree_id;
    let repository = &receipt.repository_id;
    let original = origin.original_root.to_str().ok_or_else(refusal)?;
    if native.fingerprint_version != 6
        || native.copied
        || native.bind.is_some()
        || validate_native_bindings(connection, repository, worktree, &native.identity)?
            != (true, true)
        || !terminal_origin_matches(
            connection,
            worktree,
            repository,
            &receipt.old_path,
            original,
        )?
    {
        return Err(refusal());
    }
    let identity = serde_json::to_string(&native.identity).map_err(|_| refusal())?;
    // Only the indexed aliases of this checkout and the requested destination
    // are relevant. A missing, foreign, ambiguous or incomplete edge fails closed.
    let mut statement = connection.prepare(
        "SELECT a.old_path,a.new_path,m.checkout_revision,m.fingerprint,
            m.native_json->'terminal_origin',
            coalesce(a.repository_id=$2 AND a.worktree_id=$1
                AND m.project_id=$3 AND m.repository_id=$2 AND m.worktree_id=$1
                AND m.old_path=a.old_path AND m.new_path=a.new_path
                AND m.state='committed' AND m.verified_at IS NOT NULL
                AND m.committed_at=a.created_at
                AND m.native_json->>'fingerprint_version'='6'
                AND m.native_json->'identity'=$5::jsonb
                AND m.native_json->'target'->'identity'=$5::jsonb
                AND NOT EXISTS (SELECT 1 FROM worktrees w WHERE w.worktree_path=a.old_path),
                false)
        FROM registry_path_aliases a JOIN repository_relocations m USING(relocation_id)
        WHERE a.worktree_id=$1 OR a.old_path=$4 LIMIT 4097",
    )?;
    let hops = statement.query_map(
        (
            worktree,
            repository,
            &receipt.project_id,
            &receipt.new_path,
            &identity,
        ),
        |row| {
            Ok((
                row.get::<_, String>(1)?,
                Hop {
                    old: row.get(0)?,
                    revision: row.get(2)?,
                    fingerprint: row.get(3)?,
                    proof: row.get(4)?,
                    valid: row.get(5)?,
                },
            ))
        },
    )?;
    let mut predecessors = BTreeMap::new();
    let mut is_return = false;
    for row in hops {
        let (new, hop) = row?;
        is_return |= hop.old == receipt.new_path;
        if hop.old == receipt.old_path
            || predecessors.len() >= 4096
            || predecessors.insert(new, hop).is_some()
        {
            return Err(refusal());
        }
    }

    if predecessors.contains_key(&receipt.new_path) {
        return Err(refusal());
    }
    let mut path = receipt.old_path.clone();
    let mut revision = receipt.checkout_revision;
    let mut fingerprint = receipt.fingerprint.clone();
    let mut reached_original = path == original;
    while let Some(hop) = predecessors.remove(&path) {
        let proof = hop
            .proof
            .as_deref()
            .map(serde_json::from_str::<Origin>)
            .transpose()
            .map_err(|_| refusal())?;
        if reached_original && proof.as_ref().is_none_or(|p| p.run_id != origin.run_id) {
            break; // an older move of this checkout, before this run existed
        }
        // Older v6 commits sealed the same evidence in the complete fingerprint
        // but stored no separate origin. Require the exact complete fingerprint
        // at the first transition to a receipt with explicit run evidence.
        let matches = match proof {
            Some(proof) => proof == *origin,
            None => hop.old == original && fingerprint == hop.fingerprint,
        };
        if !matches || !hop.valid || hop.revision >= revision {
            return Err(refusal());
        }
        path = hop.old;
        revision = hop.revision;
        fingerprint = hop.fingerprint;
        reached_original |= path == original;
    }
    if !reached_original || (is_return && path != receipt.new_path) {
        return Err(refusal());
    }
    Ok(())
}
