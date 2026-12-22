use super::*;
use crate::storage::checkout_sources::{
    ProvenBlob, SourceFile, SourceKind, SourceScope, bundle_root, source_kind,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

// The cursor revisits earlier entries between native steps. Keep their
// content proofs so catalogs are read, parsed and hashed only once per pass.
pub(super) type Proofs = BTreeMap<(String, SourceKind, bool), Option<ProvenBlob>>;

// Reviewed data belongs to the verifier, never to the checkout being removed.
// Each row pins one complete bundle by the SHA-256 of three ordered lists:
// Git SHA-1 object names, Git SHA-256 object names, and raw file SHA-256s.
// Sort the member names as bytes, relative to their common resource root.
const REVIEWED_BUNDLES: &str = include_str!("reviewed_source_bundles.txt");
type Bundle<'a> = BTreeMap<&'a [u8], &'a str>;

fn bundle_digest<'a>(files: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> String {
    let mut digest = Sha256::new();
    for (name, value) in files {
        digest.update(name);
        digest.update([0]);
        digest.update(value);
    }
    crate::storage::hex(&digest.finalize())
}

fn reviewed_content(bundle: &Bundle<'_>) -> Option<&'static str> {
    let digest = bundle_digest(bundle.iter().map(|(name, oid)| (*name, oid.as_bytes())));
    REVIEWED_BUNDLES.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (sha1, sha256, content) = (fields.next()?, fields.next()?, fields.next()?);
        (fields.next().is_none() && (digest == sha1 || digest == sha256)).then_some(content)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Blob<'a> {
    object: &'a str,
    kind: SourceKind,
    executable: bool,
}

impl Blob<'_> {
    fn proof(
        self,
        path: &Path,
        context: &Context,
        probe: &mut GitProbe,
    ) -> Result<Option<ProvenBlob>, ProtocolError> {
        let key = (self.object.to_owned(), self.kind, self.executable);
        if let Some(proof) = probe.source_proofs.get(&key) {
            return Ok(proof.clone());
        }
        probe.slice.take_operation()?;
        // Never follow a local replacement for a published object. Discard
        // raw bytes immediately. Unreadable or truncated blobs stay protected.
        let proof = git_bytes_with_stderr_limit(
            path,
            &["--no-replace-objects", "cat-file", "blob", self.object],
            context,
            Some(self.kind.blob_limit()),
        )
        .ok()
        .filter(|(_, stderr)| stderr.is_empty())
        .and_then(|(stdout, _)| self.kind.proof(self.executable, &stdout));
        probe.source_proofs.insert(key, proof.clone());
        Ok(proof)
    }
}

#[derive(Default)]
struct Inventory<'a> {
    ordinary: BTreeMap<&'a Path, Blob<'a>>,
    bundles: BTreeMap<&'a Path, Bundle<'a>>,
}

/// Classify names only. Check both inventories in full before opening any
/// protected resource, including when a staged edit appears to fix HEAD.
fn inventory(bytes: &[u8], index: bool, published: bool) -> Result<Inventory<'_>, ProtocolError> {
    let mut result = Inventory::default();
    for row in bytes.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
        let (fields, name) = split(row)?;
        let file = Path::new(OsStr::from_bytes(name));
        let Some(kind) = source_kind(file) else {
            continue;
        };
        if !published && kind != SourceKind::PackageConfig {
            continue;
        }
        let fields = fields.split(|byte| *byte == b' ').collect::<Vec<_>>();
        let entry = match fields.as_slice() {
            [mode, object, b"0"] if index => Some((*mode, *object)),
            [mode, b"blob", object] if !index => Some((*mode, *object)),
            _ => None,
        };
        let blob = entry.and_then(|(mode, object)| {
            let object = std::str::from_utf8(object).ok()?;
            (matches!(mode, b"100644" | b"100755") && oid(object)).then_some(Blob {
                object,
                kind,
                executable: mode == b"100755",
            })
        });
        if kind == SourceKind::ReviewedResource {
            let root =
                bundle_root(file).ok_or_else(|| blocked("checkout_source_tree_unverified"))?;
            let relative = file
                .strip_prefix(root)
                .map_err(|_| blocked("checkout_source_tree_unverified"))?;
            // Include invalid and extra members in the comparison. Dropping
            // them here could accidentally leave an otherwise valid bundle.
            let object = blob.filter(|b| !b.executable).map_or("", |b| b.object);
            let bundle = result.bundles.entry(root).or_default();
            if bundle
                .insert(relative.as_os_str().as_bytes(), object)
                .is_some()
            {
                return Err(blocked("checkout_source_tree_unverified"));
            }
        } else if let Some(blob) = blob
            && result.ordinary.insert(file, blob).is_some()
        {
            return Err(blocked("checkout_index_unverified"));
        }
    }
    Ok(result)
}

fn app_root(file: &Path) -> Option<&Path> {
    let messages = file
        .ancestors()
        .find(|parent| parent.ends_with("messages"))?;
    let package = messages
        .ancestors()
        .find(|parent| parent.ends_with("app"))?
        .parent()?;
    if package.ends_with("src") {
        package.parent()
    } else {
        Some(package)
    }
}

#[derive(Default)]
struct LocalizedModule<'a> {
    languages: BTreeSet<&'a str>,
    translations: BTreeSet<[u8; 32]>,
    files: Vec<(&'a Path, SourceFile)>,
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
    let mut scope = SourceScope::default();
    let index = inventory(staged, true, published)?;
    let bundles = index
        .bundles
        .into_iter()
        .filter_map(|(root, files)| Some((root, reviewed_content(&files)?, files)))
        .collect::<Vec<_>>();
    if index.ordinary.is_empty() && bundles.is_empty() {
        return Ok(scope);
    }
    let tree = probe.observed(
        path,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            head,
        ],
        context,
        "checkout_source_tree_unverified",
    )?;
    let committed = inventory(&tree, false, published)?;
    let mut apps = BTreeSet::new();
    let mut route_directories = BTreeSet::new();
    let mut companions = Vec::new();
    for (file, blob) in index.ordinary {
        if committed.ordinary.get(file) != Some(&blob) {
            continue;
        }
        if matches!(
            blob.kind,
            SourceKind::ModuleCatalog | SourceKind::Stylesheet
        ) {
            companions.push((file, blob));
            continue;
        }
        if let Some(proof) = blob.proof(path, context, probe)? {
            if blob.kind == SourceKind::AppRoute
                && let Some(root) = app_root(file)
            {
                apps.insert(root);
                route_directories.extend(file.parent());
            }
            scope.insert_required(file.to_owned(), proof.file);
        }
    }
    let mut modules = BTreeMap::<_, LocalizedModule<'_>>::new();
    for (file, blob) in companions {
        let Some(parent) = file.parent() else {
            continue;
        };
        if blob.kind == SourceKind::Stylesheet {
            if route_directories.contains(parent)
                && let Some(proof) = blob.proof(path, context, probe)?
            {
                scope.insert_required(file.to_owned(), proof.file);
            }
            continue;
        }
        let Some(proof) = blob.proof(path, context, probe)? else {
            continue;
        };
        let (Some(messages), Some(locale), Some(name), Some(catalog)) = (
            parent.parent(),
            parent.file_name().and_then(OsStr::to_str),
            file.file_name(),
            proof.catalog,
        ) else {
            continue;
        };
        if messages.parent().is_some_and(|root| apps.contains(root)) {
            scope.insert_required(file.to_owned(), proof.file);
            continue;
        }
        // A standalone module needs independent localization evidence inside
        // this exact package. Regional variants or reformatted copies alone
        // cannot establish a second translation.
        let group = modules.entry((messages, name, catalog.keys)).or_default();
        group
            .languages
            .insert(locale.split('-').next().unwrap_or_default());
        group.translations.insert(catalog.translations);
        group.files.push((file, proof.file));
    }
    for group in modules.into_values() {
        if group.languages.len() > 1 && group.translations.len() > 1 {
            for (file, proof) in group.files {
                scope.insert_required(file.to_owned(), proof);
            }
        }
    }
    for (root, expected, files) in bundles {
        if committed.bundles.get(root) != Some(&files) {
            continue;
        }
        let mut proofs = Vec::with_capacity(files.len());
        for (name, object) in files {
            let blob = Blob {
                object,
                kind: SourceKind::ReviewedResource,
                executable: false,
            };
            if let Some(proof) = blob.proof(path, context, probe)? {
                proofs.push((name, proof.file));
            }
        }
        if bundle_digest(proofs.iter().map(|(name, file)| (*name, file.digest()))) == expected {
            for (name, proof) in proofs {
                let file = root.join(OsStr::from_bytes(name));
                scope.insert_required(file, proof);
            }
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

// The privileged journeys use this immutable fixture. Verify both Git
// formats and the independent byte proof in the ordinary workspace suite.
#[test]
fn public_sign_in_fixture_matches_the_reviewed_bundle() {
    use sha1::Digest as _;
    let files = crate::automation_test_support::public_sign_in_v1();
    let mut git1 = BTreeMap::new();
    let mut git256 = BTreeMap::new();
    let mut contents = BTreeMap::new();
    for (file, bytes) in &files {
        assert!(matches!(
            source_kind(file),
            Some(SourceKind::ReviewedResource)
        ));
        let name = file
            .strip_prefix(bundle_root(file).unwrap())
            .unwrap()
            .as_os_str()
            .as_bytes();
        let mut object = format!("blob {}\0", bytes.len()).into_bytes();
        object.extend_from_slice(bytes);
        git1.insert(name, crate::storage::hex(&sha1::Sha1::digest(&object)));
        git256.insert(name, crate::storage::hex(&Sha256::digest(&object)));
        contents.insert(name, Sha256::digest(bytes));
    }
    let expected = bundle_digest(
        contents
            .iter()
            .map(|(name, bytes)| (*name, bytes.as_slice())),
    );
    assert_eq!(contents.len(), 48);
    for objects in [git1, git256] {
        let mut bundle: Bundle<'_> = objects
            .iter()
            .map(|(name, oid)| (*name, oid.as_str()))
            .collect();
        assert_eq!(reviewed_content(&bundle), Some(expected.as_str()));
        bundle.remove(b"manifest.json".as_slice());
        assert_eq!(reviewed_content(&bundle), None);
    }
}
