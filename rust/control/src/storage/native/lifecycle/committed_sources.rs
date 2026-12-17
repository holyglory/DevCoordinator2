use super::*;
use crate::storage::checkout_sources::{SourceFile, SourceKind, SourceScope, source_kind};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;

// The cursor revisits earlier entries between native steps. Keep their
// content proofs so catalogs are read, parsed and hashed only once per pass.
pub(super) type Proofs = BTreeMap<(String, SourceKind, bool), Option<SourceFile>>;

// Console at 8a2927a, before the public files were renamed. This binds the
// complete version-1 manifest AND all 47 public authentication message
// catalogs. No private file is classified by inspecting its keys or values.
// The first two digests cover Git's SHA-1 and SHA-256 object names. The final
// digest independently pins the raw bytes, even if a Git object is replaced.
const AUTH_V1_GIT_SHA1: &str = "5f4539872a1322ddcf9b7501059b5776780d2bb7ae75515faf4555c31f8ca813";
const AUTH_V1_GIT_SHA256: &str = "f00eb0919f6dfb547172478c44450581b048bd325171e2d86fb7f77396be7444";
const AUTH_V1_CONTENT: &str = "c6e485e27ccbb4dcdc5a137b1a3fd2331adf5248d6e7fbd45d83ed8f04fd6ecd";

fn bundle_digest<'a>(files: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> String {
    let mut digest = Sha256::new();
    for (name, value) in files {
        digest.update(name);
        digest.update([0]);
        digest.update(value);
    }
    crate::storage::hex(&digest.finalize())
}

// The deletion and mutation journeys require a privileged host. Check the
// inputs for both in the ordinary workspace suite, before either can run
// against a stale reconstruction of the historical bundle.
#[test]
fn public_sign_in_fixture_matches_the_reviewed_bundle() {
    let files = crate::automation_test_support::public_sign_in_v1();
    let proofs = files
        .iter()
        .map(|(path, bytes)| {
            assert!(matches!(source_kind(path), Some(SourceKind::PublicAuthV1)));
            let file = SourceKind::PublicAuthV1.proof(false, bytes).unwrap();
            (path.as_os_str().as_bytes(), file)
        })
        .collect::<Vec<_>>();
    assert_eq!(proofs.len(), 48);
    assert_eq!(
        bundle_digest(proofs.iter().map(|(name, file)| (*name, file.digest()))),
        AUTH_V1_CONTENT
    );
}

/// Only exact regular stage-zero entries matching HEAD can become source
/// exceptions. Neither a tracked name nor a clean status is sufficient.
pub(super) fn observe(
    path: &Path,
    head: &str,
    staged: &[u8],
    published: bool,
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
            && (kind != SourceKind::PublicAuthV1 || *mode == b"100644")
            && candidates.insert(name, (*mode, *object, kind)).is_some()
        {
            return Err(blocked("checkout_index_unverified"));
        }
    }
    let auth_objects = candidates.iter().filter_map(|(name, (_, oid, kind))| {
        (*kind == SourceKind::PublicAuthV1).then_some((*name, *oid))
    });
    if !published
        || !matches!(
            bundle_digest(auth_objects).as_str(),
            AUTH_V1_GIT_SHA1 | AUTH_V1_GIT_SHA256
        )
    {
        candidates.retain(|_, (_, _, kind)| *kind != SourceKind::PublicAuthV1);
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
    let mut auth_files = BTreeMap::new();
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
                probe.slice.take_operation()?;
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
            let file = Path::new(std::ffi::OsStr::from_bytes(name)).to_path_buf();
            if *kind == SourceKind::PublicAuthV1 {
                auth_files.insert(file, proof.clone());
            } else {
                scope.insert(file, proof.clone());
            }
        }
    }
    if bundle_digest(
        auth_files
            .iter()
            .map(|(path, file)| (path.as_os_str().as_bytes(), file.digest())),
    ) == AUTH_V1_CONTENT
    {
        for (path, file) in auth_files {
            scope.required_files.insert(path.clone());
            scope.insert(path, file);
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
