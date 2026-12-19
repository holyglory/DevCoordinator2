//! Only the non-root CLI uses these file handles. No path, directory entry,
//! product output, numeric identity or raw filesystem error leaves this module.
use super::{
    Generation, LIMITS, MAX_BYTES, MAX_FILES, MAX_SECONDS, reason, refuse, uid, valid_target,
};
use devcoordinator2_api::ProtocolError;
use rustix::fs::{self, Dir, Mode, OFlags, ResolveFlags};
use serde::{Deserialize, Serialize};
use sha1::Digest as _;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

mod git;

type Result<T> = std::result::Result<T, ProtocolError>;
const OPEN: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOFOLLOW);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    version: u8,
    release_id: String,
    source_root: PathBuf,
    project: PathBuf,
    client: PathBuf,
    limitations: [String; 4],
    #[serde(default, deserialize_with = "present")]
    runtime_files: Option<Vec<String>>,
    #[serde(default)]
    limits: Limits,
    #[serde(default, deserialize_with = "present")]
    children: Option<Vec<ChildProfile>>,
    #[serde(default, deserialize_with = "present")]
    client_sha256: Option<String>,
}

// Never treat an explicit null as a missing field.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildProfile {
    project: PathBuf,
    #[serde(default, deserialize_with = "present")]
    runtime_files: Option<Vec<String>>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Limits {
    max_files: u32,
    max_bytes: u64,
    max_pack_bytes: u64,
    pub(super) client_timeout_seconds: u64,
    pub(super) recheck_timeout_seconds: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: 4096,
            max_bytes: 1 << 30,
            max_pack_bytes: 256 << 20,
            client_timeout_seconds: 60,
            recheck_timeout_seconds: 60,
        }
    }
}

impl Limits {
    fn validate(&self) -> Result<()> {
        if !(1..=MAX_FILES).contains(&self.max_files)
            || !(1..=MAX_BYTES).contains(&self.max_bytes)
            || !(1..=(2 << 30)).contains(&self.max_pack_bytes)
            || !(1..=MAX_SECONDS).contains(&self.client_timeout_seconds)
            || !(1..=MAX_SECONDS).contains(&self.recheck_timeout_seconds)
        {
            return Err(reason(
                "The profile has an invalid file, byte or time budget.",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Cost {
    pub(super) files: u32,
    pub(super) bytes: u64,
    pub(super) pack_bytes: u64,
}

pub(super) struct Child {
    path: PathBuf,
    pub(super) root: File,
    runtime: Option<Runtime>,
}

impl Child {
    pub(super) fn version(&self) -> u8 {
        if self.runtime.is_some() { 2 } else { 1 }
    }
}

struct Runtime {
    files: BTreeSet<String>,
    dirs: BTreeSet<String>,
    git: File,
}

struct Snapshot {
    content: [u8; 32],
    design: [u8; 32],
    revision: Option<String>,
    registration: Option<[u8; 32]>,
    physical: [u8; 32],
    files: u32,
    bytes: u64,
}

impl Snapshot {
    fn generation(&self) -> [u8; 32] {
        match &self.revision {
            Some(id) => Sha256::new()
                .chain_update(b"devcoordinator2-project-v2\0")
                .chain_update(id.as_bytes())
                .chain_update([0])
                .chain_update(self.content)
                .finalize()
                .into(),
            None => self.content,
        }
    }
}

impl Runtime {
    fn new(root: &File, names: Vec<String>) -> Result<Self> {
        let mut files = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        for name in names {
            if name.split('/').next() == Some(".git")
                || name.contains(['*', '?', '[', ']', '\0'])
                || name.len() > 1024
                || name.split('/').count() > 32
                || name.split('/').any(|part| matches!(part, "" | "." | ".."))
                || dirs.contains(&name)
            {
                return Err(refuse());
            }
            for parent in Path::new(&name).ancestors().skip(1) {
                let part = parent.to_str().ok_or_else(refuse)?;
                if files.contains(part) {
                    return Err(refuse());
                }
                if !part.is_empty() {
                    dirs.insert(part.to_owned());
                }
            }
            if !files.insert(name) {
                return Err(refuse());
            }
        }
        let git = beneath(root, ".git".as_ref(), OFlags::DIRECTORY)?;
        Ok(Self { files, dirs, git })
    }

    fn contains(&self, path: &OsStr, directory: bool) -> Result<bool> {
        let Some(name) = path.to_str() else {
            return Ok(false);
        };
        let file = self.files.contains(name);
        let dir = self.dirs.contains(name);
        // Listing a file never exempts a directory or vice versa.
        if (directory && file) || (!directory && dir) {
            return Err(refuse());
        }
        Ok(file || dir)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Measurement {
    pub(super) generation: Generation,
    pub(super) design: [u8; 32],
    pub(super) registration: Option<[u8; 32]>,
    pub(super) children_identity: Option<[u8; 32]>,
}

fn absolute(path: &Path, flags: OFlags) -> Result<File> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(refuse());
    }
    fs::openat2(
        fs::CWD,
        path,
        OPEN | flags,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map(File::from)
    .map_err(|_| refuse())
}

pub(super) fn beneath(root: &File, path: &Path, flags: OFlags) -> Result<File> {
    let open = if flags == OFlags::PATH {
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW
    } else {
        OPEN | flags
    };
    fs::openat2(
        root,
        path,
        open,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH | ResolveFlags::NO_XDEV,
    )
    .map(File::from)
    .map_err(|_| refuse())
}

pub(super) fn output(root: &Path, relative: &str) -> Result<File> {
    let path = Path::new(relative);
    if relative.is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(refuse());
    }
    beneath(&absolute(root, OFlags::DIRECTORY)?, path, OFlags::DIRECTORY)
}

fn meta(file: &File) -> Result<std::fs::Metadata> {
    file.metadata().map_err(|_| refuse())
}

pub(super) fn small_file(file: &File, limit: u64) -> Result<Vec<u8>> {
    let before = meta(file)?;
    if !before.is_file() || before.nlink() != 1 || before.len() > limit || before.uid() != uid()? {
        return Err(refuse());
    }
    let len = usize::try_from(before.len()).map_err(|_| refuse())?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len.checked_add(1).ok_or_else(refuse)?)
        .map_err(|_| reason("There is insufficient memory to read a private project file."))?;
    file.take(before.len() + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refuse())?;
    if bytes.len() as u64 != before.len() || stamp(file)? != identity(&before) {
        return Err(refuse());
    }
    Ok(bytes)
}

type Stamp = (u64, u64, u64, i64, i64, u32);
fn identity(m: &std::fs::Metadata) -> Stamp {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
        m.mode(),
    )
}
fn stamp(f: &File) -> Result<Stamp> {
    Ok(identity(&meta(f)?))
}
fn same(a: &File, b: &File) -> Result<bool> {
    let a = meta(a)?;
    let b = meta(b)?;
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

fn disjoint(root: &File, other: &Path) -> Result<()> {
    for parent in other.ancestors().skip(1) {
        if same(root, &absolute(parent, OFlags::DIRECTORY)?)? {
            return Err(refuse());
        }
    }
    Ok(())
}

pub(super) struct PrivateProject {
    pub(super) version: u8,
    pub(super) limits: Limits,
    pub(super) children: Vec<Child>,
    runtime: Option<Runtime>,
    pub(super) release_id: String,
    pub(super) root: File,
    pub(super) client: File,
    project_path: PathBuf,
    profile_path: PathBuf,
    profile_stamp: Stamp,
    client_path: PathBuf,
    client_stamp: Stamp,
    product_digest: String,
}

impl PrivateProject {
    pub(super) fn open(target: &str, worktree: &Path) -> Result<Self> {
        Self::open_inner(target, worktree).map_err(|error| {
            let setup = if error.message == refuse().message {
                reason("Check the owner profile, source checkout, project permissions and client.")
            } else {
                error
            };
            super::phase_error("setup", setup)
        })
    }

    fn open_inner(target: &str, worktree: &Path) -> Result<Self> {
        let owner = uid()?;
        if !valid_target(target) {
            return Err(refuse());
        }
        let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(refuse)?);
        let profiles = home.join(".config/devcoordinator2/local-project");
        let profile_path = profiles.join(format!("{target}.json"));
        let file = absolute(&profile_path, OFlags::empty())
            .map_err(|_| reason("The owner profile is missing or inaccessible."))?;
        let profile_stamp = stamp(&file)?;
        if profile_stamp.5 & 0o077 != 0 {
            return Err(reason("The profile must be private to the owner."));
        }
        let profile: Profile = serde_json::from_slice(&small_file(&file, 8192)?)
            .map_err(|_| reason("Check the profile fields and their types."))?;
        profile.limits.validate()?;
        if (profile.version == 3) != profile.children.is_some()
            || profile.version == 3 && profile.client_sha256.is_none()
            || profile
                .children
                .as_ref()
                .is_some_and(|children| children.len() > 16)
        {
            return Err(reason(
                "A version 3 profile needs a pinned client and up to 16 explicit child projects.",
            ));
        }
        if profile.limitations != LIMITS
            || !(1..=128).contains(&profile.release_id.len())
            || !profile
                .release_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || profile.project.starts_with(home.join(".config"))
            || profile.client.starts_with(home.join(".config"))
            || [&profile.project, &profile.client].iter().any(|path| {
                path.components()
                    .any(|c| crate::storage::fs::protected_metadata_name(c.as_os_str()))
            })
        {
            return Err(refuse());
        }
        let root = absolute(&profile.project, OFlags::DIRECTORY)?;
        let repo = absolute(worktree, OFlags::DIRECTORY)?;
        // The same target name in another legitimate repository must not
        // grant that repository the ability to save this owner's project.
        if !same(&repo, &absolute(&profile.source_root, OFlags::DIRECTORY)?)? {
            return Err(reason("Use the checkout authorized by the owner profile."));
        }
        if meta(&root)?.uid() != owner || meta(&root)?.mode() & 0o077 != 0 || same(&root, &repo)? {
            return Err(refuse());
        }
        // Compare opened directory identities as well as preventing links.
        // Never allow the observer's private inputs to enter a retained tree.
        for other in [worktree, &profile_path, &profile.client] {
            disjoint(&root, other)?;
        }
        for other in [&profile.project, &profile_path, &profile.client] {
            disjoint(&repo, other)?;
        }
        let runtime = match (profile.version, profile.runtime_files) {
            (1, None) => None,
            (2 | 3, Some(names)) if profile_stamp.5 & 0o7777 == 0o600 => {
                Some(Runtime::new(&root, names)?)
            }
            _ => {
                return Err(reason(
                    "Check the profile version, permissions and transient file list.",
                ));
            }
        };
        let mut children: Vec<Child> = Vec::new();
        for child in profile.children.unwrap_or_default() {
            let path = child.project;
            let dir = absolute(&path, OFlags::DIRECTORY)
                .map_err(|_| reason("An authorized child project is absent or unsafe."))?;
            if path.starts_with(home.join(".config"))
                || path
                    .components()
                    .any(|c| crate::storage::fs::protected_metadata_name(c.as_os_str()))
                || meta(&dir)?.uid() != owner
                || meta(&dir)?.mode() & 0o077 != 0
                || same(&dir, &root)?
                || same(&dir, &repo)?
            {
                return Err(reason("Check child project ownership and location."));
            }
            for other in [worktree, &profile_path, &profile.client, &profile.project] {
                disjoint(&dir, other)?;
            }
            disjoint(&repo, &path)?;
            disjoint(&root, &path)?;
            for previous in &children {
                if same(&dir, &previous.root)? {
                    return Err(reason(
                        "Each authorized child must be a distinct directory.",
                    ));
                }
                disjoint(&dir, &previous.path)?;
                disjoint(&previous.root, &path)?;
            }
            let runtime = child
                .runtime_files
                .map(|names| Runtime::new(&dir, names))
                .transpose()?;
            children.push(Child {
                path,
                root: dir,
                runtime,
            });
        }
        let client = absolute(&profile.client, OFlags::empty())?;
        let m = meta(&client)?;
        if !m.is_file()
            || m.nlink() != 1
            || (m.uid() != 0 && m.uid() != owner)
            || m.mode() & 0o6022 != 0
            || m.mode() & 0o111 == 0
            || m.len() > 1 << 30
        {
            return Err(refuse());
        }
        // A pinned native product or adapter, never a project, interpreter
        // argument, shell command, or path reopened after the safety check.
        let mut reader = (&client).take(m.len() + 1);
        let mut header = [0; 4];
        reader.read_exact(&mut header).map_err(|_| refuse())?;
        if header != *b"\x7fELF" {
            return Err(refuse());
        }
        let mut hash = Sha256::new();
        hash.update(header);
        let mut buffer = [0; 65536];
        loop {
            let count = reader.read(&mut buffer).map_err(|_| refuse())?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        let product_digest = crate::storage::hex(&hash.finalize());
        if profile
            .client_sha256
            .is_some_and(|expected| expected != product_digest)
        {
            return Err(reason(
                "The client no longer matches the profile's pinned executable.",
            ));
        }
        let result = Self {
            version: profile.version,
            limits: profile.limits,
            children,
            runtime,
            release_id: profile.release_id,
            root,
            client,
            project_path: profile.project,
            profile_path,
            profile_stamp,
            client_path: profile.client,
            client_stamp: identity(&m),
            product_digest,
        };
        result.unchanged_bindings()?;
        Ok(result)
    }

    pub(super) fn unchanged_bindings(&self) -> Result<()> {
        for child in &self.children {
            if !same(&child.root, &absolute(&child.path, OFlags::DIRECTORY)?)?
                || meta(&child.root)?.uid() != uid()?
                || meta(&child.root)?.mode() & 0o077 != 0
                || (if let Some(runtime) = &child.runtime {
                    !same(
                        &runtime.git,
                        &beneath(&child.root, ".git".as_ref(), OFlags::DIRECTORY)?,
                    )?
                } else {
                    false
                })
            {
                return Err(reason("An authorized child project changed identity."));
            }
        }
        if let Some(runtime) = &self.runtime
            && !same(
                &runtime.git,
                &beneath(&self.root, ".git".as_ref(), OFlags::DIRECTORY)?,
            )?
        {
            return Err(refuse());
        }
        if !same(
            &self.root,
            &absolute(&self.project_path, OFlags::DIRECTORY)?,
        )? || meta(&self.root)?.uid() != uid()?
            || meta(&self.root)?.mode() & 0o077 != 0
            || self.profile_stamp != stamp(&absolute(&self.profile_path, OFlags::empty())?)?
            || self.client_stamp != stamp(&self.client)?
            || self.client_stamp != stamp(&absolute(&self.client_path, OFlags::empty())?)?
        {
            return Err(refuse());
        }
        Ok(())
    }

    pub(super) fn measure(&self) -> Result<Measurement> {
        self.measure_with_cost().map(|(measurement, _)| measurement)
    }

    pub(super) fn measure_with_cost(&self) -> Result<(Measurement, Cost)> {
        self.unchanged_bindings()?;
        let mut cost = Cost::default();
        let primary = self.snapshot(&self.root, self.runtime.as_ref(), &mut cost)?;
        let mut generation = Generation {
            files: primary.files,
            bytes: primary.bytes,
            generation_sha256: crate::storage::hex(&primary.generation()),
            identity_sha256: crate::storage::hex(&primary.physical),
            client_sha256: self.product_digest.clone(),
            saved_source_sha256: None,
            working_sha256: None,
            children_sha256: None,
        };
        let mut children_identity = None;
        if self.version == 3 {
            let source = Sha256::new()
                .chain_update(b"devcoordinator2-saved-source-v3\0")
                .chain_update(primary.revision.as_deref().ok_or_else(refuse)?)
                .finalize();
            let mut linked = Sha256::new().chain_update(b"devcoordinator2-children-v3\0");
            let mut identities =
                Sha256::new().chain_update(b"devcoordinator2-child-identities-v3\0");
            for child in &self.children {
                let part = self
                    .snapshot(&child.root, child.runtime.as_ref(), &mut cost)
                    .map_err(|e| super::phase_error("child measurement", e))?;
                linked.update([child.version()]);
                linked.update(part.generation());
                identities.update(part.physical);
                identities.update(part.generation());
                generation.files += part.files;
                generation.bytes += part.bytes;
            }
            let linked = linked.finalize();
            let identities: [u8; 32] = identities.finalize().into();
            children_identity = Some(identities);
            generation.saved_source_sha256 = Some(crate::storage::hex(&source));
            generation.working_sha256 = Some(crate::storage::hex(&primary.content));
            generation.children_sha256 = Some(crate::storage::hex(&linked));
            generation.generation_sha256 = crate::storage::hex(
                &Sha256::new()
                    .chain_update(b"devcoordinator2-project-v3\0")
                    .chain_update(source)
                    .chain_update(primary.content)
                    .chain_update(linked)
                    .finalize(),
            );
            generation.identity_sha256 = crate::storage::hex(
                &Sha256::new()
                    .chain_update(b"devcoordinator2-private-identity-v3\0")
                    .chain_update(primary.physical)
                    .chain_update(identities)
                    .finalize(),
            );
        }
        self.unchanged_bindings()?;
        Ok((
            Measurement {
                generation,
                design: primary.design,
                registration: primary.registration,
                children_identity,
            },
            cost,
        ))
    }

    fn snapshot(
        &self,
        root: &File,
        runtime: Option<&Runtime>,
        cost: &mut Cost,
    ) -> Result<Snapshot> {
        let mut entries = BTreeMap::new();
        let owner = uid()?;
        let max_entries = (self.limits.max_files as usize * 2).max(8192);
        collect(
            root,
            Path::new(""),
            owner,
            &mut entries,
            runtime,
            max_entries,
        )?;
        let mut content = Sha256::new();
        content.update(b"devcoordinator2-project-v1\0");
        // A commit that changes only the ignore rules is a new revision,
        // but is not evidence that the product saved the design.
        let mut design = runtime.map(|_| content.clone());
        let mut physical = Sha256::new();
        physical.update(b"devcoordinator2-private-identity-v1\0");
        physical.update(serde_json::to_vec(&self.client_stamp).map_err(|_| refuse())?);
        if let Some(runtime) = runtime {
            // The profile is part of the authority for excluding exact files.
            physical.update(
                serde_json::to_vec(&(self.profile_stamp, &runtime.files)).map_err(|_| refuse())?,
            );
        }
        let mut blobs = BTreeMap::new();
        let (mut files, mut bytes) = (0u32, 0u64);
        let mut buffer = [0; 65536];
        for (name, initial) in &entries {
            let directory = initial.5 & libc::S_IFMT == libc::S_IFDIR;
            let transient = match runtime {
                Some(r) => r.contains(name, directory)?,
                None => false,
            };
            if !transient {
                // A save can add a runtime directory and update Git's metadata.
                // Keep the exact directory identities across all three calls.
                if let Some(name) = name.to_str() {
                    if runtime.is_some() && (name.is_empty() || name == ".git") {
                        physical.update(
                            serde_json::to_vec(&(name, initial.0, initial.1, initial.5))
                                .map_err(|_| refuse())?,
                        );
                    } else {
                        physical
                            .update(serde_json::to_vec(&(name, initial)).map_err(|_| refuse())?);
                    }
                } else {
                    // Preserve old proofs for UTF-8 paths, and bind other names
                    // byte for byte without a lossy string conversion.
                    physical.update(
                        serde_json::to_vec(&(name.as_bytes(), initial)).map_err(|_| refuse())?,
                    );
                }
            }
            if directory {
                continue;
            }
            cost.files += 1;
            cost.bytes = cost.bytes.checked_add(initial.2).ok_or_else(refuse)?;
            if cost.files > self.limits.max_files || cost.bytes > self.limits.max_bytes {
                return Err(reason(
                    "The working files exceed the profile's file or byte budget.",
                ));
            }
            let mut input = beneath(root, name.as_ref(), OFlags::empty())?;
            if stamp(&input)? != *initial || same(&self.client, &input)? {
                return Err(refuse());
            }
            if transient {
                continue;
            }
            let mut blob =
                runtime.map(|_| sha1::Sha1::new().chain_update(format!("blob {}\0", initial.2)));
            let mut material = design.as_mut().filter(|_| name != ".gitignore");
            files += 1;
            bytes += initial.2;
            for hash in std::iter::once(&mut content).chain(material.as_deref_mut()) {
                hash.update((name.len() as u32).to_be_bytes());
                hash.update(name.as_bytes());
                hash.update(initial.2.to_be_bytes());
            }
            let mut remaining = initial.2;
            while remaining != 0 {
                let count = remaining.min(buffer.len() as u64) as usize;
                input
                    .read_exact(&mut buffer[..count])
                    .map_err(|_| refuse())?;
                content.update(&buffer[..count]);
                if let Some(hash) = &mut material {
                    hash.update(&buffer[..count]);
                }
                if let Some(hash) = &mut blob {
                    hash.update(&buffer[..count]);
                }
                remaining -= count as u64;
            }
            if stamp(&input)? != *initial {
                return Err(refuse());
            }
            if let Some(hash) = blob {
                blobs.insert(
                    name.clone(),
                    git::Blob::new(hash.finalize().into(), initial.5),
                );
            }
        }
        let inventory: [u8; 32] = content.finalize().into();
        let design = design
            .map(|hash| hash.finalize().into())
            .unwrap_or(inventory);
        let (revision, registration) = if runtime.is_some() {
            let (revision, binding) = git::revision(root, &blobs, &self.limits, cost).map_err(|e| {
                if e.message == refuse().message {
                    reason("The Git revision, branch, index or working files could not be verified.")
                } else {
                    e
                }
            })?;
            physical.update(binding);
            (Some(revision), Some(binding))
        } else {
            (None, None)
        };
        let mut current = BTreeMap::new();
        collect(
            root,
            Path::new(""),
            owner,
            &mut current,
            runtime,
            max_entries,
        )?;
        if current != entries {
            return Err(reason("The working files changed while being measured."));
        }
        Ok(Snapshot {
            content: inventory,
            design,
            revision,
            registration,
            physical: physical.finalize().into(),
            files,
            bytes,
        })
    }
}

fn collect(
    root: &File,
    prefix: &Path,
    owner: u32,
    entries: &mut BTreeMap<OsString, Stamp>,
    runtime: Option<&Runtime>,
    max_entries: usize,
) -> Result<()> {
    let initial = stamp(root)?;
    entries.insert(prefix.as_os_str().to_owned(), initial);
    let mut dir = Dir::read_from(root).map_err(|_| refuse())?;
    for entry in &mut dir {
        let entry = entry.map_err(|_| refuse())?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if name == "." || name == ".." {
            continue;
        }
        let relative = prefix.join(name);
        if entries.len() > max_entries {
            return Err(reason(
                "The project exceeds the directory and file entry budget.",
            ));
        }
        if relative.as_os_str().len() > 1024 || relative.components().count() > 32 {
            return Err(refuse());
        }
        let child = beneath(root, name.as_ref(), OFlags::PATH)?;
        let m = meta(&child)?;
        if m.uid() != owner || m.mode() & 0o6022 != 0 {
            return Err(refuse());
        }
        if let Some(runtime) = runtime
            && relative == Path::new(".git")
        {
            if !m.is_dir() || !same(&runtime.git, &child)? {
                return Err(refuse());
            }
            entries.insert(relative.into_os_string(), identity(&m));
            continue;
        }
        if m.is_dir() {
            let dir = beneath(root, name.as_ref(), OFlags::DIRECTORY)?;
            if stamp(&dir)? != identity(&m) {
                return Err(refuse());
            }
            collect(&dir, &relative, owner, entries, runtime, max_entries)?;
        } else if m.is_file() && m.nlink() == 1 {
            entries.insert(relative.into_os_string(), identity(&m));
        } else {
            return Err(refuse());
        }
    }
    if initial != stamp(root)? {
        return Err(refuse());
    }
    Ok(())
}
