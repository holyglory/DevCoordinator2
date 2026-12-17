//! An exact detached process handover may keep one private file at its
//! existing checkout location. No operation here opens the file for reading.
use super::*;
use crate::database::{Connection, DatabaseError, OptionalExtension};
use crate::deployment_state::{DeploymentRow, retained};
use crate::systemd::{primary_gid, supplementary_groups};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PersistentFile {
    pub(super) pin: Pin,
    observed_after_seconds: i64,
    size: u64,
    mtime_seconds: i64,
    mtime_nanoseconds: u32,
    ctime_seconds: i64,
    ctime_nanoseconds: u32,
}

fn changed() -> io::Error {
    conflict(
        "Retained process data or ownership changed. Keep the checkout in place and verify its private file before obtaining a new version 3 review",
    )
}

impl PersistentFile {
    /// Two writes can share the same kernel timestamp. The trusted operator
    /// records a whole-second lower bound before inspecting the file. Require
    /// a complete intervening second, even for ctime ending in .999999999.
    /// Waiting after sealing an ambiguous review cannot make it eligible.
    pub(super) fn check_observation(&self, sealed: i64) -> io::Result<()> {
        if self.ctime_seconds <= 0
            || self
                .ctime_seconds
                .checked_add(2)
                .is_none_or(|earliest| earliest > self.observed_after_seconds)
            || self.observed_after_seconds > sealed
        {
            return Err(conflict(
                "The version 3 review cannot distinguish a recent file change. Leave the file untouched and take a fresh observation before sealing a new review",
            ));
        }
        Ok(())
    }

    pub(super) fn open(&self, parents: &BTreeMap<PathBuf, File>) -> io::Result<File> {
        let path = &self.pin.path;
        let parent = parents
            .get(path.parent().ok_or_else(changed)?)
            .ok_or_else(changed)?;
        let file = entry(parent, path.file_name().ok_or_else(changed)?)?.ok_or_else(changed)?;
        self.pin.check(&file)?;
        let st = file.metadata()?;
        if st.mode() != (libc::S_IFREG | 0o600)
            || st.nlink() != 1
            || self.pin.target.is_some()
            || st.len() != self.size
            || st.ctime() != self.ctime_seconds
            || st.ctime_nsec() != i64::from(self.ctime_nanoseconds)
            || st.mtime() != self.mtime_seconds
            || st.mtime_nsec() != i64::from(self.mtime_nanoseconds)
        {
            return Err(changed());
        }
        Ok(file)
    }
}

impl Review {
    pub(super) fn retained(&self, checkout: &Path) -> io::Result<Option<RetainedFile>> {
        let Some(data) = &self.request.persistent_file else {
            return Ok(None);
        };
        let path = &data.pin.path;
        let relative = path.strip_prefix(checkout).map_err(|_| changed())?;
        if !absolute(path) || !retained::valid_relative(relative) {
            return Err(changed());
        }
        Ok(Some(RetainedFile {
            checkout: checkout.into(),
            relative: relative.into(),
            review_sha256: self.digest.clone(),
        }))
    }
}

impl Proof {
    pub(super) fn check_retained_file(&self) -> io::Result<()> {
        let Some(file) = &self.retained else {
            return Ok(());
        };
        let data = self
            .review
            .request
            .persistent_file
            .as_ref()
            .ok_or_else(changed)?;
        let held = self.data_file.as_ref().ok_or_else(changed)?;
        let current = data.open(&self.parents)?;
        if !same_directory(&current, held)?
            || unit::mount_id(&current)? != unit::mount_id(&self.parents[&file.checkout])?
        {
            return Err(changed());
        }
        Ok(())
    }

    /// The replay receipt and retained path are inserted in this transaction.
    /// A concurrent registration, revision or data change rolls them both back.
    pub(in crate::deployments) fn confirm_retention(
        &self,
        c: &Connection,
        state: &Path,
    ) -> Result<(), DatabaseError> {
        let Some(file) = &self.retained else {
            return Ok(());
        };
        let review = &self.review.request;
        let fail = || DatabaseError::Domain(protocol(changed()));
        let owner = review.persistent_file.as_ref().ok_or_else(fail)?.pin.uid;
        let handover = review.handover.as_ref().ok_or_else(fail)?;
        let predecessor = (
            &review.deployment_id,
            handover.predecessor_generation,
            &review.evidence.failed_generation_commit,
            Some(&review.deployment_spec_sha256),
        );
        for (id, number, commit, digest) in
            std::iter::once(predecessor).chain(handover.successors.iter().map(|next| {
                (
                    &next.deployment_id,
                    next.generation,
                    &next.commit,
                    next.deployment_spec_sha256.as_ref(),
                )
            }))
        {
            let (spec, path, fingerprint) = c.query_row(
                "SELECT d.spec_json,g.path,g.fingerprint FROM deployments d
                 JOIN generations g ON g.deployment_id=d.deployment_id AND g.number=d.current_generation
                 JOIN worktrees w ON w.worktree_id=d.worktree_id AND w.repository_id=d.repository_id
                 WHERE d.deployment_id=$1 AND d.repository_id=$2 AND d.created_by_uid=$3
                   AND g.number=$4 AND g.commit_hash=$5 AND g.state='current' AND g.dirty=0
                   AND g.path=w.worktree_path FOR SHARE OF d,g,w",
                params![id,review.repository_id,owner,number,commit],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            ).optional()?.ok_or_else(fail)?;
            if Some(&sha(spec.as_bytes())) != digest
                || (id == &review.deployment_id
                    && (Path::new(&path) != file.checkout
                        || fingerprint != review.evidence.failed_generation_fingerprint))
            {
                return Err(fail());
            }
        }
        self.review.recheck(state).map_err(protocol)?;
        for pin in &review.parents {
            let current = directory(&pin.path).map_err(protocol)?.ok_or_else(fail)?;
            pin.check(&current).map_err(protocol)?;
            if !same_directory(&self.parents[&pin.path], &current).map_err(protocol)? {
                return Err(fail());
            }
        }
        self.check_retained_file().map_err(protocol)?;
        self.no_consumers().map_err(protocol)?;
        self.check_retained_file().map_err(protocol)?;
        Ok(())
    }
}

pub(super) fn owner_file(checkout: &Path, relative: &Path, uid: u32) -> io::Result<File> {
    if uid == 0 || !retained::valid_relative(relative) {
        return Err(changed());
    }
    let mut parent = directory(checkout)?.ok_or_else(changed)?;
    let gid = parent.metadata()?.gid();
    let mount = unit::mount_id(&parent)?;
    if gid == 0
        || !supplementary_groups(uid)
            .map_err(|_| changed())?
            .iter()
            .any(|(id, _)| *id == gid)
    {
        return Err(changed());
    }
    // Existing setgid checkout directories may use the owner's repository
    // group. Preserve those modes and inherited ACLs without changing either.
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let st = parent.metadata()?;
        if !st.is_dir()
            || st.uid() != uid
            || st.gid() != gid
            || st.mode() & 0o5002 != 0
            || st.mode() & 0o700 != 0o700
        {
            return Err(changed());
        }
        let child = entry(&parent, part.as_os_str())?.ok_or_else(changed)?;
        if unit::mount_id(&child)? != mount {
            return Err(changed());
        }
        if parts.peek().is_none() {
            let st = child.metadata()?;
            if st.mode() != (libc::S_IFREG | 0o600)
                || st.nlink() != 1
                || st.uid() != uid
                || st.gid() != gid
            {
                return Err(changed());
            }
            return Ok(child);
        }
        parent = child;
    }
    Err(changed())
}

impl Deployments {
    pub(super) fn check_owner_file(
        &self,
        checkout: &Path,
        relative: &Path,
        uid: u32,
    ) -> Result<(u64, u64), ProtocolError> {
        let file = owner_file(checkout, relative, uid).map_err(protocol)?;
        let gid = primary_gid(uid).map_err(systemd_error)?;
        let path = relative.to_str().ok_or_else(|| protocol(changed()))?;
        let ignored = self
            .git
            .is_ignored(checkout, path, uid, gid)
            .unwrap_or(false);
        if !ignored
            || !crate::repository::run_git_arguments_complete(
                checkout,
                Some((uid, gid)),
                &["--literal-pathspecs", "ls-files", "-z", "--", path],
                Duration::from_secs(3),
                8192,
            )
            .is_ok_and(|output| {
                output.status.success() && output.stdout.is_empty() && output.stderr.is_empty()
            })
        {
            return Err(protocol(conflict(
                "Retained process data must remain ignored and untracked in each verified checkout. Review the saved deployment declarations",
            )));
        }
        let current = owner_file(checkout, relative, uid).map_err(protocol)?;
        if !same_directory(&file, &current).map_err(protocol)? {
            return Err(protocol(changed()));
        }
        let st = file.metadata().map_err(protocol)?;
        Ok((st.dev(), st.ino()))
    }

    pub(super) fn check_file_successor(
        &self,
        row: &DeploymentRow,
        hop: &Successor,
        path: &Path,
        file: &RetainedFile,
        component: &str,
        serving: bool,
    ) -> Result<(u64, u64), ProtocolError> {
        if hop.deployment_spec_sha256.as_ref() != Some(&sha(row.spec_json.as_bytes())) {
            return Err(protocol(changed()));
        }
        let saved = self.checked_process(row, hop.generation, Some(&file.relative))?;
        if saved.name != component {
            return Err(protocol(changed()));
        }
        // A prior handover can leave a failed unit in systemd. Establish
        // actual inactivity independently of the deployment's saved state.
        if !serving {
            let binding = saved
                .binding_identity
                .as_deref()
                .ok_or_else(|| protocol(changed()))?;
            let actual = self.systemd.process_state(binding).map_err(systemd_error)?;
            let slice = crate::deployments::deployment_slice(
                &self.config.deploy_unit_prefix(),
                &row.deployment_id,
            );
            let group = self
                .systemd
                .control_group_path(&slice)
                .map_err(systemd_error)?;
            if actual.main_pid != 0
                || !matches!(actual.state.as_str(), "failed" | "stopped")
                || !self
                    .systemd
                    .prove_cgroup_empty(group.as_deref(), Duration::ZERO)
            {
                return Err(protocol(conflict(
                    "A previous process owner is still active. Verify every handover before retrying retirement",
                )));
            }
        }
        self.check_owner_file(path, &file.relative, row.created_by_uid)
    }
}
