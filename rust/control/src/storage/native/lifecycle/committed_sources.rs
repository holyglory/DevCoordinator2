use super::*;
use crate::storage::checkout_sources::SourceScope;
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;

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
        if !SourceScope::candidate(relative) {
            continue;
        }
        let fields = fields.split(|byte| *byte == b' ').collect::<Vec<_>>();
        if let [mode @ (b"100644" | b"100755"), object, b"0"] = fields.as_slice()
            && valid_oid(object)
            && candidates.insert(name, (*mode, *object)).is_some()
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
        let Some((mode, object)) = candidates.get(name) else {
            continue;
        };
        let fields = fields.split(|byte| *byte == b' ').collect::<Vec<_>>();
        if fields.as_slice() != [*mode, b"blob", *object] {
            continue;
        }
        let object =
            std::str::from_utf8(object).map_err(|_| blocked("checkout_source_tree_unverified"))?;
        // Oversized or unreadable blobs retain protection; observation still
        // uses the existing one-command-per-step and bounded-output controls.
        let Some(contents) = probe.optional(path, &["cat-file", "blob", object], context)? else {
            continue;
        };
        scope.insert(
            Path::new(std::ffi::OsStr::from_bytes(name)).to_path_buf(),
            *mode == b"100755",
            &contents,
        );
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
