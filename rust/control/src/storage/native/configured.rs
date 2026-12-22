//! A configured directory is the scope of discovery. Its owning checkout
//! can be several levels above it and outside the primary Git top level.
use super::{
    Context, HostBackend, Locator, Record, blocked, fs, generated_kind, git_bytes_with_stderr,
    git_worktree_bytes, hash, json,
};
use crate::{
    repository::{Registry, WorktreeInfo},
    storage::model::RootRecord,
};
use devcoordinator2_api::ProtocolError;
use std::{
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct Checkout {
    pub(super) proof: String,
    // The closest checkout owns the output. An enclosing linked checkout
    // can still track the same file in its own, independent index.
    members: Vec<Member>,
}

#[derive(Clone)]
struct Member {
    path: PathBuf,
    index: PathBuf,
    head: String,
}

fn unknown() -> ProtocolError {
    blocked("git_owner_unknown")
}

/// Registration alone cannot rule out a nearer unregistered repository.
/// A symlink, unreadable marker or stale registration is never "outside Git".
pub(super) fn enclosing_checkouts<'a>(
    root: &'a Path,
    context: &Context,
) -> Result<Vec<&'a Path>, ProtocolError> {
    let mut checkouts = Vec::new();
    for path in root.ancestors() {
        let registered = context.worktrees.iter().any(|(_, p)| p == path)
            || context.repositories.iter().any(|r| r.root == path);
        match std::fs::symlink_metadata(path.join(".git")) {
            Ok(m) if registered && (m.is_file() || m.is_dir()) => checkouts.push(path),
            Err(error) if !registered && error.kind() == ErrorKind::NotFound => {
                // A nested bare Git store has no .git marker.
                if path.join("HEAD").try_exists().map_err(|_| unknown())?
                    && path.join("objects").try_exists().map_err(|_| unknown())?
                    && path.join("refs").try_exists().map_err(|_| unknown())?
                {
                    return Err(unknown());
                }
            }
            _ => return Err(unknown()),
        }
    }
    Ok(checkouts)
}

impl HostBackend {
    /// Resolve once for a scan root. Refresh and removal repeat this using
    /// the current registry and Git rather than trusting a scan or an alias.
    pub(super) fn configured_owner(
        &self,
        scope: &RootRecord,
        context: &Context,
    ) -> Result<Option<Checkout>, ProtocolError> {
        if !generated_kind(scope.root.kind) {
            return Ok(None);
        }
        if fs::identity(&scope.path)? != (scope.device, scope.inode) {
            return Err(blocked("configured_root_identity_changed"));
        }
        let paths = enclosing_checkouts(&scope.path, context)?;
        let Some(&top) = paths.first() else {
            return Ok(None);
        };
        let owner = scope.root.repository_id.as_ref().ok_or_else(unknown)?;
        if context.git_worktree_gaps.contains(owner) {
            return Err(unknown());
        }
        let repo = context
            .repositories
            .iter()
            .find(|r| &r.id == owner)
            .ok_or_else(unknown)?;
        let main = &repo.root;
        if context
            .repositories
            .iter()
            .any(|r| r.id != *owner && (paths.contains(&r.root.as_path()) || r.root == *main))
            || context
                .worktrees
                .iter()
                .any(|(id, path)| id != owner && path == main)
        {
            return Err(unknown());
        }
        let membership = git_worktree_bytes(main, context)?;
        let members = membership
            .split(|byte| *byte == 0)
            .filter_map(|field| field.strip_prefix(b"worktree "));
        let once = |root: &Path| {
            members
                .clone()
                .filter(|path| *path == root.as_os_str().as_bytes())
                .count()
                == 1
        };
        if !once(main) || !paths.iter().all(|p| once(p)) {
            return Err(blocked("worktree_membership_changed"));
        }
        let registry = Registry::new(self.database.clone());
        let mut members = Vec::new();
        let mut identities = Vec::new();
        for path in paths {
            let mut owners = context.worktrees.iter().filter(|(_, p)| p == path);
            let Some((id, _)) = owners.next() else {
                return Err(unknown());
            };
            if owners.next().is_some() || id != owner {
                return Err(unknown());
            }
            let registered = context
                .registered_worktrees
                .get(&(id.clone(), path.to_owned()))
                .ok_or_else(unknown)?;
            // This consumes current native pins and pending relocation fences.
            // Observing a possible owner must never allocate or repair a binding.
            let info = WorktreeInfo {
                repository_root: main.clone(),
                worktree_root: path.to_owned(),
            };
            let (repository_id, worktree_id) = registry
                .observed_identity_for_info(&info)
                .map_err(|_| blocked("worktree_membership_changed"))?;
            if &repository_id != owner || &worktree_id != registered {
                return Err(blocked("worktree_membership_changed"));
            }
            let member = Member::observe(main, path, context)?;
            let admin = member.index.parent().ok_or_else(unknown)?;
            identities.push((
                worktree_id,
                path,
                fs::identity(path)?,
                admin.to_owned(),
                fs::identity(admin)?,
            ));
            members.push(member);
        }
        let proof = hash(
            json(&(
                owner,
                repo.execution_uid,
                (&scope.root.root_id, &scope.path, scope.device, scope.inode),
                main,
                top,
                fs::identity(main)?,
                fs::identity(&main.join(".git"))?,
                identities,
            ))?
            .as_bytes(),
        );
        Ok(Some(Checkout { members, proof }))
    }
}

impl Member {
    fn observe(main: &Path, top: &Path, context: &Context) -> Result<Self, ProtocolError> {
        let (details, warning) = git_bytes_with_stderr(
            top,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
                "--git-dir",
                "--git-path",
                "index",
                "HEAD",
            ],
            context,
        )?;
        let fields = std::str::from_utf8(&details)
            .map_err(|_| unknown())?
            .lines()
            .collect::<Vec<_>>();
        let [checkout, common, admin, index, head] = fields.as_slice() else {
            return Err(unknown());
        };
        let admin = Path::new(admin);
        let common = Path::new(common);
        let index = Path::new(index);
        if !warning.is_empty()
            || Path::new(checkout) != top
            || common != main.join(".git")
            || (top == main && admin != common)
            || (top != main && admin.parent() != Some(common.join("worktrees").as_path()))
            || index != admin.join("index")
            || !std::fs::symlink_metadata(index).is_ok_and(|m| m.is_file())
            || !matches!(head.len(), 40 | 64)
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(unknown());
        }
        Ok(Self {
            path: top.to_owned(),
            index: index.to_owned(),
            head: (*head).to_owned(),
        })
    }
}

impl HostBackend {
    pub(super) fn require_configured_proof(
        &self,
        record: &Record,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        if self.configured_proof(record, context)? != record.configured_checkout {
            return Err(blocked("configured_checkout_revalidation_required"));
        }
        Ok(())
    }

    pub(super) fn configured_proof(
        &self,
        record: &Record,
        context: &Context,
    ) -> Result<Option<String>, ProtocolError> {
        let Locator::Directory {
            path,
            root,
            git_root,
            ..
        } = &record.locator
        else {
            return Ok(None);
        };
        let Some(group) = &record.artifact.group_id else {
            return Ok(None);
        };
        if !generated_kind(record.artifact.kind) {
            return Ok(None);
        }
        let scope = context
            .roots
            .iter()
            .find(|r| &r.root.root_id == group && r.path == *root)
            .ok_or_else(|| blocked("revalidation_root_membership_changed"))?;
        if scope.root.kind != record.artifact.kind || path.parent() != Some(root) {
            return Err(blocked("revalidation_root_membership_changed"));
        }
        if let Some(main) = git_root
            && !context.repositories.iter().any(|repo| {
                repo.root == *main && Some(&repo.id) == scope.root.repository_id.as_ref()
            })
        {
            return Err(unknown());
        }
        let observed = self
            .configured_owner(scope, context)?
            .map(|checkout| {
                if record.artifact.repository_id != scope.root.repository_id {
                    return Err(unknown());
                }
                checkout.check(record, context)
            })
            .transpose()?;
        if record.configured_checkout.is_some() && record.configured_checkout != observed {
            return Err(blocked("worktree_membership_changed"));
        }
        if git_root.is_some() && observed.is_none() {
            return Err(unknown());
        }
        Ok(observed)
    }
}

impl Checkout {
    pub(super) fn indexes(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.members
            .iter()
            .map(|member| (member.index.as_path(), member.head.as_str()))
    }

    pub(super) fn check(
        &self,
        record: &Record,
        context: &Context,
    ) -> Result<String, ProtocolError> {
        let Locator::Directory { path, .. } = &record.locator else {
            return Err(unknown());
        };
        if record.private_aliases.as_slice() != std::slice::from_ref(path) {
            return Err(blocked("external_alias"));
        }
        if self.members.iter().any(|m| !path.starts_with(&m.path))
            || context.worktrees.iter().any(|(_, p)| p.starts_with(path))
        {
            return Err(blocked("nested_registered_source"));
        }
        // Literal pathspecs prevent wildcard names from hiding source. Include
        // HEAD in addition to the live index so a staged deletion stays safe.
        for member in &self.members {
            let (files, warning) = git_bytes_with_stderr(
                &member.path,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "-z",
                    "--with-tree=HEAD",
                    "--",
                    path.to_str().ok_or_else(|| blocked("non_utf8_path"))?,
                ],
                context,
            )?;
            if !warning.is_empty() {
                return Err(blocked("git_baseline_unverified"));
            }
            if !files.is_empty() {
                return Err(blocked("tracked_source"));
            }
        }
        Ok(self.proof.clone())
    }
}
