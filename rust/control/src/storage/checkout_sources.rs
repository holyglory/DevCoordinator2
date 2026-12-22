//! Ephemeral, exact committed-source exceptions for checkout removal only.
//! Generic storage cleanup and ignored-file review do not obtain this proof.
// Only Linux consumes this proof through native no-follow traversal. Other
// platforms retain the unsupported snapshot/removal stubs.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Default)]
pub(crate) struct SourceScope {
    files: BTreeMap<PathBuf, SourceFile>,
    directories: BTreeSet<PathBuf>,
    /// Every file supporting a source proof, including a bundle manifest,
    /// must remain a single-link regular file in the checkout.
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

    pub(crate) fn insert_required(&mut self, path: PathBuf, proof: SourceFile) {
        self.required_files.insert(path.clone());
        self.insert(path, proof);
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
    AppRoute,
    Stylesheet,
    PackageConfig,
    LocaleCatalog,
    ModuleCatalog,
    ReviewedResource,
}

#[derive(Clone)]
pub(crate) struct ProvenBlob {
    pub(crate) file: SourceFile,
    pub(crate) catalog: Option<CatalogFingerprint>,
}

#[derive(Clone)]
pub(crate) struct CatalogFingerprint {
    pub(crate) keys: [u8; 32],
    pub(crate) translations: [u8; 32],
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
    pub(crate) fn proof(self, executable: bool, contents: &[u8]) -> Option<ProvenBlob> {
        let mut catalog = None;
        let valid = match self {
            Self::PackageConfig => boolean_package_config(contents),
            Self::LocaleCatalog | Self::ModuleCatalog => {
                catalog = Some(translations(contents, self == Self::LocaleCatalog)?);
                !executable
            }
            Self::AppRoute | Self::Stylesheet => application_source(self, contents),
            // Only the reviewed inventory can admit this class. Never inspect
            // the structure, keys or values of protected authentication files.
            Self::ReviewedResource => !executable,
        };
        valid.then(|| ProvenBlob {
            catalog,
            file: SourceFile {
                owner: None,
                executable,
                length: contents.len() as u64,
                sha256: Sha256::digest(contents).into(),
            },
        })
    }
}

// Two- or three-letter languages optionally followed by a region or script,
// as in en, fil, fr-CA and sr-Cyrl. Other message filenames remain protected.
static LOCALE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[a-z]{2,3}(?:-(?:[A-Z]{2}|[A-Z][a-z]{3}))?\z")
        .expect("static locale catalog pattern")
});

/// The reviewed member names are relative to the bundle, never to a particular
/// checkout. The caller must compare the complete group before reading blobs.
pub(crate) fn bundle_root(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    match path.file_name()?.to_str()? {
        "manifest.json" => Some(parent),
        "auth.json" => parent.parent(),
        _ => None,
    }
}

pub(crate) fn source_kind(path: &Path) -> Option<SourceKind> {
    if path == Path::new(".npmrc") {
        return Some(SourceKind::PackageConfig);
    }
    let relative = path.to_str()?;
    if !matches!(path.file_name()?.to_str()?, "auth.json" | "manifest.json")
        && !relative.split('/').any(|part| part == "messages")
    {
        return None;
    }
    let parts = relative.split('/').collect::<Vec<_>>();
    let (&file, directories) = parts.split_last()?;
    // A source proof grants traversal of its parents, so never allow it to
    // cross private state or to grant access to a second messages directory.
    if directories.iter().any(|part| {
        part.is_empty()
            || part.starts_with('.')
            || (*part != "messages" && private_identifier(part))
            || super::fs::protected_metadata_name(part.to_ascii_lowercase().as_ref())
    }) {
        return None;
    }
    let Some(messages) = directories.iter().position(|part| *part == "messages") else {
        return bundle_root(path).map(|_| SourceKind::ReviewedResource);
    };
    if directories[messages + 1..].contains(&"messages")
        || super::fs::protected_metadata_name(file.to_ascii_lowercase().as_ref())
    {
        return None;
    }
    if directories == ["locales", "messages"] {
        return LOCALE
            .is_match(file.strip_suffix(".json")?)
            .then_some(SourceKind::LocaleCatalog);
    }
    if let [locale] = &directories[messages + 1..]
        && let Some(name) = file.strip_suffix(".json")
    {
        return (LOCALE.is_match(locale)
            && !private_identifier(name)
            && !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then_some(SourceKind::ModuleCatalog);
    }
    if !directories[..messages].contains(&"app") {
        return None;
    }
    let (stem, extension) = file.rsplit_once('.')?;
    match extension {
        "css" if !stem.is_empty() && (stem == "messages" || !private_identifier(stem)) => {
            Some(SourceKind::Stylesheet)
        }
        "ts" | "tsx" | "js" | "jsx"
            if matches!(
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
            ) =>
        {
            Some(SourceKind::AppRoute)
        }
        _ => None,
    }
}

fn private_identifier(identifier: &str) -> bool {
    let lower = identifier.to_ascii_lowercase();
    lower
        .split('.')
        .any(|key| matches!(key, "api-key" | "api_key"))
        || lower
            .split(['.', '-', '_', '[', ']', '(', ')', '@'])
            .any(|segment| {
                matches!(
                    segment,
                    "private"
                        | "inbox"
                        | "credential"
                        | "credentials"
                        | "session"
                        | "sessions"
                        | "conversation"
                        | "conversations"
                        | "chat"
                        | "chats"
                        | "messages"
                        | "token"
                        | "accesstoken"
                        | "refreshtoken"
                        | "apikey"
                        | "password"
                        | "secret"
                        | "secrets"
                        | "clientsecret"
                        | "privatekey"
                )
            })
}

// A source extension is not proof of a module. Ignore comments and quoted
// text before checking for App Router exports or a stylesheet declaration.
// This is a conservative format check, never an evaluator for repository code.
fn application_source(kind: SourceKind, contents: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(contents) else {
        return false;
    };
    if text.contains('\0') {
        return false;
    }
    static NON_CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s)/\*.*?(?:\*/|\z)|//[^\n]*",
            r#"|"(?:\\.|[^"\\])*(?:"|\z)"#,
            r"|'(?:\\.|[^'\\])*(?:'|\z)",
            r"|\x60(?:\\.|[^\x60\\])*(?:\x60|\z)",
        ))
        .expect("static source comment and literal pattern")
    });
    let code = NON_CODE.replace_all(text, " ");
    if kind == SourceKind::Stylesheet {
        return code.split_once('{').is_some_and(|(selector, rules)| {
            !selector.trim().is_empty() && rules.contains(':') && rules.contains('}')
        });
    }
    static EXPORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[ \t]*export\s+(?:",
            r"default\s+(?:(?:async\s+)?function\b|class\b|[\w$]+\s*[;(]|\([^)]*\)\s*=>)",
            r"|\{[^}]*\b(?:default|GET|HEAD|POST|PUT|DELETE|PATCH|OPTIONS)\b[^}]*\}",
            r"|(?:async\s+)?(?:function|const)\s+(?:GET|HEAD|POST|PUT|DELETE|PATCH|OPTIONS)\s*[(=])",
        )).expect("static App Router module pattern")
    });
    EXPORT.is_match(&code)
}

// A module filename supplies its namespace. Standalone catalogs need it on
// every message ID. Parse each entry once without collapsing duplicate keys.
fn translations(contents: &[u8], require_namespace: bool) -> Option<CatalogFingerprint> {
    use serde::de::{Deserializer, MapAccess, Visitor};

    struct Translations(bool);
    impl<'de> Visitor<'de> for Translations {
        type Value = Option<CatalogFingerprint>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a flat map of translation identifiers to strings")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            static KEY: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"\A[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_-]+)*\z")
                    .expect("static translation key pattern")
            });
            let mut entries = BTreeMap::new();
            let (mut addressed, mut payload) = (false, false);
            while let Some((key, value)) = map.next_entry::<String, String>()? {
                // A flat chat envelope can also be a map of strings.
                for part in key.to_ascii_lowercase().split(['.', '-', '_']) {
                    addressed |= matches!(
                        part,
                        "from" | "sender" | "senderid" | "recipient" | "to" | "author"
                    );
                    payload |= matches!(part, "body" | "text" | "content" | "message" | "payload");
                }
                if !KEY.is_match(&key)
                    || (self.0 && !key.contains('.'))
                    || private_identifier(&key)
                    || (addressed && payload)
                    || entries
                        .insert(key, Sha256::digest(value.as_bytes()))
                        .is_some()
                {
                    return Ok(None);
                }
            }
            if entries.is_empty() {
                return Ok(None);
            }
            // Compare actual keys and translated strings independently of
            // JSON whitespace, member order and escape spelling.
            let mut keys = Sha256::new();
            let mut translations = Sha256::new();
            for (key, value) in entries {
                keys.update(key.as_bytes());
                keys.update([0]);
                translations.update(value);
            }
            Ok(Some(CatalogFingerprint {
                keys: keys.finalize().into(),
                translations: translations.finalize().into(),
            }))
        }
    }
    let mut json = serde_json::Deserializer::from_slice(contents);
    let catalog = json.deserialize_map(Translations(require_namespace)).ok()?;
    json.end().ok()?;
    catalog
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
