use super::*;
use crate::storage::checkout_sources::{SourceFile, SourceKind, SourceScope, source_kind};
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;

// The cursor revisits earlier entries between native steps. Keep their
// content proofs so catalogs are read, parsed and hashed only once per pass.
pub(super) type Proofs = BTreeMap<(String, SourceKind, bool), Option<SourceFile>>;

/// Only exact regular stage-zero entries matching HEAD can become source
/// exceptions. Neither a tracked name nor a clean status is sufficient.
pub(super) fn observe(
    path: &Path,
    head: &str,
    staged: &[u8],
    context: &Context,
    probe: &mut GitProbe,
) -> Result<SourceScope, ProtocolError> {
    let mut candidates = BTreeMap::new();
    for row in staged
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let (fields, name) = split(row)?;
        let relative = Path::new(std::ffi::OsStr::from_bytes(name));
        let Some(kind) = source_kind(relative) else {
            continue;
        };
        let fields = fields.split(|byte| *byte == b' ').collect::<Vec<_>>();
        if let [mode @ (b"100644" | b"100755"), object, b"0"] = fields.as_slice()
            && valid_oid(object)
            && candidates.insert(name, (*mode, *object, kind)).is_some()
        {
            return Err(blocked("checkout_index_unverified"));
        }
    }
    let mut scope = SourceScope::default();
    if candidates.is_empty() {
        return Ok(scope);
    }
    let tree = probe.observed(
        path,
        &["ls-tree", "-r", "-z", "--full-tree", head],
        context,
        "checkout_source_tree_unverified",
    )?;
    for row in tree.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
        let (fields, name) = split(row)?;
        let Some((mode, object, kind)) = candidates.get(name) else {
            continue;
        };
        let fields = fields.split(|byte| *byte == b' ').collect::<Vec<_>>();
        if fields.as_slice() != [*mode, b"blob", *object] {
            continue;
        }
        let object =
            std::str::from_utf8(object).map_err(|_| blocked("checkout_source_tree_unverified"))?;
        let executable = *mode == b"100755";
        let key = (object.to_owned(), *kind, executable);
        let proof = match probe.source_proofs.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                if probe.used {
                    return Err(blocked(GIT_PENDING));
                }
                probe.used = true;
                // Truncated or unreadable output retains protection. Raw
                // catalog bytes are discarded after the proof is computed.
                let proof = git_bytes_with_stderr_limit(
                    path,
                    &["cat-file", "blob", object],
                    context,
                    Some(kind.blob_limit()),
                )
                .ok()
                .and_then(|(stdout, stderr)| {
                    if stderr.is_empty() {
                        kind.proof(executable, &stdout)
                    } else {
                        None
                    }
                });
                entry.insert(proof)
            }
        };
        if let Some(proof) = proof {
            scope.insert(
                Path::new(std::ffi::OsStr::from_bytes(name)).to_path_buf(),
                proof.clone(),
            );
        }
    }
    Ok(scope)
}

fn split(row: &[u8]) -> Result<(&[u8], &[u8]), ProtocolError> {
    let split = row
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| blocked("checkout_source_tree_unverified"))?;
    Ok((&row[..split], &row[split + 1..]))
}

fn valid_oid(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(oid)
}
