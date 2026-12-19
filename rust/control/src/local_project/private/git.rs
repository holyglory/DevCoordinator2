//! A private, read-only view of a simple local Git repository. Never run Git,
//! interpret repository settings or follow metadata into another directory.
//! SHA-1 is used only for Git's object names and index format.
use super::{
    Cost, Limits, MAX_BYTES, Result, Stamp, beneath, identity, meta, reason, refuse, small_file,
    stamp, uid,
};
use crate::storage::hex;
use rustix::fs::{Dir, OFlags};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

mod objects;
mod packs;

type Id = [u8; 20];
type Files = BTreeMap<OsString, Blob>;

#[derive(Clone, Copy)]
pub(super) struct Blob {
    id: Id,
    mode: u32,
}

impl Blob {
    pub(super) fn new(id: Id, mode: u32) -> Self {
        // Git records only the owner's execute bit for a regular file.
        Self {
            id,
            mode: if mode & 0o100 == 0 {
                0o100644
            } else {
                0o100755
            },
        }
    }
}

fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn branch(path: &str) -> bool {
    path.strip_prefix("refs/heads/").is_some_and(|name| {
        !name.starts_with('-')
            && !name.contains("..")
            && name.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && !part.ends_with('.')
                    && !part.ends_with(".lock")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
    })
}

fn tag(path: &str) -> bool {
    path.strip_prefix("refs/tags/")
        .is_some_and(|name| branch(&format!("refs/heads/{name}")))
}

fn marker(path: &str) -> bool {
    path.strip_suffix("-workspace.json").is_some_and(|slug| {
        !slug.is_empty()
            && slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    })
}

fn sample_hook(path: &str) -> bool {
    path.strip_prefix("hooks/")
        .is_some_and(|name| !name.contains('/') && name.ends_with(".sample"))
}

fn allowed(path: &str, dir: bool) -> bool {
    let ref_path = path.strip_prefix("logs/").unwrap_or(path);
    if branch(ref_path) || tag(ref_path) {
        return true;
    }
    if dir {
        matches!(
            path,
            "objects"
                | "objects/info"
                | "objects/pack"
                | "refs"
                | "refs/heads"
                | "refs/tags"
                | "logs"
                | "logs/refs"
                | "logs/refs/heads"
                | "logs/refs/tags"
                | "hooks"
                | "info"
                | "branches"
        ) || path
            .strip_prefix("objects/")
            .is_some_and(|s| lowercase_hex(s, 2))
    } else {
        matches!(
            path,
            "HEAD"
                | "index"
                | "config"
                | "COMMIT_EDITMSG"
                | "logs/HEAD"
                | "description"
                | "info/exclude"
                | "info/refs"
                | "objects/info/packs"
                | "objects/info/commit-graph"
                | "packed-refs"
        ) || sample_hook(path)
            || packs::name(path).is_some()
            || marker(path)
            || path
                .strip_prefix("objects/")
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(a, b)| lowercase_hex(a, 2) && lowercase_hex(b, 38))
    }
}

// Inventory even the metadata we do not read. No hook, redirect, link,
// lock, replacement ref or in-progress operation may silently change the view.
fn inventory(
    dir: &File,
    prefix: &str,
    owner: u32,
    entries: &mut BTreeMap<String, Stamp>,
    max_entries: usize,
) -> Result<()> {
    let initial = stamp(dir)?;
    let mut listing = Dir::read_from(dir).map_err(|_| refuse())?;
    for entry in &mut listing {
        let entry = entry.map_err(|_| refuse())?;
        let name = entry.file_name().to_str().map_err(|_| refuse())?;
        if matches!(name, "." | "..") {
            continue;
        }
        let path = format!("{prefix}{name}");
        let m = meta(&beneath(dir, name.as_ref(), OFlags::PATH)?)?;
        if entries.len() >= max_entries
            || path.len() > 1024
            || path.split('/').count() > 32
            || m.uid() != owner
            || m.mode() & 0o6022 != 0
            || !allowed(&path, m.is_dir())
            || entries.insert(path.clone(), identity(&m)).is_some()
        {
            return Err(refuse());
        }
        if m.is_dir() {
            let child = beneath(dir, name.as_ref(), OFlags::DIRECTORY)?;
            if stamp(&child)? != identity(&m) {
                return Err(refuse());
            }
            inventory(&child, &format!("{path}/"), owner, entries, max_entries)?;
        } else if !m.is_file() || m.nlink() != 1 || (m.mode() & 0o111 != 0 && !sample_hook(&path)) {
            return Err(refuse());
        }
    }
    if stamp(dir)? != initial {
        return Err(refuse());
    }
    Ok(())
}

struct Repository {
    dir: File,
    entries: BTreeMap<String, Stamp>,
    compressed: u64,
    expanded: u64,
    packs: Vec<packs::Pack>,
}

impl Repository {
    fn file(&self, path: &str) -> Result<File> {
        let expected = self.entries.get(path).ok_or_else(refuse)?;
        if expected.5 & libc::S_IFMT != libc::S_IFREG {
            return Err(refuse());
        }
        let file = beneath(&self.dir, path.as_ref(), OFlags::empty())?;
        if stamp(&file)? != *expected {
            return Err(refuse());
        }
        Ok(file)
    }

    fn text(&self, path: &str) -> Result<String> {
        String::from_utf8(small_file(&self.file(path)?, 65536)?).map_err(|_| refuse())
    }

    fn packed_head(&self, target: &str) -> Result<Option<String>> {
        if !self.entries.contains_key("packed-refs") {
            return Ok(None);
        }
        let contents = small_file(&self.file("packed-refs")?, 16 << 20)?;
        let mut refs = std::collections::BTreeSet::new();
        let mut head = None;
        let mut annotated_tag = false;
        for (index, line) in std::str::from_utf8(&contents)
            .map_err(|_| refuse())?
            .lines()
            .enumerate()
        {
            if index == 0 && line.starts_with("# pack-refs with:") {
                continue;
            }
            if let Some(peeled) = line.strip_prefix('^') {
                if !annotated_tag || !lowercase_hex(peeled, 40) {
                    return Err(refuse());
                }
                annotated_tag = false;
                continue;
            }
            let (id, name) = line.split_once(' ').ok_or_else(refuse)?;
            annotated_tag = tag(name);
            if !lowercase_hex(id, 40) || !(branch(name) || annotated_tag) || !refs.insert(name) {
                return Err(refuse());
            }
            if name == target {
                head = Some(id.to_owned());
            }
        }
        Ok(head)
    }

    fn head(&self) -> Result<(String, [u8; 32])> {
        let raw = self.text("HEAD")?;
        let target = raw
            .strip_prefix("ref: ")
            .and_then(|s| s.strip_suffix('\n'))
            .filter(|s| branch(s))
            .ok_or_else(refuse)?;
        // A post-pack commit creates a loose ref which shadows its packed tip.
        let mut head = self.packed_head(target)?;
        // The adapter owns the meaning of its registration. Bind its exact
        // file, contents and branch privately without using any path from it.
        let mut registration = None;
        for (path, metadata) in &self.entries {
            if marker(path) {
                let bytes = self.text(path)?;
                let value: serde_json::Value =
                    serde_json::from_str(&bytes).map_err(|_| refuse())?;
                let pair = value
                    .as_array()
                    .is_some_and(|p| p.len() == 2 && p.iter().all(serde_json::Value::is_object));
                if registration.is_some() || !(value.is_object() || pair) {
                    return Err(refuse());
                }
                registration = Some((path, metadata, bytes));
            } else if (branch(path) || tag(path)) && metadata.5 & libc::S_IFMT == libc::S_IFREG {
                if metadata.2 != 41 {
                    return Err(refuse());
                }
                let raw = self.text(path)?;
                let id = raw
                    .strip_suffix('\n')
                    .filter(|s| lowercase_hex(s, 40))
                    .ok_or_else(refuse)?;
                if path == target {
                    head = Some(id.to_owned());
                }
            }
        }
        let private = serde_json::to_vec(&(target, registration)).map_err(|_| refuse())?;
        Ok((
            head.ok_or_else(refuse)?,
            <sha2::Sha256 as sha2::Digest>::digest(private).into(),
        ))
    }
}

// Recognize ordinary init, identity and signing preferences without resolving
// any signing keys or commands. No includes, continuation or program settings.
fn config(raw: &str) -> Result<()> {
    let mut section = "";
    let mut format = false;
    let mut worktree = false;
    for line in raw.lines() {
        let line = line.trim_matches([' ', '\t']);
        if matches!(line, "[core]" | "[user]" | "[commit]" | "[gpg]" | "[tag]") {
            section = line;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(refuse)?;
        match (
            section,
            key.trim_end_matches([' ', '\t']),
            value.trim_start_matches([' ', '\t']),
        ) {
            ("[core]", "repositoryformatversion", "0") => format = true,
            ("[core]", "bare", "false") => worktree = true,
            ("[core]", "filemode" | "logallrefupdates", "true")
            | ("[core]", "autocrlf", "false")
            | ("[core]", "hooksPath" | "hookspath", "/dev/null") => {}
            ("[commit]" | "[tag]", "gpgsign" | "gpgSign", "true" | "false")
            | ("[gpg]", "format", "openpgp" | "ssh" | "x509") => {}
            ("[user]", "name" | "email" | "signingkey" | "signingKey", text)
                if !text.contains(['\\', '"']) && !text.chars().any(char::is_control) => {}
            _ => return Err(refuse()),
        }
    }
    if !format || !worktree {
        return Err(refuse());
    }
    Ok(())
}

// Match the complete index to a subset of the measured inventory. Untracked
// working files are still bound by the owner's generation. Never open a path
// from Git. Exact flags exclude conflicts, skip-worktree and hidden edits.
fn index<'a>(
    bytes: &'a [u8],
    measured: &Files,
    tracked: &mut Vec<(&'a [u8], Blob)>,
) -> Result<Option<&'a [u8]>> {
    if bytes.len() < 32 || &bytes[..8] != b"DIRC\0\0\0\x02" {
        return Err(refuse());
    }
    let count = u32::from_be_bytes(bytes[8..12].try_into().map_err(|_| refuse())?) as usize;
    if count > measured.len() {
        return Err(refuse());
    }
    let (data, checksum) = bytes.split_at(bytes.len() - 20);
    if &Sha1::digest(data)[..] != checksum {
        return Err(refuse());
    }
    let mut rest = &data[12..];
    for _ in 0..count {
        let flags = rest.get(60..62).ok_or_else(refuse)?;
        let len = u16::from_be_bytes([flags[0], flags[1]]) as usize;
        if !(1..=1024).contains(&len) {
            return Err(refuse());
        }
        let (entry, next) = rest
            .split_at_checked((63 + len).next_multiple_of(8))
            .ok_or_else(refuse)?;
        let name = &entry[62..62 + len];
        let blob = measured.get(OsStr::from_bytes(name)).ok_or_else(refuse)?;
        if tracked
            .last()
            .is_some_and(|(previous, _)| *previous >= name)
            || entry[24..28] != blob.mode.to_be_bytes()
            || entry[40..60] != blob.id
            || entry[62 + len..].iter().any(|b| *b != 0)
        {
            return Err(refuse());
        }
        tracked.push((name, *blob));
        rest = next;
    }
    if rest.is_empty() {
        return Ok(None);
    }
    let (header, cache) = rest.split_at_checked(8).ok_or_else(refuse)?;
    if &header[..4] != b"TREE" || header[4..] != (cache.len() as u32).to_be_bytes() {
        return Err(refuse());
    }
    Ok(Some(cache))
}

pub(super) fn revision(
    root: &File,
    measured: &Files,
    limits: &Limits,
    cost: &mut Cost,
) -> Result<(String, [u8; 32])> {
    let owner = uid()?;
    let dir = beneath(root, ".git".as_ref(), OFlags::DIRECTORY)?;
    let m = meta(&dir)?;
    if m.uid() != owner || m.mode() & 0o6022 != 0 || measured.len() > limits.max_files as usize {
        return Err(refuse());
    }
    let mut entries = BTreeMap::new();
    let max_entries = (limits.max_files as usize * 3).max(65536);
    inventory(&dir, "", owner, &mut entries, max_entries)?;
    // Include room for compression overhead, tree objects and the commit.
    let budget = limits.max_bytes + (limits.max_files as u64 * 2048).max(16 << 20);
    let mut repo = Repository {
        dir,
        entries,
        compressed: budget,
        expanded: budget,
        packs: Vec::new(),
    };
    config(&repo.text("config")?).map_err(|_| {
        reason("The Git configuration is unsupported. Check includes and command settings.")
    })?;
    let (head, binding) = repo.head()?;
    let index_bytes = small_file(
        &repo.file("index")?,
        (limits.max_files as u64 * 2048).max(8 << 20),
    )?;
    let mut files = Vec::new();
    let expected_cache = index(&index_bytes, measured, &mut files)
        .map_err(|_| reason("The Git index is unsupported or differs from the working files."))?;
    repo.packs = packs::load(&repo, limits, cost)?;
    let (tree, cache) = repo.tree(b"", &files)?;
    if expected_cache.is_some_and(|expected| expected != cache.as_slice()) {
        return Err(refuse());
    }
    repo.commit(&head, &tree)?;
    let mut current = BTreeMap::new();
    inventory(&repo.dir, "", owner, &mut current, max_entries)?;
    if current != repo.entries
        || stamp(&beneath(root, ".git".as_ref(), OFlags::DIRECTORY)?)? != identity(&m)
    {
        return Err(refuse());
    }
    Ok((head, binding))
}
