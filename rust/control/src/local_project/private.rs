//! Only the non-root CLI uses these file handles. No path, directory entry,
//! product output, numeric identity or raw filesystem error leaves this module.
use super::{Generation, LIMITS, MAX_BYTES, MAX_FILES, refuse, uid, valid_target};
use devcoordinator2_api::ProtocolError;
use rustix::fs::{self, Dir, Mode, OFlags, ResolveFlags};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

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
    let mut bytes = vec![];
    file.take(limit + 1)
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
        let owner = uid()?;
        if !valid_target(target) {
            return Err(refuse());
        }
        let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(refuse)?);
        let profiles = home.join(".config/devcoordinator2/local-project");
        let profile_path = profiles.join(format!("{target}.json"));
        let file = absolute(&profile_path, OFlags::empty())?;
        let profile_stamp = stamp(&file)?;
        if profile_stamp.5 & 0o077 != 0 {
            return Err(refuse());
        }
        let profile: Profile =
            serde_json::from_slice(&small_file(&file, 8192)?).map_err(|_| refuse())?;
        if profile.version != 1
            || profile.limitations != LIMITS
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
            return Err(refuse());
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
        let client = absolute(&profile.client, OFlags::empty())?;
        let m = meta(&client)?;
        if !m.is_file()
            || m.nlink() != 1
            || (m.uid() != 0 && m.uid() != owner)
            || m.mode() & 0o6022 != 0
            || m.mode() & 0o111 == 0
            || m.len() > MAX_BYTES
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
        let result = Self {
            release_id: profile.release_id,
            root,
            client,
            project_path: profile.project,
            profile_path,
            profile_stamp,
            client_path: profile.client,
            client_stamp: identity(&m),
            product_digest: crate::storage::hex(&hash.finalize()),
        };
        result.unchanged_bindings()?;
        Ok(result)
    }

    pub(super) fn unchanged_bindings(&self) -> Result<()> {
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

    pub(super) fn measure(&self) -> Result<Generation> {
        self.unchanged_bindings()?;
        let mut entries = BTreeMap::new();
        let owner = uid()?;
        collect(&self.root, "", owner, &mut entries)?;
        let mut generation = Sha256::new();
        generation.update(b"devcoordinator2-project-v1\0");
        let mut physical = Sha256::new();
        physical.update(b"devcoordinator2-private-identity-v1\0");
        physical.update(serde_json::to_vec(&self.client_stamp).map_err(|_| refuse())?);
        let mut files = 0u32;
        let mut bytes = 0u64;
        let mut buffer = [0; 65536];
        for (name, initial) in &entries {
            physical.update(serde_json::to_vec(&(name, initial)).map_err(|_| refuse())?);
            if name.is_empty() || initial.5 & libc::S_IFMT == libc::S_IFDIR {
                continue;
            }
            files += 1;
            bytes = bytes.checked_add(initial.2).ok_or_else(refuse)?;
            if files > MAX_FILES || bytes > MAX_BYTES {
                return Err(refuse());
            }
            let mut input = beneath(&self.root, name.as_ref(), OFlags::empty())?;
            if stamp(&input)? != *initial || same(&self.client, &input)? {
                return Err(refuse());
            }
            generation.update((name.len() as u32).to_be_bytes());
            generation.update(name.as_bytes());
            generation.update(initial.2.to_be_bytes());
            let mut remaining = initial.2;
            while remaining != 0 {
                let count = remaining.min(buffer.len() as u64) as usize;
                input
                    .read_exact(&mut buffer[..count])
                    .map_err(|_| refuse())?;
                if remaining == initial.2
                    && [b"\x7fELF".as_slice(), b"#!", b"MZ"]
                        .iter()
                        .any(|header| buffer[..count].starts_with(header))
                {
                    return Err(refuse());
                }
                generation.update(&buffer[..count]);
                remaining -= count as u64;
            }
            if stamp(&input)? != *initial {
                return Err(refuse());
            }
        }
        let mut current = BTreeMap::new();
        collect(&self.root, "", owner, &mut current)?;
        self.unchanged_bindings()?;
        if current != entries {
            return Err(refuse());
        }
        Ok(Generation {
            files,
            bytes,
            generation_sha256: crate::storage::hex(&generation.finalize()),
            identity_sha256: crate::storage::hex(&physical.finalize()),
            client_sha256: self.product_digest.clone(),
        })
    }
}

fn collect(
    root: &File,
    prefix: &str,
    owner: u32,
    entries: &mut BTreeMap<String, Stamp>,
) -> Result<()> {
    let initial = stamp(root)?;
    entries.insert(prefix.to_owned(), initial);
    let mut dir = Dir::read_from(root).map_err(|_| refuse())?;
    for entry in &mut dir {
        let entry = entry.map_err(|_| refuse())?;
        let name = entry.file_name().to_str().map_err(|_| refuse())?;
        if matches!(name, "." | "..") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with('.')
            || lower.contains('\\')
            || lower.chars().any(char::is_control)
            || crate::storage::fs::protected_metadata_name(lower.as_ref())
            || matches!(
                Path::new(&lower).extension().and_then(|e| e.to_str()),
                Some("exe" | "cmd" | "bat" | "com" | "sh" | "ps1" | "pem" | "key" | "p12" | "pfx")
            )
        {
            return Err(refuse());
        }
        let relative = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if relative.len() > 1024 || relative.split('/').count() > 32 || entries.len() > 8192 {
            return Err(refuse());
        }
        let child = beneath(root, name.as_ref(), OFlags::PATH)?;
        let m = meta(&child)?;
        if m.uid() != owner || m.mode() & 0o6022 != 0 {
            return Err(refuse());
        }
        if m.is_dir() {
            let dir = beneath(root, name.as_ref(), OFlags::DIRECTORY)?;
            if stamp(&dir)? != identity(&m) {
                return Err(refuse());
            }
            collect(&dir, &relative, owner, entries)?;
        } else if m.is_file() && m.nlink() == 1 && m.mode() & 0o111 == 0 {
            entries.insert(relative, identity(&m));
        } else {
            return Err(refuse());
        }
    }
    if initial != stamp(root)? {
        return Err(refuse());
    }
    Ok(())
}
