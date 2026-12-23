//! An operator-selected local process may retain its exact cwd across a plain
//! atomic directory rename. It never acquires an exemption for files, executable
//! mappings, other processes, mounts, deployments or unenumerated observation.
use super::*;
use crate::storage;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Reader {
    request: api::RetainedCwdReader,
    owner: (u32, u32),
    image: (PathBuf, u64, u64, i64, i64),
    root: (u64, u64),
    namespace: (u64, u64),
    watches: BTreeMap<PathBuf, (u64, u64, u32, u32, u32)>,
    watch_descriptors: BTreeSet<String>,
}
fn invalid() -> ProtocolError {
    blocked(
        "the selected live reader must retain the exact cwd, executable, namespace, watches and source-free file descriptors",
    )
}
fn metadata(path: &Path) -> Result<std::fs::Metadata, ProtocolError> {
    std::fs::metadata(path).map_err(|_| invalid())
}
#[cfg(target_os = "linux")]
fn link(path: &Path) -> Result<PathBuf, ProtocolError> {
    std::fs::read_link(path).map_err(|_| invalid())
}
#[cfg(target_os = "linux")]
fn read(path: &Path) -> Result<String, ProtocolError> {
    std::fs::read_to_string(path).map_err(|_| invalid())
}
#[cfg(target_os = "linux")]
fn ident(path: &Path) -> Result<(u64, u64), ProtocolError> {
    let m = metadata(path)?;
    Ok((m.dev(), m.ino()))
}
#[cfg(target_os = "linux")]
fn entries(path: &Path, limit: usize) -> Result<Vec<PathBuf>, ProtocolError> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir(path).map_err(|_| invalid())? {
        if result.len() >= limit {
            return Err(invalid());
        }
        result.push(entry.map_err(|_| invalid())?.path());
    }
    Ok(result)
}
impl Reader {
    #[cfg(not(target_os = "linux"))]
    pub(super) fn observe(
        _: &api::RetainedCwdReader,
        _: (u32, u32),
        _: &Path,
        _: &Path,
        _: bool,
    ) -> Result<Self, ProtocolError> {
        Err(blocked(
            "retained working directory inspection requires Linux",
        ))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn observe(
        request: &api::RetainedCwdReader,
        owner: (u32, u32),
        old: &Path,
        new: &Path,
        moved: bool,
    ) -> Result<Self, ProtocolError> {
        use std::os::fd::FromRawFd;

        if request.pid <= 1
            || request.pid == std::process::id()
            || request.watched_paths.len() > 32
            || read(Path::new("/proc/sys/kernel/random/boot_id"))?.trim() != request.boot_id
        {
            return Err(invalid());
        }
        let pidfd = {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, request.pid, 0) };
            if fd < 0 {
                return Err(invalid());
            }
            unsafe { std::fs::File::from_raw_fd(fd as i32) }
        };
        let process = PathBuf::from(format!("/proc/{}", request.pid));
        let path = if moved { new } else { old };
        let stat = read(&process.join("stat"))?;
        let ticks = stat
            .rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().nth(19))
            .and_then(|v| v.parse::<u64>().ok());
        if ticks != Some(request.start_ticks)
            || link(&process.join("root"))? != Path::new("/")
            || ident(&process.join("root"))? != ident(Path::new("/"))?
            || ident(&process.join("ns/mnt"))? != ident(Path::new("/proc/1/ns/mnt"))?
            || path.canonicalize().ok().as_deref() != Some(path)
            || ident(
                &process
                    .join("root")
                    .join(path.strip_prefix("/").map_err(|_| invalid())?),
            )? != ident(path)?
        {
            return Err(invalid());
        }
        if moved
            && link(
                &process
                    .join("root")
                    .join(old.strip_prefix("/").map_err(|_| invalid())?),
            )? != new
        {
            return Err(invalid());
        }
        let image = link(&process.join("exe"))?;
        let im = metadata(&process.join("exe"))?;
        if !im.is_file()
            || image.starts_with(old)
            || image.starts_with(new)
            || image.canonicalize().ok().as_deref() != Some(&image)
            || ident(&image)? != (im.dev(), im.ino())
        {
            return Err(invalid());
        }
        let mut watches = BTreeMap::new();
        let mut expected = BTreeSet::new();
        for logical in &request.watched_paths {
            let actual = if let Ok(rel) = logical.strip_prefix(old) {
                path.join(rel)
            } else {
                logical.to_owned()
            };
            if !logical.is_absolute()
                || logical.starts_with(new)
                || actual.canonicalize().ok().as_deref() != Some(&actual)
                || logical.components().collect::<PathBuf>().as_os_str() != logical.as_os_str()
            {
                return Err(invalid());
            }
            let m = metadata(&actual)?;
            if !(m.is_dir() || m.is_file()) || m.uid() != owner.0 {
                return Err(invalid());
            }
            let encoded = (u64::from(libc::major(m.dev())) << 20) | u64::from(libc::minor(m.dev()));
            if !expected.insert((encoded, m.ino()))
                || watches
                    .insert(
                        logical.clone(),
                        (m.dev(), m.ino(), m.mode(), m.uid(), m.gid()),
                    )
                    .is_some()
            {
                return Err(invalid());
            }
        }
        let mut ids = BTreeSet::new();
        let mut descriptors = BTreeSet::new();
        for t in entries(&process.join("task"), 2048)? {
            if link(&t.join("cwd"))? != path || ident(&t.join("cwd"))? != ident(path)? {
                return Err(invalid());
            }
            let status = read(&t.join("status"))?;
            for (name, id) in [("Uid:", owner.0), ("Gid:", owner.1)] {
                let valid = status
                    .lines()
                    .find(|line| line.starts_with(name))
                    .is_some_and(|line| {
                        line.split_whitespace()
                            .skip(1)
                            .map(|v| v.parse::<u32>().ok())
                            .eq([Some(id); 4])
                    });
                if !valid {
                    return Err(invalid());
                }
            }
            for f in entries(&t.join("fd"), 16384)? {
                let target = link(&f)?;
                if target.starts_with(old) || target.starts_with(new) {
                    return Err(invalid());
                }
                let name = target.to_string_lossy();
                if name.contains("fanotify") || name.contains("io_uring") {
                    return Err(invalid());
                }
                if name == "anon_inode:inotify" {
                    let info = read(&t.join("fdinfo").join(f.file_name().ok_or_else(invalid)?))?;
                    for line in info.lines().filter(|l| l.starts_with("inotify")) {
                        let atom = |key: &str| {
                            line.split_whitespace()
                                .find_map(|f| f.strip_prefix(key))
                                .and_then(|v| u64::from_str_radix(v, 16).ok())
                                .ok_or_else(invalid)
                        };
                        let native = (atom("sdev:")?, atom("ino:")?);
                        if !expected.contains(&native) {
                            return Err(invalid());
                        }
                        ids.insert(native);
                        descriptors.insert(format!(
                            "{} {line}",
                            f.file_name().unwrap().to_string_lossy()
                        ));
                    }
                }
            }
            for line in read(&t.join("maps"))?.lines() {
                if let Some(position) = line.find('/')
                    && [old, new]
                        .iter()
                        .any(|p| Path::new(&line[position..]).starts_with(p))
                {
                    return Err(invalid());
                }
            }
        }
        if ids != expected {
            return Err(invalid());
        }
        {
            use std::os::fd::AsRawFd;
            let mut item = libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut item, 1, 0) } != 0 {
                return Err(invalid());
            }
        }
        Ok(Self {
            request: request.clone(),
            owner,
            image: (image, im.dev(), im.ino(), im.ctime(), im.ctime_nsec()),
            root: ident(path)?,
            namespace: ident(&process.join("ns/mnt"))?,
            watches,
            watch_descriptors: descriptors,
        })
    }

    pub(super) fn check(&self, old: &Path, new: &Path, moved: bool) -> Result<(), ProtocolError> {
        if Self::observe(&self.request, self.owner, old, new, moved)? != *self {
            return Err(invalid());
        }
        Ok(())
    }
}

// Keep the first released, untagged per-reader object readable in existing journals.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(super) enum Readers {
    Members { members: Vec<Member> },
    Single(Reader),
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Member {
    stationary: Option<PathBuf>,
    proof: Reader,
}

impl Readers {
    pub(super) fn capture(
        request: &api::Prepare,
        owner: (u32, u32),
        old: &Path,
        new: &Path,
        linked: &[(String, PathBuf, NativeIdentity)],
        installer: bool,
        root_operator: bool,
    ) -> Result<Option<Self>, ProtocolError> {
        if request.additional_cwd_readers.is_empty() {
            if request.retained_cwd_reader.is_some() && owner.0 == 0 {
                return Err(invalid());
            }
            return request
                .retained_cwd_reader
                .as_ref()
                .map(|r| Reader::observe(r, owner, old, new, false).map(Self::Single))
                .transpose();
        }
        if request.additional_cwd_readers.len() > 128 || owner.0 == 0 {
            return Err(invalid());
        }
        let mut members = Vec::new();
        let mut ids = BTreeSet::new();
        for (checkout, reader) in request.retained_cwd_reader.iter().map(|r| (old, r)).chain(
            request
                .additional_cwd_readers
                .iter()
                .map(|i| (i.checkout.as_path(), &i.reader)),
        ) {
            let stationary = checkout != old;
            if !ids.insert(reader.pid)
                || (stationary && (!installer || !linked.iter().any(|(_, p, _)| p == checkout)))
            {
                return Err(invalid());
            }
            let proc = PathBuf::from(format!("/proc/{}", reader.pid));
            // Root jobs may only be retained by the fenced installer or an explicit root operator.
            // All four per-thread UID/GID values and the original image, maps, fds and cwd are pinned below.
            let real = metadata(&proc)?;
            let principal = if real.uid() == 0
                && (installer || root_operator)
                && reader.watched_paths.is_empty()
            {
                (0, 0)
            } else {
                owner
            };
            let target = if stationary { checkout } else { new };
            let proof = Reader::observe(reader, principal, checkout, target, false)?;
            members.push(Member {
                stationary: stationary.then(|| checkout.to_owned()),
                proof,
            });
        }
        // A fenced installer may move the common Git directory when the
        // only remaining clients use registered stationary worktrees. Their
        // Git markers still need continuous access to the original source.
        Ok(Some(Self::Members { members }))
    }
    fn current<'a>(
        &'a self,
        old: &'a Path,
        new: &'a Path,
        moved: bool,
    ) -> Result<BTreeMap<u32, &'a Path>, ProtocolError> {
        if !cfg!(target_os = "linux") {
            return Err(blocked(
                "retained working directory inspection requires Linux",
            ));
        }
        let mut result = BTreeMap::new();
        match self {
            Self::Single(reader) => {
                reader.check(old, new, moved)?;
                result.insert(reader.request.pid, if moved { new } else { old });
            }
            Self::Members { members } => {
                for member in members {
                    // A reader may exit normally between preparation and verification. An existing or reused PID must still match its original proof.
                    match std::fs::symlink_metadata(format!("/proc/{}", member.proof.request.pid)) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => return Err(invalid()),
                        Ok(_) => {}
                    }
                    let (from, to, changed) = member
                        .stationary
                        .as_deref()
                        .map_or((old, new, moved), |stable| (stable, stable, false));
                    member.proof.check(from, to, changed)?;
                    result.insert(member.proof.request.pid, if changed { to } else { from });
                }
            }
        }
        Ok(result)
    }
    pub(super) fn check(&self, old: &Path, new: &Path, moved: bool) -> Result<(), ProtocolError> {
        self.current(old, new, moved).map(|_| ())
    }
}

pub(super) fn inactive(
    paths: &[PathBuf],
    bind: Option<&mounted::Binding>,
    old: &Path,
    new: &Path,
    moved: bool,
    reader: Option<&Readers>,
) -> Result<(), ProtocolError> {
    let Some(reader) = reader else {
        return mounted::inactive(paths, bind, old, new, moved);
    };
    if bind.is_some() {
        return Err(invalid());
    }
    let observed = reader.current(old, new, moved)?;
    storage::ensure_relocation_inactive_observing_cwd(paths, &observed)?;
    reader.check(old, new, moved)
}
