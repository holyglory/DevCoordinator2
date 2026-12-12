//! An explicitly reviewed Corepack/pnpm cache from the same historical test.
//! A four-file proof grants no general exception to protected scratch contents.
use super::{CURRENT, ReviewedEntryIdentity, SourceScope, read_bound, sha256_hex, timestamp};
use rustix::fs::{Dir, Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

const V8: &str = "11.3.244.8-node.38";
const COREPACK: &str = "/usr/share/nodejs/corepack/dist/corepack.js";
const PNPM: &str = ".cache/node/corepack/pnpm/9.15.4";
const HEADER: &[u8] = &[0xcc, 0x05, 0xde, 0xc0];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    tree_sha256: String,
    verification_sha256: String,
}

fn open_dir(parent: &File, name: &str) -> Option<File> {
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()
    .map(File::from)
}

fn names(dir: &File) -> Option<BTreeSet<String>> {
    let mut result = BTreeSet::new();
    for entry in Dir::read_from(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name().to_str().ok()?;
        if name != "." && name != ".." && (!result.insert(name.to_owned()) || result.len() > 4) {
            return None;
        }
    }
    Some(result)
}

fn escaped(path: &str) -> String {
    path.replace('z', "zZ")
        .replace('\\', "zB")
        .replace(':', "zC")
        .replace('/', "zS")
}

fn approved_segment_count(map: &[u8], blob: &[u8], home_pnpm: &Path) -> Option<usize> {
    let values = serde_json::from_slice::<BTreeMap<String, (String, usize, usize)>>(map).ok()?;
    if values.is_empty() || values.len() > 128 {
        return None;
    }
    let mut ranges = Vec::new();
    for (path, (source_sha1, begin, end)) in values {
        let path = Path::new(&path);
        if !path.is_absolute()
            || path
                .components()
                .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
            || !(path.starts_with("/usr/share/nodejs") || path.starts_with(home_pnpm))
            || !matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("js" | "cjs")
            )
            || source_sha1.len() != 40
            || !source_sha1
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return None;
        }
        let segment = blob.get(begin..end)?;
        if !segment.starts_with(HEADER) {
            return None;
        }
        ranges.push((begin, end));
    }
    let count = ranges.len();
    ranges.sort_unstable();
    let mut next = 0;
    for (begin, end) in ranges {
        if next != begin {
            return None;
        }
        next = end;
    }
    (next == blob.len()).then_some(count)
}

// Rebuild the versioned verification receipt from this exact set of bytes.
#[derive(Serialize)]
struct VerifiedPair {
    name: String,
    map_sha256: String,
    blob_sha256: String,
    cache: &'static str,
    segments: usize,
    accepted: usize,
    bytes: usize,
}

#[derive(Serialize)]
struct CompilerReceipt {
    v8: &'static str,
    files: u8,
    package_source_and_whole_blob_coverage: bool,
    pairs: Vec<VerifiedPair>,
    modules_executed: u8,
}

impl CompilerReceipt {
    fn sha256(mut pairs: Vec<VerifiedPair>) -> Option<String> {
        pairs.sort_by(|a, b| a.name.cmp(&b.name));
        let receipt = Self {
            v8: V8,
            files: 4,
            package_source_and_whole_blob_coverage: true,
            pairs,
            modules_executed: 0,
        };
        let mut bytes = serde_json::to_vec(&receipt).ok()?;
        bytes.push(b'\n');
        Some(crate::storage::hash(&bytes))
    }
}

struct Entry {
    relative: String,
    metadata: Metadata,
    digest: Option<[u8; 32]>,
}

impl Entry {
    fn append(&self, hash: &mut Sha256) {
        let s = &self.metadata;
        let digest = self
            .digest
            .as_ref()
            .map(|d| crate::storage::hex(d))
            .unwrap_or_else(|| "-".into());
        hash.update(format!(
            "{}\0{} {} {} {} {} {} {} {} {}\n",
            self.relative,
            s.dev(),
            s.ino(),
            s.mode(),
            s.uid(),
            s.gid(),
            s.len(),
            timestamp(s.mtime(), s.mtime_nsec()),
            timestamp(s.ctime(), s.ctime_nsec()),
            digest
        ));
    }
}

impl Review {
    pub(super) fn include(
        &self,
        scope: &mut SourceScope,
        current: &File,
        owner: u32,
        group: u32,
        cutoff_ms: u64,
    ) -> Option<()> {
        if !sha256_hex(&self.tree_sha256) || !sha256_hex(&self.verification_sha256) {
            return None;
        }
        let home = crate::usage::user_record(owner).ok()?.home;
        let home_pnpm = Path::new(&home).join(PNPM);
        let tools = [
            escaped(COREPACK),
            escaped(home_pnpm.join("bin/pnpm.cjs").to_str()?),
        ];
        let mut dir = open_dir(current, "scratch")?;
        let device = dir.metadata().ok()?.dev();
        let safe = |s: &Metadata, mode: u32| {
            s.uid() == owner
                && s.gid() == group
                && s.dev() == device
                && s.mode() & 0o7777 == mode
                && u64::try_from(s.mtime())
                    .is_ok_and(|seconds| seconds.saturating_mul(1000) < cutoff_ms)
        };
        let mut relative = String::new();
        let mut entries = Vec::new();
        for part in [format!("v8-compile-cache-{owner}"), "x64".into(), V8.into()] {
            if !relative.is_empty() {
                if names(&dir)? != BTreeSet::from([part.clone()]) {
                    return None;
                }
                relative.push('/');
            }
            relative.push_str(&part);
            dir = open_dir(&dir, &part)?;
            let metadata = dir.metadata().ok()?;
            if !safe(&metadata, 0o700) {
                return None;
            }
            entries.push(Entry {
                relative: relative.clone(),
                metadata,
                digest: None,
            });
        }
        let expected = tools
            .iter()
            .flat_map(|t| [format!("{t}.BLOB"), format!("{t}.MAP")])
            .collect::<BTreeSet<_>>();
        if names(&dir)? != expected {
            return None;
        }
        let mut files = Vec::new();
        let mut pairs = Vec::new();
        for tool in tools {
            let map_name = format!("{tool}.MAP");
            let blob_name = format!("{tool}.BLOB");
            let (map_st, map) = read_bound(&dir, &map_name, 64 * 1024, |s| safe(s, 0o600))?;
            let (blob_st, blob) =
                read_bound(&dir, &blob_name, 4 * 1024 * 1024, |s| safe(s, 0o600))?;
            let segments = approved_segment_count(&map, &blob, &home_pnpm)?;
            pairs.push(VerifiedPair {
                name: map_name.clone(),
                map_sha256: crate::storage::hash(&map),
                blob_sha256: crate::storage::hash(&blob),
                cache: if tool.ends_with(".cjs") { "cjs" } else { "js" },
                segments,
                accepted: segments,
                bytes: blob.len(),
            });
            for (name, metadata, bytes) in [(map_name, map_st, map), (blob_name, blob_st, blob)] {
                files.push(Entry {
                    relative: format!("{relative}/{name}"),
                    metadata,
                    digest: Some(Sha256::digest(&bytes).into()),
                });
            }
        }
        if CompilerReceipt::sha256(pairs)? != self.verification_sha256 {
            return None;
        }
        files.sort_by(|a, b| a.relative.cmp(&b.relative));
        entries.append(&mut files);
        let mut digest = Sha256::new();
        digest.update(b"devcoordinator-reviewed-v8-cache-v1\0");
        for entry in &entries {
            entry.append(&mut digest);
        }
        if crate::storage::hex(&digest.finalize()) != self.tree_sha256 {
            return None;
        }
        let root = Path::new(CURRENT).join("scratch");
        for entry in entries {
            scope.allow_reviewed_entry(
                root.join(entry.relative),
                ReviewedEntryIdentity::from(&entry.metadata),
                entry.digest,
            );
        }
        scope
            .manual_losses
            .insert("reviewed_package_manager_bytecode");
        Some(())
    }
}
