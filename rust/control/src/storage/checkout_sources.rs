//! Ephemeral, exact committed-source exceptions for checkout removal only.
//! Generic storage cleanup and ignored-file review do not obtain this proof.
// Only Linux consumes this proof through native no-follow traversal. Other
// platforms retain the unsupported snapshot/removal stubs.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Default)]
pub(crate) struct SourceScope {
    files: BTreeMap<PathBuf, SourceFile>,
    directories: BTreeSet<PathBuf>,
    /// A public resource bundle is valid only when every file, including its
    /// manifest, is present as a single-link regular file in the checkout.
    pub(crate) required_files: BTreeSet<PathBuf>,
    terminal_owner: Option<u32>,
    reviewed: BTreeMap<PathBuf, ReviewedEntryIdentity>,
    retained_links: BTreeMap<PathBuf, Vec<u8>>,
    pub(crate) manual_losses: BTreeSet<&'static str>,
    pub(crate) log_guard:
        Option<std::sync::Arc<devcoordinator2_executor_core::log_query::ReviewedLogTree>>,
    /// A protected service log directory Git could not enumerate as the project owner.
    pub(crate) opaque_log_owner: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReviewedEntryIdentity {
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mode: u32,
    pub(crate) length: u64,
}
impl From<&std::fs::Metadata> for ReviewedEntryIdentity {
    fn from(st: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: st.dev(),
            inode: st.ino(),
            uid: st.uid(),
            gid: st.gid(),
            mode: st.mode(),
            length: st.len(),
        }
    }
}
#[cfg(target_os = "linux")]
impl From<&rustix::fs::Stat> for ReviewedEntryIdentity {
    fn from(st: &rustix::fs::Stat) -> Self {
        Self {
            device: st.st_dev,
            inode: st.st_ino,
            uid: st.st_uid,
            gid: st.st_gid,
            mode: st.st_mode,
            length: st.st_size as u64,
        }
    }
}
#[derive(Clone)]
pub(crate) struct SourceFile {
    owner: Option<u32>,
    executable: bool,
    length: u64,
    sha256: [u8; 32],
}

impl SourceFile {
    pub(crate) fn digest(&self) -> &[u8] {
        &self.sha256
    }

    pub(crate) fn length(&self) -> u64 {
        self.length
    }

    pub(crate) fn matches(&self, uid: u32, mode: u32, length: u64, sha256: &[u8]) -> bool {
        self.owner.is_none_or(|owner| owner == uid)
            && (mode & 0o111 != 0) == self.executable
            && length == self.length
            && sha256 == self.sha256
    }
}

impl SourceScope {
    /// Only entries with independent custody enter this path. Keep existing
    /// non-executable and credential checks for all other source proofs.
    pub(crate) fn retained_file(
        &mut self,
        path: PathBuf,
        identity: ReviewedEntryIdentity,
        sha256: [u8; 32],
    ) {
        self.reviewed.insert(path.clone(), identity);
        self.required_files.insert(path.clone());
        self.files.insert(
            path,
            SourceFile {
                owner: Some(identity.uid),
                executable: identity.mode & 0o111 != 0,
                length: identity.length,
                sha256,
            },
        );
    }

    pub(crate) fn retained_link(
        &mut self,
        path: PathBuf,
        identity: ReviewedEntryIdentity,
        target: Vec<u8>,
    ) {
        self.reviewed.insert(path.clone(), identity);
        self.retained_links.insert(path, target);
    }

    pub(crate) fn link_target(&self, path: &Path) -> Option<&[u8]> {
        self.retained_links.get(path).map(Vec::as_slice)
    }

    pub(crate) fn allow_reviewed_entry(
        &mut self,
        path: PathBuf,
        identity: ReviewedEntryIdentity,
        sha256: Option<[u8; 32]>,
    ) {
        self.reviewed.insert(path.clone(), identity);
        if let Some(sha256) = sha256 {
            self.files.insert(
                path,
                SourceFile {
                    owner: Some(identity.uid),
                    executable: false,
                    length: identity.length,
                    sha256,
                },
            );
        } else {
            self.directories.insert(path);
        }
    }

    pub(crate) fn reviewed_identity(
        &self,
        path: &Path,
        identity: ReviewedEntryIdentity,
    ) -> Option<bool> {
        self.reviewed
            .get(path)
            .map(|expected| *expected == identity)
    }

    pub(crate) fn insert(&mut self, path: PathBuf, proof: SourceFile) {
        self.files.insert(path.clone(), proof);
        for ancestor in path.ancestors().skip(1) {
            if !ancestor.as_os_str().is_empty() {
                self.directories.insert(ancestor.to_path_buf());
            }
        }
    }

    pub(crate) fn file(&self, path: &Path) -> Option<&SourceFile> {
        self.files.get(path)
    }

    pub(crate) fn allow_terminal_directory(&mut self, path: PathBuf, owner: u32) {
        self.terminal_owner = Some(owner);
        self.directories.insert(path);
    }

    pub(crate) fn allow_terminal_file(
        &mut self,
        path: PathBuf,
        owner: u32,
        length: u64,
        sha256: [u8; 32],
    ) {
        self.insert(
            path,
            SourceFile {
                owner: Some(owner),
                executable: false,
                length,
                sha256,
            },
        );
    }

    pub(crate) fn directory(&self, path: &Path, uid: u32) -> bool {
        self.directories.contains(path)
            && (!path.starts_with(".devcoordinator/test/current")
                || self.terminal_owner == Some(uid))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SourceKind {
    RouteOrMessages,
    PackageConfig,
    LocaleCatalog,
    PublicAuthV1,
}

impl SourceKind {
    pub(crate) fn blob_limit(self) -> usize {
        match self {
            Self::LocaleCatalog => 1024 * 1024,
            _ => crate::repository::PROCESS_OUTPUT_CAP,
        }
    }

    // Only the exact regular blob and mode shared by stage zero and HEAD
    // are eligible. The no-follow filesystem scan separately checks its bytes.
    pub(crate) fn proof(self, executable: bool, contents: &[u8]) -> Option<SourceFile> {
        match self {
            Self::PackageConfig if !boolean_package_config(contents) => return None,
            Self::LocaleCatalog if executable || !namespaced_translations(contents) => return None,
            _ => {}
        }
        Some(SourceFile {
            owner: None,
            executable,
            length: contents.len() as u64,
            sha256: Sha256::digest(contents).into(),
        })
    }
}

// Two- or three-letter languages optionally followed by a region or script,
// as in en, fil, fr-CA and sr-Cyrl. Other message filenames remain protected.
static CATALOG_FILENAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[a-z]{2,3}(?:-(?:[A-Z]{2}|[A-Z][a-z]{3}))?\.json\z")
        .expect("static locale catalog pattern")
});

pub(crate) fn source_kind(path: &Path) -> Option<SourceKind> {
    let parts = path
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if parts.as_slice() == [".npmrc"] {
        return Some(SourceKind::PackageConfig);
    }
    // Candidates only. The entire published bundle must match a reviewed
    // object list before any of these blobs can be read for a proof.
    if matches!(
        parts.as_slice(),
        ["console", "locales", "manifest.json"] | ["console", "locales", _, "auth.json"]
    ) {
        return Some(SourceKind::PublicAuthV1);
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
    if let ["locales", "messages", file] = parts.as_slice() {
        return CATALOG_FILENAME
            .is_match(file)
            .then_some(SourceKind::LocaleCatalog);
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
        .then_some(SourceKind::RouteOrMessages);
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
    .then_some(SourceKind::RouteOrMessages)
}

fn namespaced_translations(contents: &[u8]) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_-]+)+\z")
            .expect("static translation key pattern")
    });
    serde_json::from_slice::<BTreeMap<String, String>>(contents)
        .is_ok_and(|messages| !messages.is_empty() && messages.keys().all(|key| KEY.is_match(key)))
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
