//! Persistent bind at the native path. Only exact, root-owned unit files are
//! reusable. The pre-existing migration units belong to the host, not to us.
use rustix::fs::{self as unix, AtFlags, Mode, OFlags};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{Result, conflict, private_child, trusted};
use crate::metrics_source::run_bounded;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    New,
    Pending,
    Coordinator,
    Host,
}

pub(super) struct Unit {
    pub name: String,
    file: PathBuf,
    link: PathBuf,
    wanted: PathBuf,
    text: String,
}

fn command(program: &str, args: &[&str]) -> Result<String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let result = run_bounded(Path::new(program), &args, Duration::from_secs(60))
        .filter(|o| o.status.success() && !o.truncated)
        .ok_or_else(|| conflict("deployment mount manager operation failed"))?;
    String::from_utf8(result.stdout)
        .map(|s| s.trim().to_owned())
        .map_err(|_| conflict("deployment mount manager returned an invalid response"))
}

fn literal(path: &Path) -> Result<&str> {
    // Unit syntax interprets escapes, specifiers and line breaks. These are
    // installation paths, never commands or interpolated repository strings.
    path.to_str()
        .filter(|s| {
            path.is_absolute()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
        })
        .ok_or_else(|| conflict("unsupported deployment storage path"))
}

pub(super) fn name(native: &Path) -> Result<String> {
    let name = command(
        "/usr/bin/systemd-escape",
        &["--path", "--suffix=mount", literal(native)?],
    )?;
    if !name.ends_with(".mount") || name.contains('/') || name.len() > 255 {
        return Err(conflict("invalid deployment mount unit name"));
    }
    Ok(name)
}

fn owned_file(path: &Path, expected: Option<&str>) -> Result<String> {
    let file = File::from(unix::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let st = file.metadata()?;
    if !st.is_file()
        || st.uid() != 0
        || st.nlink() != 1
        || st.mode() & 0o022 != 0
        || st.len() > 8192
    {
        return Err(conflict("untrusted deployment mount configuration"));
    }
    let mut text = String::new();
    file.take(8193).read_to_string(&mut text)?;
    if text.len() > 8192 || expected.is_some_and(|s| text != s) {
        return Err(conflict("deployment mount definition changed"));
    }
    Ok(text)
}

fn link_matches(path: &Path, target: &Path) -> Result<bool> {
    match fs::read_link(path) {
        Ok(link) if path.parent().unwrap().join(&link) == target => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(conflict("unexpected deployment mount link")),
    }
}

impl Unit {
    pub fn new(native: &Path, backing: &Path) -> Result<Self> {
        let name = name(native)?;
        let system = Path::new("/etc/systemd/system");
        let file = native.parent().unwrap().join(".mount-units").join(&name);
        let link = system.join(&name);
        let wanted = system.join("local-fs.target.wants").join(&name);
        let before = if native.starts_with("/var/lib/devcoordinator2/deployments") {
            "Before=devcoordinator2.service\n"
        } else {
            ""
        };
        let from = literal(backing)?;
        let to = literal(native)?;
        let text = format!(
            "[Unit]\nDescription=DevCoordinator deployment storage\nRequiresMountsFor={from}\n{before}[Mount]\nWhat={from}\nWhere={to}\nType=none\nOptions=bind,nosuid\n[Install]\nWantedBy=local-fs.target\n"
        );
        Ok(Self {
            name,
            file,
            link,
            wanted,
            text,
        })
    }

    /// Expected deterministic recipe; this is not historical authenticity proof.
    #[cfg(target_os = "linux")]
    pub(super) fn recipe_sha256(&self) -> String {
        crate::storage::hash(self.text.as_bytes())
    }

    pub fn owner(&self) -> Result<Owner> {
        if let Some(dir) = super::directory(self.file.parent().unwrap())? {
            trusted(&dir)?;
            if self.file.try_exists()? || self.file.is_symlink() {
                owned_file(&self.file, Some(&self.text))?;
                let direct = link_matches(&self.link, &self.file)?;
                let boot = link_matches(&self.wanted, &self.file)?;
                return Ok(if direct && boot {
                    Owner::Coordinator
                } else {
                    Owner::Pending
                });
            }
        }
        if self.link.try_exists()? {
            let text = owned_file(&self.link, None)?;
            if self
                .text
                .lines()
                .filter(|l| {
                    l.starts_with("Where=") || l.starts_with("What=") || l.starts_with("Options=")
                })
                .all(|l| text.lines().any(|other| other == l))
                && self.wanted.canonicalize()? == self.link
            {
                return Ok(Owner::Host);
            }
            return Err(conflict(
                "existing deployment mount has a different backing",
            ));
        }
        if self.link.is_symlink() || self.wanted.is_symlink() || self.wanted.try_exists()? {
            return Err(conflict("deployment mount has an unresolved boot link"));
        }
        Ok(Owner::New)
    }

    /// The exact, durable recipe is the retry marker. A crash during enable
    /// leaves either this file alone or some of its expected boot links.
    pub fn stage(&self, parent: &File) -> Result<()> {
        let store = private_child(parent, ".mount-units")?;
        let mut f = tempfile::NamedTempFile::new_in(self.file.parent().unwrap())?;
        f.write_all(self.text.as_bytes())?;
        f.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        f.as_file().sync_all()?;
        f.persist_noclobber(&self.file).map_err(|e| e.error)?;
        store.sync_all()?;
        parent.sync_all()
    }

    pub fn enable(&self) -> Result<()> {
        if !matches!(self.owner()?, Owner::Pending | Owner::Coordinator) {
            return Err(conflict(
                "deployment mount no longer belongs to the Coordinator",
            ));
        }
        command(
            "/usr/bin/systemctl",
            &[
                "--no-ask-password",
                "enable",
                "--now",
                self.file.to_str().unwrap(),
            ],
        )?;
        if self.owner()? != Owner::Coordinator {
            return Err(conflict("deployment mount was not enabled persistently"));
        }
        Ok(())
    }

    pub fn disable(&self) -> Result<()> {
        if self.owner()? != Owner::Coordinator {
            return Err(conflict("cannot disable an externally managed mount"));
        }
        command(
            "/usr/bin/systemctl",
            &["--no-ask-password", "disable", "--now", &self.name],
        )?;
        if link_matches(&self.link, &self.file)? || link_matches(&self.wanted, &self.file)? {
            return Err(conflict("deployment mount links remain after disable"));
        }
        // Keep the authenticated recipe until backing cleanup succeeds. An
        // interrupted removal remains Pending and can be reapplied safely.
        owned_file(&self.file, Some(&self.text))?;
        Ok(())
    }

    pub fn retire(&self) -> Result<()> {
        if self.owner()? != Owner::Pending
            || link_matches(&self.link, &self.file)?
            || link_matches(&self.wanted, &self.file)?
        {
            return Err(conflict(
                "cannot retire an active or externally managed mount",
            ));
        }
        let store = super::directory(self.file.parent().unwrap())?
            .ok_or_else(|| conflict("deployment mount store disappeared"))?;
        trusted(&store)?;
        owned_file(&self.file, Some(&self.text))?;
        unix::unlinkat(&store, self.name.as_str(), AtFlags::empty())?;
        store.sync_all()
    }
}

pub(super) fn mount_id(dir: &File) -> Result<String> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd()))?;
    let id = info
        .lines()
        .find_map(|s| s.strip_prefix("mnt_id:").map(str::trim))
        .ok_or_else(|| conflict("deployment mount identity unavailable"))?;
    Ok(id.to_owned())
}

/// A service mount namespace may show more than one kernel entry at the
/// same path. Verify the one selected by the actual open directory handle.
pub(super) fn visible(native: &Path, dir: &File) -> Result<bool> {
    let id = mount_id(dir)?;
    let table = fs::read_to_string("/proc/self/mountinfo")?;
    let row = table
        .lines()
        .find(|line| line.split_ascii_whitespace().next() == Some(id.as_str()))
        .ok_or_else(|| conflict("deployment mount changed during verification"))?;
    let mut fields = row.split_ascii_whitespace();
    let target = fields
        .nth(4)
        .ok_or_else(|| conflict("missing deployment mount path"))?;
    if Path::new(&crate::storage::fs::unescape_mount(target)) != native {
        return Ok(false);
    }
    if !fields
        .next()
        .is_some_and(|s| s.split(',').any(|v| v == "nosuid"))
    {
        return Err(conflict("deployment mount is missing nosuid"));
    }
    Ok(true)
}
