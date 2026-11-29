//! Ephemeral, exact committed-source exceptions for checkout removal only.
//! Generic storage cleanup and ignored-file review do not obtain this proof.
// Only Linux consumes this proof through native no-follow traversal. Other
// platforms retain the unsupported snapshot/removal stubs.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Default)]
pub(crate) struct SourceScope {
    files: BTreeMap<PathBuf, SourceFile>,
    directories: BTreeSet<PathBuf>,
}

#[derive(Clone)]
pub(crate) struct SourceFile {
    executable: bool,
    length: u64,
    sha256: [u8; 32],
}

impl SourceFile {
    pub(crate) fn length(&self) -> u64 {
        self.length
    }

    pub(crate) fn matches(&self, mode: u32, length: u64, sha256: &[u8]) -> bool {
        (mode & 0o111 != 0) == self.executable && length == self.length && sha256 == self.sha256
    }
}

impl SourceScope {
    pub(crate) fn candidate(path: &Path) -> bool {
        source_kind(path).is_some()
    }

    // Caller must first establish that this exact regular blob and mode occur
    // in both HEAD and stage zero. Status alone cannot prove working bytes.
    pub(crate) fn insert(&mut self, path: PathBuf, executable: bool, contents: &[u8]) {
        let Some(package_config) = source_kind(&path) else {
            return;
        };
        if package_config && !boolean_package_config(contents) {
            return;
        }
        self.files.insert(
            path.clone(),
            SourceFile {
                executable,
                length: contents.len() as u64,
                sha256: Sha256::digest(contents).into(),
            },
        );
        for ancestor in path.ancestors().skip(1) {
            if !ancestor.as_os_str().is_empty() {
                self.directories.insert(ancestor.to_path_buf());
            }
        }
    }

    pub(crate) fn file(&self, path: &Path) -> Option<&SourceFile> {
        self.files.get(path)
    }

    pub(crate) fn directory(&self, path: &Path) -> bool {
        self.directories.contains(path)
    }
}

fn source_kind(path: &Path) -> Option<bool> {
    let parts = path
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if parts.as_slice() == [".npmrc"] {
        return Some(true);
    }
    // A protected metadata name never becomes source merely by being tracked.
    if parts.iter().any(|part| {
        super::fs::protected_metadata_name(part.as_ref())
            || matches!(
                *part,
                ".git"
                    | ".devcoordinator"
                    | "private"
                    | "chat"
                    | "chats"
                    | "chat-history"
                    | "chat_history"
                    | "conversations"
            )
    }) {
        return None;
    }
    let frontend = match parts.as_slice() {
        ["frontend", rest @ ..] | ["retirement", _, "frontend", rest @ ..] => rest,
        _ => return None,
    };
    if let ["messages", locale, file] = frontend {
        let locale = locale.split('-').all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphabetic())
        });
        let name = file.strip_suffix(".json")?;
        return (locale
            && !matches!(name, "inbox" | "credentials" | "sessions" | "conversations")
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then_some(false);
    }
    let route = match frontend {
        ["src", "app", rest @ ..] | ["app", rest @ ..] => rest,
        _ => return None,
    };
    let (file, directories) = route.split_last()?;
    if !directories.contains(&"messages") {
        return None;
    }
    let (stem, extension) = file.rsplit_once('.')?;
    ((extension == "css")
        || (matches!(extension, "ts" | "tsx" | "js" | "jsx")
            && matches!(
                stem,
                "page"
                    | "layout"
                    | "template"
                    | "loading"
                    | "error"
                    | "global-error"
                    | "not-found"
                    | "default"
                    | "route"
            )))
    .then_some(false)
}

fn boolean_package_config(contents: &[u8]) -> bool {
    // GitProbe already enforces its bounded blob output. Whitespace alone
    // does not need an additional content-size classification rule.
    let Ok(text) = std::str::from_utf8(contents) else {
        return false;
    };
    let mut keys = BTreeSet::new();
    for line in text.split('\n') {
        let line = line.trim_matches(|character: char| character.is_ascii_whitespace());
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        let key = key.trim_matches(|character: char| character.is_ascii_whitespace());
        let value = value.trim_matches(|character: char| character.is_ascii_whitespace());
        if !matches!(key, "auto-install-peers" | "strict-peer-dependencies")
            || !matches!(value, "true" | "false")
            || !keys.insert(key)
        {
            return false;
        }
    }
    keys.len() == 2
}
