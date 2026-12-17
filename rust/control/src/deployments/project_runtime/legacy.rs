//! Operator-reviewed preservation for a failed first Compose apply (v1) and
//! an explicitly superseded, detached private process (v2 stateless, v3
//! with an exact reviewed data file that remains in its source checkout).
//! Disk contracts (also used by root_acceptance):
//! <state_dir>/deployments/.legacy-removal/<deployment_id>.json (root:root 0600)
//! <state_dir>/deployments/.legacy-removal/<deployment_id>.sha256 (same; 64 lower
//! hexadecimal SHA-256 characters plus LF, hashing the exact JSON bytes).
//! All fields below are required; unknown fields fail closed. No logs or payload
//! bytes belong in a request. Pins use Linux statx birth time, full st_mode, and
//! absolute lexical paths. `target` is null except for the exact shortcut link.
use serde::Deserialize;
use std::path::PathBuf;

#[path = "legacy/persistent.rs"]
mod persistent;
use crate::deployment_state::retained::RetainedFile;
use persistent::PersistentFile;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    deployment_id: String,
    project_id: String,
    repository_id: String,
    worktree_id: String,
    name: String,
    component: String,
    source_revision: String,
    deployment_spec_sha256: String,
    evidence: Evidence,
    #[serde(default, deserialize_with = "present")]
    handover: Option<Handover>,
    #[serde(default, deserialize_with = "present")]
    persistent_file: Option<PersistentFile>,
    parents: Vec<Pin>,
    native: Pin,
    backing: Pin,
    shortcut: Pin,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handover {
    predecessor_generation: u32,
    successors: Vec<Successor>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Successor {
    deployment_id: String,
    generation: u32,
    commit: String,
    transition_sha256: String,
    #[serde(default, deserialize_with = "present")]
    deployment_spec_sha256: Option<String>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl Request {
    fn supported_version(&self) -> bool {
        match (self.version, &self.handover, &self.persistent_file) {
            (1, None, None) => true,
            (2, Some(h), None) => h
                .successors
                .iter()
                .all(|hop| hop.deployment_spec_sha256.is_none()),
            (3, Some(h), Some(_)) => h.successors.iter().all(|hop| {
                hop.deployment_spec_sha256
                    .as_deref()
                    .is_some_and(|s| hex(s, 64))
            }),
            _ => false,
        }
    }
}

impl Handover {
    fn guard(&self, id: &str) -> io::Result<devcoordinator2_api::params::SupersededDeployment> {
        let mut seen = BTreeSet::from([id]);
        if self.predecessor_generation == 0
            || !(1..=16).contains(&self.successors.len())
            || self.successors.iter().any(|next| {
                !crate::deployments::retirement::valid_id(&next.deployment_id)
                    || !seen.insert(next.deployment_id.as_str())
                    || next.generation == 0
                    || !hex(&next.commit, 40)
                    || !hex(&next.transition_sha256, 64)
            })
        {
            return Err(conflict("invalid reviewed process handover chain"));
        }
        let last = self
            .successors
            .last()
            .ok_or_else(|| conflict("missing serving successor"))?;
        Ok(devcoordinator2_api::params::SupersededDeployment {
            expected_generation: self.predecessor_generation,
            successor_deployment_id: last.deployment_id.clone(),
            successor_generation: last.generation,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    failed_source_revision: String,
    failed_generation_commit: String,
    failed_generation_fingerprint: String,
    mount_unit: String,
    // Expected derived recipe only: no authentic historical unit bytes exist.
    mount_unit_sha256: String,
    removed_unit_lifecycle_sha256: String,
    exdev_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    path: PathBuf,
    uid: u32,
    gid: u32,
    mode: u32,
    device: u64,
    inode: u64,
    birth_seconds: i64,
    birth_nanoseconds: u32,
    #[serde(deserialize_with = "required_target")]
    target: Option<PathBuf>,
}

fn required_target<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
    Option::<PathBuf>::deserialize(d)
}

use super::{Layout, Owner, conflict, directory, protocol, same_directory, trusted, unit, vacant};
use crate::database::params;
use crate::deployments::{DeploymentTarget, Deployments, database_error, systemd_error};
use crate::docker::compose_project;
use crate::repository_config::ComponentKind;
use devcoordinator2_api::ProtocolError;
use rustix::fs::{self as unix, AtFlags, Mode, OFlags, RenameFlags, StatxFlags};
use rustix::io::Errno;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path};
use std::time::Duration;

fn sha(bytes: &[u8]) -> String {
    crate::storage::hash(bytes)
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
        && path.as_os_str().len() <= 4096
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

fn birth_time(file: &File) -> io::Result<(i64, u32)> {
    let sx = unix::statx(
        file,
        "",
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )?;
    if sx.stx_mask & StatxFlags::BTIME.bits() == 0 || sx.stx_btime.tv_nsec >= 1_000_000_000 {
        return Err(conflict(
            "legacy preservation requires filesystem birth times",
        ));
    }
    Ok((sx.stx_btime.tv_sec, sx.stx_btime.tv_nsec))
}

impl Pin {
    fn observe(&self, file: &File) -> io::Result<Self> {
        let st = file.metadata()?;
        let (birth_seconds, birth_nanoseconds) = birth_time(file)?;
        let target = if st.file_type().is_symlink() {
            Some(PathBuf::from(std::ffi::OsString::from_vec(
                unix::readlinkat(file, "", Vec::new())?.into_bytes(),
            )))
        } else {
            None
        };
        Ok(Self {
            path: self.path.clone(),
            uid: st.uid(),
            gid: st.gid(),
            mode: st.mode(),
            device: st.dev(),
            inode: st.ino(),
            birth_seconds,
            birth_nanoseconds,
            target,
        })
    }

    fn check(&self, file: &File) -> io::Result<()> {
        if !absolute(&self.path) || self.observe(file)? != *self {
            return Err(conflict("reviewed legacy file identity changed"));
        }
        Ok(())
    }
}

fn entry(parent: &File, name: &std::ffi::OsStr) -> io::Result<Option<File>> {
    match unix::openat(
        parent,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn private_read(parent: &File, name: &str, cap: usize) -> io::Result<(File, Vec<u8>)> {
    let file = File::from(unix::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != 0
        || before.gid() != 0
        || before.mode() & 0o7777 != 0o600
        || before.nlink() != 1
        || before.len() > cap as u64
    {
        return Err(conflict(
            "legacy request must be a bounded root:root 0600 regular file",
        ));
    }
    let mut bytes = vec![0; before.len() as usize];
    file.read_exact_at(&mut bytes, 0)?;
    let after = file.metadata()?;
    if (
        before.len(),
        before.mtime(),
        before.mtime_nsec(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (
        after.len(),
        after.mtime(),
        after.mtime_nsec(),
        after.ctime(),
        after.ctime_nsec(),
    ) {
        return Err(conflict("legacy request changed while being read"));
    }
    Ok((file, bytes))
}

struct Review {
    request: Request,
    digest: String,
    directory: File,
    json: File,
    sidecar: File,
}

impl Review {
    fn load(state: &Path, id: &str) -> io::Result<Option<Self>> {
        if id.len() != 17 || !id.starts_with('d') || !hex(&id[1..], 16) {
            return Err(conflict("invalid exact legacy deployment ID"));
        }
        let Some(state_dir) = directory(state)? else {
            return Ok(None);
        };
        let Some(deployments) = directory(&state.join("deployments"))? else {
            return Ok(None);
        };
        let Some(dir) = directory(&state.join("deployments/.legacy-removal"))? else {
            return Ok(None);
        };
        trusted(&state_dir)?;
        trusted(&deployments)?;
        let st = dir.metadata()?;
        if st.uid() != 0 || st.gid() != 0 || st.mode() & 0o7777 != 0o700 {
            return Err(conflict("legacy request directory must be root:root 0700"));
        }
        let json_name = format!("{id}.json");
        let pin_name = format!("{id}.sha256");
        if entry(&dir, json_name.as_ref())?.is_none() {
            if entry(&dir, pin_name.as_ref())?.is_some() {
                return Err(conflict("legacy request JSON is missing"));
            }
            return Ok(None);
        }
        let (json, bytes) = private_read(&dir, &json_name, 64 * 1024)?;
        let (sidecar, pin) = private_read(&dir, &pin_name, 65)?;
        let digest = sha(&bytes);
        if pin != format!("{digest}\n").as_bytes() {
            return Err(conflict("legacy request digest does not match"));
        }
        let request: Request = serde_json::from_slice(&bytes)
            .map_err(|_| conflict("invalid legacy preservation request"))?;
        if !request.supported_version()
            || request.deployment_id != id
            || !hex(&request.source_revision, 40)
            || request.source_revision != crate::SOURCE_COMMIT
            || !hex(&request.deployment_spec_sha256, 64)
            || !hex(&request.evidence.failed_source_revision, 40)
            || !hex(&request.evidence.failed_generation_commit, 40)
            || !hex(&request.evidence.failed_generation_fingerprint, 24)
            || !hex(&request.evidence.mount_unit_sha256, 64)
            || !hex(&request.evidence.removed_unit_lifecycle_sha256, 64)
            || !hex(&request.evidence.exdev_sha256, 64)
        {
            return Err(conflict(
                "legacy review identity, source stamp or evidence pin is invalid",
            ));
        }
        if let Some(file) = &request.persistent_file {
            let sealed = birth_time(&json)?.0.min(birth_time(&sidecar)?.0);
            file.check_observation(sealed.min(time::OffsetDateTime::now_utc().unix_timestamp()))?;
        }
        // The unchanged review is the durable proof across process interruption.
        json.sync_all()?;
        sidecar.sync_all()?;
        dir.sync_all()?;
        deployments.sync_all()?;
        Ok(Some(Self {
            request,
            digest,
            directory: dir,
            json,
            sidecar,
        }))
    }

    fn recheck(&self, state: &Path) -> io::Result<()> {
        let current = Self::load(state, &self.request.deployment_id)?
            .ok_or_else(|| conflict("legacy review disappeared"))?;
        if current.digest != self.digest
            || !same_directory(&self.directory, &current.directory)?
            || super::identity(&self.json)? != super::identity(&current.json)?
            || super::identity(&self.sidecar)? != super::identity(&current.sidecar)?
        {
            return Err(conflict("legacy review was replaced"));
        }
        Ok(())
    }
}

/// Held until ordinary removal has finished its verified runtime cleanup.
/// The immutable request and digest-derived destinations are the replay proof;
/// there is no adoption marker or authority to traverse backing contents.
pub(in crate::deployments) struct Proof {
    review: Review,
    _intermediate_guards: Vec<crate::deployments::BusyGuard>,
    project: PathBuf,
    parents: BTreeMap<PathBuf, File>,
    pub(in crate::deployments) retained: Option<RetainedFile>,
    data_file: Option<File>,
    pub(in crate::deployments) native: Option<File>,
    backing: File,
    shortcut: File,
    saved_backing: PathBuf,
    saved_shortcut: PathBuf,
}

fn location(
    pin: &Pin,
    saved: &Path,
    parents: &BTreeMap<PathBuf, File>,
) -> io::Result<(File, bool)> {
    let parent = &parents[pin
        .path
        .parent()
        .ok_or_else(|| conflict("legacy entry has no parent"))?];
    let original = entry(parent, pin.path.file_name().unwrap())?;
    let retained = entry(parent, saved.file_name().unwrap())?;
    let (file, moved) = match (original, retained) {
        (Some(file), None) => (file, false),
        (None, Some(file)) => (file, true),
        _ => {
            return Err(conflict(
                "legacy preservation destination collides or an entry is missing",
            ));
        }
    };
    pin.check(&file)?;
    Ok((file, moved))
}

impl Proof {
    fn new(review: Review, project: &Path, native: &Path, worktree: &Path) -> io::Result<Self> {
        let r = &review.request;
        let layout = Layout::new(project, native, &r.name)?;
        let shortcut_parent = project.join("deployments");
        let shortcut_name = r.shortcut.path.file_name().and_then(|n| n.to_str());
        let qualified = format!("{}-{}", r.name, r.deployment_id);
        if r.native.path != native
            || r.backing.path != layout.backing
            || r.shortcut.path.parent() != Some(shortcut_parent.as_path())
            || !matches!(shortcut_name, Some(name) if name == r.name || name == qualified)
            || r.shortcut.target.as_deref() != Some(native)
            || r.native.target.is_some()
            || r.backing.target.is_some()
            || r.native.mode & libc::S_IFMT != libc::S_IFDIR
            || r.backing.mode & libc::S_IFMT != libc::S_IFDIR
            || r.shortcut.mode & libc::S_IFMT != libc::S_IFLNK
            || r.evidence.mount_unit != layout.unit.name
            || r.evidence.mount_unit_sha256 != layout.unit.recipe_sha256()
        {
            return Err(conflict(
                "legacy review does not name this exact derived layout and recipe",
            ));
        }
        let mut expected = BTreeSet::new();
        for path in [&r.native.path, &r.backing.path, &r.shortcut.path] {
            expected.extend(path.ancestors().skip(1).map(Path::to_path_buf));
        }
        expected.extend(worktree.ancestors().map(Path::to_path_buf));
        if let Some(data) = &r.persistent_file {
            expected.extend(data.pin.path.ancestors().skip(1).map(Path::to_path_buf));
        }
        if r.parents.len() > 128
            || r.parents.iter().map(|p| &p.path).collect::<Vec<_>>()
                != expected.iter().collect::<Vec<_>>()
        {
            return Err(conflict(
                "legacy review must pin the complete sorted parent chain and worktree",
            ));
        }
        let mut parents = BTreeMap::new();
        for pin in &r.parents {
            let dir = directory(&pin.path)?
                .ok_or_else(|| conflict("reviewed legacy parent is missing"))?;
            pin.check(&dir)?;
            parents.insert(pin.path.clone(), dir);
        }
        let saved_backing = layout.backing.with_file_name(format!(
            ".dc2-preserved-{}-{}",
            r.deployment_id, review.digest
        ));
        let saved_shortcut = r.shortcut.path.with_file_name(format!(
            ".dc2-quarantined-{}-{}",
            r.deployment_id, review.digest
        ));
        let (backing, _) = location(&r.backing, &saved_backing, &parents)?;
        let (shortcut, _) = location(&r.shortcut, &saved_shortcut, &parents)?;
        let native = directory(native)?;
        let retained = review.retained(worktree)?;
        let data_file = r
            .persistent_file
            .as_ref()
            .map(|data| data.open(&parents))
            .transpose()?;
        let proof = Self {
            review,
            _intermediate_guards: vec![],
            project: project.into(),
            parents,
            retained,
            data_file,
            native,
            backing,
            shortcut,
            saved_backing,
            saved_shortcut,
        };
        proof.check_files()?;
        Ok(proof)
    }

    fn check_files(&self) -> io::Result<(bool, bool)> {
        let r = &self.review.request;
        let layout = Layout::new(&self.project, &r.native.path, &r.name)?;
        if layout.unit.owner()? != Owner::New {
            return Err(conflict(
                "legacy preservation requires all mount recipes and boot links absent",
            ));
        }
        for pin in &r.parents {
            let current =
                directory(&pin.path)?.ok_or_else(|| conflict("legacy parent disappeared"))?;
            pin.check(&current)?;
            if !same_directory(&self.parents[&pin.path], &current)? {
                return Err(conflict("legacy parent mount identity changed"));
            }
        }
        // These are protected parents, unlike the caller-owned convenience directory.
        trusted(&self.parents[r.native.path.parent().unwrap()])?;
        for parent in r.backing.path.ancestors().skip(1).take(4) {
            trusted(&self.parents[parent])?;
        }
        let (backing, back_done) = location(&r.backing, &self.saved_backing, &self.parents)?;
        let (shortcut, link_done) = location(&r.shortcut, &self.saved_shortcut, &self.parents)?;
        if (link_done && !back_done)
            || !same_directory(&self.backing, &backing)?
            || !same_directory(&self.shortcut, &shortcut)?
        {
            return Err(conflict(
                "legacy preservation order or held identities changed",
            ));
        }
        match (&self.native, directory(&r.native.path)?) {
            (Some(held), Some(current)) => {
                r.native.check(&current)?;
                if !same_directory(held, &current)? || !vacant(&current)? {
                    return Err(conflict("legacy native directory changed or is not empty"));
                }
            }
            (None, None) if back_done && link_done => {}
            _ => return Err(conflict("legacy native identity changed")),
        }
        self.check_retained_file()?;
        self.no_consumers()?;
        Ok((back_done, link_done))
    }

    fn no_consumers(&self) -> io::Result<()> {
        let r = &self.review.request;
        let mut paths = vec![
            r.native.path.clone(),
            r.backing.path.clone(),
            r.shortcut.path.clone(),
            self.saved_backing.clone(),
            self.saved_shortcut.clone(),
        ];
        let data = self.data_file.as_ref().zip(r.persistent_file.as_ref());
        if let Some((_, file)) = data {
            paths.push(file.pin.path.clone());
        }
        let table = std::fs::read_to_string("/proc/self/mountinfo")?;
        let rows: Vec<_> = table
            .lines()
            .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>())
            .collect();
        if rows.iter().any(|row| row.len() < 7) {
            return Err(conflict("legacy mount inventory is incomplete"));
        }
        // Detect nested mounts and aliases, including binds at another pathname.
        let back_parent = &self.parents[r.backing.path.parent().unwrap()];
        let logical_back = if entry(back_parent, r.backing.path.file_name().unwrap())?.is_some() {
            &r.backing.path
        } else {
            &self.saved_backing
        };
        let native_mount = self
            .native
            .as_ref()
            .unwrap_or(&self.parents[r.native.path.parent().unwrap()]);
        for (file, logical) in [
            (&self.backing, logical_back),
            (native_mount, &r.native.path),
        ]
        .into_iter()
        .chain(data.map(|(file, reviewed)| (file, &reviewed.pin.path)))
        {
            let id = unit::mount_id(file)?;
            let row = rows
                .iter()
                .find(|row| row[0] == id)
                .ok_or_else(|| conflict("legacy mount identity disappeared"))?;
            let base = PathBuf::from(crate::storage::fs::unescape_mount(row[4]));
            let relative = logical
                .strip_prefix(&base)
                .map_err(|_| conflict("legacy mount root changed"))?;
            let internal = PathBuf::from(crate::storage::fs::unescape_mount(row[3])).join(relative);
            if rows.iter().any(|other| {
                other[2] == row[2]
                    && Path::new(&crate::storage::fs::unescape_mount(other[3]))
                        .starts_with(&internal)
            }) {
                return Err(conflict("legacy storage has a mount consumer"));
            }
        }
        if rows.iter().any(|row| {
            let mount = PathBuf::from(crate::storage::fs::unescape_mount(row[4]));
            paths.iter().any(|path| mount.starts_with(path))
        }) {
            return Err(conflict("legacy storage contains a mount"));
        }
        let mut identities: BTreeSet<_> = [
            (r.backing.device, r.backing.inode),
            (r.shortcut.device, r.shortcut.inode),
            (r.native.device, r.native.inode),
        ]
        .into_iter()
        .collect();
        if let Some((_, file)) = data {
            identities.insert((file.pin.device, file.pin.inode));
        }
        if crate::storage::native::processes_reference_observing_cwd(
            &paths,
            &identities,
            &BTreeMap::new(),
        )
        .map_err(|_| conflict("legacy process inventory is incomplete"))?
        {
            return Err(conflict("legacy storage has an open consumer"));
        }
        Ok(())
    }

    fn rename(&self, pin: &Pin, saved: &Path) -> io::Result<()> {
        let parent = &self.parents[pin.path.parent().unwrap()];
        // Resolve through held parents, recheck both names, then use a single
        // collision-refusing syscall. Never follow the convenience link.
        if !location(pin, saved, &self.parents)?.1 {
            unix::renameat_with(
                parent,
                pin.path.file_name().unwrap(),
                parent,
                saved.file_name().unwrap(),
                RenameFlags::NOREPLACE,
            )?;
        }
        parent.sync_all()?;
        if !location(pin, saved, &self.parents)?.1 {
            return Err(conflict("legacy preservation rename did not persist"));
        }
        self.check_files()?;
        Ok(())
    }
}

impl Deployments {
    /// Called only with acquire_busy held, for explicit local ID / keep-data removal.
    pub(in crate::deployments) fn preserve_legacy_runtime(
        &self,
        target: &DeploymentTarget,
        allowed: bool,
        retiring: Option<&devcoordinator2_api::params::SupersededDeployment>,
    ) -> Result<Option<Proof>, ProtocolError> {
        if !allowed {
            return Ok(None);
        }
        let Some(review) =
            Review::load(&self.config.state_dir, &target.deployment_id).map_err(protocol)?
        else {
            return Ok(None);
        };
        let handover = review.request.handover.as_ref();
        let guard = handover
            .map(|h| h.guard(&target.deployment_id))
            .transpose()
            .map_err(protocol)?;
        if guard.as_ref() != retiring {
            return Err(protocol(conflict(
                "the removal request must match the reviewed handover",
            )));
        }
        let mut intermediate_guards = Vec::new();
        if let Some(handover) = handover {
            for hop in handover.successors.iter().rev().skip(1) {
                intermediate_guards.push(self.acquire_busy(&hop.deployment_id)?);
            }
        }
        let runtime = self.project_runtime(target)?;
        let project = runtime.project.ok_or_else(|| {
            protocol(conflict("legacy preservation requires one managed project"))
        })?;
        self.check_legacy_target(target, &review)?;
        let mut proof =
            Proof::new(review, &project, &runtime.native, &target.worktree).map_err(protocol)?;
        proof._intermediate_guards = intermediate_guards;
        self.recheck_legacy_runtime(target, &proof)?;
        proof
            .rename(&proof.review.request.backing, &proof.saved_backing)
            .map_err(protocol)?;
        self.recheck_legacy_runtime(target, &proof)?;
        proof
            .rename(&proof.review.request.shortcut, &proof.saved_shortcut)
            .map_err(protocol)?;
        self.recheck_legacy_runtime(target, &proof)?;
        Ok(Some(proof))
    }

    pub(in crate::deployments) fn recheck_legacy_runtime(
        &self,
        target: &DeploymentTarget,
        proof: &Proof,
    ) -> Result<(), ProtocolError> {
        proof
            .review
            .recheck(&self.config.state_dir)
            .map_err(protocol)?;
        self.check_legacy_target(target, &proof.review)?;
        let current = self.project_runtime(target)?;
        if current.project.as_ref() != Some(&proof.project)
            || current.native != proof.review.request.native.path
        {
            return Err(protocol(conflict("legacy project membership changed")));
        }
        proof.check_files().map_err(protocol)?;
        proof
            .review
            .recheck(&self.config.state_dir)
            .map_err(protocol)?;
        Ok(())
    }

    fn check_legacy_target(
        &self,
        target: &DeploymentTarget,
        review: &Review,
    ) -> Result<(), ProtocolError> {
        let r = &review.request;
        let process = r.handover.is_some();
        let fail = || {
            protocol(conflict(if process {
                "reviewed process retirement requires an exact detached, stopped owner and a verified serving successor"
            } else {
                "legacy preservation supports only a stopped private first-apply Compose worker without consumers"
            }))
        };
        let row = self.store.get(&target.deployment_id)?.ok_or_else(fail)?;
        let specs = &target.specification.components;
        let components = self.store.components(&target.deployment_id)?;
        if r.deployment_id != row.deployment_id
            || r.repository_id != row.repository_id
            || r.worktree_id != row.worktree_id
            || r.name != row.name
            || row.repository_id != target.repository_id
            || row.worktree_id != target.worktree_id
            || self.worktree_path(&row.worktree_id)? != target.worktree
            || row.name != target.specification.name
            || row.source != "worktree"
            || target.source != "worktree"
            || (!process && row.state != "stopped")
            || row.public
            || row.domain.is_some()
            || row.domain_override.is_some()
            || (!process && row.current_generation.is_some())
            || row.previous_generation.is_some()
            || sha(row.spec_json.as_bytes()) != r.deployment_spec_sha256
            || target.specification.public
            || !target.specification.domains.is_empty()
            || specs.len() != 1
            || components.len() != 1
            || !self
                .store
                .shared_postgres_references(&target.deployment_id)?
                .is_empty()
        {
            return Err(fail());
        }
        // The source checkout is evidence, never a disposable generation
        // directory. A process review must match every transition up to the
        // exact live successor while all those identities are held.
        if let Some(handover) = &r.handover {
            let guard = handover.guard(&row.deployment_id).map_err(protocol)?;
            let retained = review.retained(&target.worktree).map_err(protocol)?;
            self.check_supersession(
                target,
                &guard,
                retained.as_ref().map(|file| file.relative.as_path()),
            )?;
            let mut owners = BTreeSet::new();
            if let Some(file) = &retained {
                let identity =
                    self.check_owner_file(&target.worktree, &file.relative, row.created_by_uid)?;
                owners.insert(identity);
                let key = file.key(&row.deployment_id);
                if self
                    .database
                    .read(|c| {
                        c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM meta WHERE key=$1)",
                            [&key],
                            |r| r.get::<_, bool>(0),
                        )
                        .map_err(Into::into)
                    })
                    .map_err(database_error)?
                {
                    return Err(protocol(conflict(
                        "the reviewed data receipt is already occupied. Verify the current owner before retirement",
                    )));
                }
            }
            for hop in &handover.successors {
                let next = self.store.get(&hop.deployment_id)?.ok_or_else(fail)?;
                let generation = self
                    .store
                    .generation(&hop.deployment_id, hop.generation)?
                    .ok_or_else(fail)?;
                if next.repository_id != row.repository_id
                    || next.source != "worktree"
                    || next.created_by_uid != row.created_by_uid
                    || next.current_generation != Some(hop.generation)
                    || generation.state != "current"
                    || generation.dirty
                    || generation.commit_hash.as_deref() != Some(hop.commit.as_str())
                {
                    return Err(fail());
                }
                if let Some(file) = &retained {
                    let identity = self.check_file_successor(
                        &next,
                        hop,
                        &generation.path,
                        file,
                        &r.component,
                        hop.deployment_id == guard.successor_deployment_id,
                    )?;
                    if !owners.insert(identity) {
                        return Err(protocol(conflict(
                            "reviewed process data aliases another owner",
                        )));
                    }
                }
            }
        }
        let generations = self.store.generations(&target.deployment_id)?;
        let [generation] = generations.as_slice() else {
            return Err(fail());
        };
        if generation.deployment_id != row.deployment_id
            || generation.number != r.handover.as_ref().map_or(1, |h| h.predecessor_generation)
            || generation.state != if process { "current" } else { "failed" }
            || generation.dirty
            || !absolute(&generation.path)
            || generation.path != target.worktree
            || generation.commit_hash.as_deref()
                != Some(r.evidence.failed_generation_commit.as_str())
            || generation.fingerprint != r.evidence.failed_generation_fingerprint
        {
            return Err(fail());
        }
        // Resolve the registered physical source and its non-root execution
        // owner through the canonical helper; never trust a request identity or
        // run repository Git as the daemon's root identity.
        let (source, uid, gid) = self
            .registry
            .registered_execution_source(&target.worktree)
            .map_err(|_| fail())?;
        if source.repository_id != row.repository_id || source.worktree_id != row.worktree_id {
            return Err(fail());
        }
        let snapshot = self
            .git
            .snapshot(&target.worktree, uid, gid)
            .map_err(|_| fail())?;
        if snapshot.dirty
            || snapshot.commit.as_deref() != Some(r.evidence.failed_generation_commit.as_str())
        {
            return Err(fail());
        }
        let spec = &specs[0];
        let component = &components[0];
        let project = compose_project(&row.deployment_id, &spec.name);
        // A failed first apply can leave its generation marker on the stopped
        // component. Only that first attempt with the exact Compose binding is
        // eligible for recovery.
        let first_attempt_generation = match component.generation {
            None => true,
            Some(1) => {
                component.binding_kind.as_deref() == Some("compose")
                    && component.binding_identity.as_deref() == Some(project.as_str())
            }
            Some(_) => false,
        };
        if spec.name != r.component
            || component.name != r.component
            || (!process
                && (component.kind != "compose"
                    || spec.kind != ComponentKind::Compose
                    || spec.compose_files.len() != 1))
            || spec.wants_port
            || spec.route
            || spec.shared_from.is_some()
            || spec.database.is_some()
            || !spec.volumes.is_empty()
            || (r.persistent_file.is_none() && !spec.persistent_paths.is_empty())
            || !spec.depends_on.is_empty()
            || component.state != "stopped"
            || component.desired_state != "stopped"
            || (!process
                && (!first_attempt_generation
                    || component.restarts != 0
                    || !matches!(
                        (
                            component.binding_kind.as_deref(),
                            component.binding_identity.as_deref()
                        ),
                        (None, None) | (Some("compose"), Some(_))
                    )
                    || component
                        .binding_identity
                        .as_ref()
                        .is_some_and(|id| id != &project)))
        {
            return Err(fail());
        }
        self.registry.ensure_deployment_execution_available(
            &row.repository_id,
            &row.worktree_id,
            &row.deployment_id,
        )?;
        let paths = serde_json::json!([
            r.native.path,
            r.backing.path,
            r.shortcut.path,
            r.backing.path.with_file_name(format!(
                ".dc2-preserved-{}-{}",
                r.deployment_id, review.digest
            )),
            r.shortcut.path.with_file_name(format!(
                ".dc2-quarantined-{}-{}",
                r.deployment_id, review.digest
            ))
        ])
        .to_string();
        let blocked = self.database.read(|c| {
            let project_ids = c.prepare("SELECT project_id FROM project_repository_memberships WHERE physical_repository_id=$1 ORDER BY project_id LIMIT 2")?
                .query_map([&row.repository_id], |v| v.get::<_, String>(0))?
                .collect::<crate::database::Result<Vec<_>>>()?;
            if project_ids.len() != 1 || project_ids[0] != r.project_id { return Ok(true); }
            if crate::repository::relocation::compose_rebind::retains_deployment(c, &row.deployment_id)? {
                return Ok(true);
            }
            c.query_row("WITH paths(path) AS (SELECT jsonb_array_elements_text($6::jsonb))
                SELECT EXISTS(SELECT 1 FROM relocation_consumers WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM deployment_recoveries WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM deployment_record_recoveries WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM generation_source_origins WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM compose_completions WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM port_assignments WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM deployments WHERE worktree_id=$2 AND deployment_id<>$1 AND state<>'stopped')
                OR EXISTS(SELECT 1 FROM generations g,paths p WHERE g.path=p.path OR strpos(g.path,p.path||'/')=1)
                OR EXISTS(SELECT 1 FROM generation_source_origins g,paths p WHERE g.path=p.path OR strpos(g.path,p.path||'/')=1)
                OR EXISTS(SELECT 1 FROM worktrees w,paths p WHERE w.worktree_path=p.path OR strpos(w.worktree_path,p.path||'/')=1)
                OR EXISTS(SELECT 1 FROM storage_leases l JOIN storage_artifacts a
                    ON l.projection_artifact_ids @> jsonb_build_array(a.artifact_id)
                    WHERE l.expires_at_ms>$3::bigint AND a.removed_at_ms IS NULL
                    AND (a.repository_id=$4 OR a.record_json#>>'{locator,worktree}'=$5
                        OR EXISTS(SELECT 1 FROM paths p WHERE a.record_json#>>'{locator,path}'=p.path
                            OR strpos(a.record_json#>>'{locator,path}',p.path||'/')=1)))",
                params![row.deployment_id, row.worktree_id, self.clock.now_utc().unix_timestamp() * 1000,
                    row.repository_id, target.worktree.to_string_lossy().into_owned(), paths], |v| v.get::<_, bool>(0)).map_err(Into::into)
        }).map_err(database_error)?;
        if blocked {
            return Err(fail());
        }
        let pattern = format!(
            "{}-{}-*",
            self.config.deploy_unit_prefix(),
            row.deployment_id
        );
        let units = self
            .systemd
            .list_matching_units(&pattern)
            .map_err(systemd_error)?;
        let slice = crate::deployments::deployment_slice(
            &self.config.deploy_unit_prefix(),
            &row.deployment_id,
        );
        let cgroup = self
            .systemd
            .control_group_path(&slice)
            .map_err(systemd_error)?;
        if !units.is_empty()
            || !self
                .systemd
                .list_matching_units(&r.evidence.mount_unit)
                .map_err(systemd_error)?
                .is_empty()
            || !self
                .systemd
                .prove_cgroup_empty(cgroup.as_deref(), Duration::ZERO)
            || !self
                .docker
                .compose_runtime_absent(&row.deployment_id, &r.component, &project)
                .map_err(|_| protocol(conflict("legacy native Compose inventory is incomplete")))?
        {
            return Err(fail());
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn observed(path: &Path, file: &File) -> Pin {
        Pin {
            path: path.into(),
            uid: 0,
            gid: 0,
            mode: 0,
            device: 0,
            inode: 0,
            birth_seconds: 0,
            birth_nanoseconds: 0,
            target: None,
        }
        .observe(file)
        .unwrap()
    }

    // Root acceptance covers the actual local operator/API journey. These
    // isolated parser and held-entry races cannot be induced reliably there.
    #[test]
    fn review_schema_refuses_unknown_duplicate_and_missing_nullable_fields() {
        // Ordinary removal must not require root-owned recovery metadata when
        // no exact request exists (including unprivileged adapter fixtures).
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("deployments")).unwrap();
        assert!(
            Review::load(root.path(), "d1111111111111111")
                .unwrap()
                .is_none()
        );
        let pin = json!({"path":"/fixture/native","uid":0,"gid":0,"mode":16877,
            "device":1,"inode":2,"birth_seconds":1,"birth_nanoseconds":0,"target":null});
        let valid = json!({"version":1,"deployment_id":"d1111111111111111","project_id":"p1",
            "repository_id":"r1","worktree_id":"w1","name":"worker","component":"stack",
            "source_revision":"1".repeat(40),"deployment_spec_sha256":"2".repeat(64),
            "evidence":{"failed_source_revision":"3".repeat(40),
                "failed_generation_commit":"7".repeat(40),"failed_generation_fingerprint":"8".repeat(24),
                "mount_unit":"fixture.mount",
                "mount_unit_sha256":"4".repeat(64),"removed_unit_lifecycle_sha256":"5".repeat(64),
                "exdev_sha256":"6".repeat(64)},"parents":[],"native":pin,"backing":pin,"shortcut":pin});
        let supported =
            |v| serde_json::from_value::<Request>(v).is_ok_and(|r| r.supported_version());
        assert!(supported(valid.clone()));
        let mut reviewed = valid.clone();
        reviewed["version"] = json!(2);
        reviewed["handover"] = json!({"predecessor_generation":1,"successors":[{
            "deployment_id":"d2222222222222222", "generation":1, "commit":"c".repeat(40),
            "transition_sha256":"a".repeat(64)
        }]});
        assert!(supported(reviewed.clone()));
        reviewed["persistent_file"] = json!(null);
        assert!(!supported(reviewed.clone()));
        reviewed["persistent_file"] = json!({"pin":pin,"size":1,"observed_after_seconds":3,
            "mtime_seconds":1,"mtime_nanoseconds":0,"ctime_seconds":1,"ctime_nanoseconds":0});
        assert!(!supported(reviewed.clone()));
        reviewed["version"] = json!(3);
        assert!(!supported(reviewed.clone()));
        for invalid in [json!(null), json!("a"), json!("G".repeat(64))] {
            reviewed["handover"]["successors"][0]["deployment_spec_sha256"] = invalid;
            assert!(!supported(reviewed.clone()));
        }
        reviewed["handover"]["successors"][0]["deployment_spec_sha256"] = json!("d".repeat(64));
        assert!(supported(reviewed.clone()));
        for invalid in [json!(null), json!("3"), json!(3.5)] {
            let mut wrong = reviewed.clone();
            wrong["persistent_file"]["observed_after_seconds"] = invalid;
            assert!(!supported(wrong));
        }
        let mut missing = reviewed.clone();
        missing["persistent_file"]
            .as_object_mut()
            .unwrap()
            .remove("observed_after_seconds");
        assert!(!supported(missing));
        // Model the exact same-tick ambiguity even on a filesystem that
        // happens to update ctime for every write during this test run.
        for (ctime, after, sealed, ok) in [
            (1, 1, 3, false),
            (1, 2, 3, false),
            (1, 3, 2, false),
            (1, 3, 3, true),
            (i64::MAX, i64::MAX, i64::MAX, false),
            (i64::MIN, 3, 3, false),
        ] {
            let mut data = reviewed["persistent_file"].clone();
            data["ctime_seconds"] = json!(ctime);
            data["observed_after_seconds"] = json!(after);
            let file = serde_json::from_value::<PersistentFile>(data).unwrap();
            assert_eq!(file.check_observation(sealed).is_ok(), ok);
        }
        for version in [1, 2, 4] {
            reviewed["version"] = json!(version);
            assert!(!supported(reviewed.clone()));
        }
        reviewed["version"] = json!(3);
        reviewed["persistent_file"]["unknown"] = json!(1);
        assert!(!supported(reviewed.clone()));
        reviewed.as_object_mut().unwrap().remove("persistent_file");
        assert!(!supported(reviewed.clone()));
        reviewed["version"] = json!(2);
        assert!(!supported(reviewed));
        for path in ["", "/evidence", "/native", "/backing", "/shortcut"] {
            let mut changed = valid.clone();
            changed
                .pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
            assert!(
                serde_json::from_value::<Request>(changed).is_err(),
                "{path}"
            );
        }
        let mut missing = valid.clone();
        missing["native"].as_object_mut().unwrap().remove("target");
        assert!(serde_json::from_value::<Request>(missing).is_err());
        let duplicate = valid.to_string().replacen("{", "{\"version\":1,", 1);
        assert!(serde_json::from_str::<Request>(&duplicate).is_err());
    }

    #[test]
    fn reviewed_entry_replay_refuses_collisions_replacement_and_changed_pins() {
        let root = tempdir().unwrap();
        let parent = directory(root.path()).unwrap().unwrap();
        let native = root.path().join("native");
        fs::create_dir(&native).unwrap();
        let original = root.path().join("shortcut");
        let saved = root.path().join("quarantine");
        symlink(&native, &original).unwrap();
        let held = entry(&parent, original.file_name().unwrap())
            .unwrap()
            .unwrap();
        let pin = observed(&original, &held);
        let parents = BTreeMap::from([(root.path().to_path_buf(), parent)]);
        assert!(!location(&pin, &saved, &parents).unwrap().1);
        symlink(&native, &saved).unwrap();
        assert!(location(&pin, &saved, &parents).is_err());
        fs::remove_file(&saved).unwrap();
        unix::renameat_with(
            &parents[root.path()],
            "shortcut",
            &parents[root.path()],
            "quarantine",
            RenameFlags::NOREPLACE,
        )
        .unwrap();
        assert!(location(&pin, &saved, &parents).unwrap().1);
        pin.check(&held).unwrap();
        let mut changed = pin.clone();
        changed.birth_nanoseconds = (changed.birth_nanoseconds + 1) % 1_000_000_000;
        assert!(changed.check(&held).is_err());
        changed = pin.clone();
        changed.mode ^= 0o020;
        assert!(changed.check(&held).is_err());
        changed = pin.clone();
        changed.target = Some(root.path().join("other"));
        assert!(changed.check(&held).is_err());
        // Both the replacement name and an already occupied destination refuse;
        // no data is opened and the original link remains held and preserved.
        symlink(root.path().join("other"), &original).unwrap();
        assert!(location(&pin, &saved, &parents).is_err());
        fs::rename(&saved, root.path().join("retained")).unwrap();
        assert!(location(&pin, &saved, &parents).is_err());
        pin.check(&held).unwrap();
        // The native journey uses a setgid checkout and inherited ACLs.
        // Here check ordinary directories, path parsing and parent replacement
        // while a descriptor still refers to the original, safe file.
        use std::os::unix::fs::PermissionsExt;
        let uid = rustix::process::getuid().as_raw();
        let data = root.path().join("var");
        fs::create_dir(&data).unwrap();
        let path = data.join("private.db");
        fs::write(&path, "fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o775)).unwrap();
        let open = |relative: &str| persistent::owner_file(root.path(), Path::new(relative), uid);
        let retained = open("var/private.db").unwrap();
        for unsafe_path in [
            "",
            "/",
            "../private.db",
            "var//private.db",
            "var/./private.db",
            "var/private.db/",
            ".git/config",
            ".devcoordinator/test/logs",
            "var/*",
            ":var/private.db",
        ] {
            assert!(!crate::deployment_state::retained::valid_relative(
                Path::new(unsafe_path)
            ));
        }
        assert!(persistent::owner_file(root.path(), Path::new("var/private.db"), 0).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(open("var/private.db").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(open("var/private.db").is_err());
        fs::set_permissions(&data, fs::Permissions::from_mode(0o770)).unwrap();
        fs::rename(&data, root.path().join("replaced")).unwrap();
        symlink(root.path().join("replaced"), &data).unwrap();
        assert!(open("var/private.db").is_err());
        assert_eq!(
            retained.metadata().unwrap().ino(),
            fs::metadata(path).unwrap().ino()
        );
    }
}
