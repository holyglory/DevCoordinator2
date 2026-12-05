//! Preserve an explicitly selected registered directory whose Git administration is already absent.
use super::*;

pub(super) const VERSION: u32 = 13;

pub(super) fn binding(
    connection: &Connection,
    context: retained_history::Context<'_>,
    revision: u64,
) -> Result<(), DatabaseError> {
    let (observed, _) =
        retained_history::registry(connection, context, context.worktree, context.old)?;
    if observed != revision {
        return Err(blocked("registered project data changed before its move").into());
    }
    Ok(())
}

pub(super) fn identity(
    path: &Path,
    root: &Path,
    owner: u32,
    group: u32,
    expected: Option<&api::RetainedProjectDirectory>,
) -> Result<NativeIdentity, ProtocolError> {
    let directory = crate::storage::fs::open_directory(path)?;
    let metadata = directory
        .metadata()
        .map_err(|_| blocked("selected directory is unavailable"))?;
    if owner == 0
        || !metadata.is_dir()
        || metadata.uid() != owner
        || expected
            .is_some_and(|entry| metadata.dev() != entry.device || metadata.ino() != entry.inode)
        || !crate::storage::fs::absent(&path.join(".git"))?
    {
        return Err(blocked(
            "retained project directory was replaced, has a different owner, or acquired a Git marker",
        ));
    }
    if git_worktree_paths(root, owner, group, false)?
        .iter()
        .any(|entry| entry == path)
    {
        return Err(blocked("Git still declares this directory as a worktree"));
    }
    Ok(NativeIdentity {
        repository_root: directory_identity(root)?,
        common: directory_identity(&root.join(".git"))?,
        worktree_root: open_directory_identity(&directory, &metadata)?,
        git: String::new(),
        git_relative: String::new(),
    })
}

impl Registry {
    /// Resolve only a previously committed data-directory move for source retention. This never grants
    /// a Git execution identity, registers a checkout, or follows an old pathname.
    pub(crate) fn registered_historical_retention_source(
        &self,
        path: &Path,
    ) -> Result<Option<(RegisteredRepository, u32)>, ProtocolError> {
        let current = path_text(path)?;
        let result = self.database.read(|connection| {
            let row = connection.query_row(
                "SELECT m.relocation_id,r.repository_id,r.root_path,r.display_name,w.worktree_id,w.worktree_path,c.revision
                 FROM repository_relocations m JOIN worktrees w ON w.worktree_id=m.worktree_id AND w.repository_id=m.repository_id AND w.worktree_path=m.new_path
                 JOIN repositories r ON r.repository_id=m.repository_id AND r.archived_at IS NULL
                 JOIN project_checkouts c ON c.project_id=m.project_id AND c.worktree_id=w.worktree_id AND c.physical_repository_id=r.repository_id AND c.absolute_path=m.new_path
                 WHERE m.new_path=$1 AND m.state='committed' AND m.native_json->>'fingerprint_version'=$2
                 ORDER BY m.committed_at DESC,m.relocation_id DESC LIMIT 1",
                (&current, VERSION.to_string()),
                |row| Ok((row.get::<_, String>(0)?,RegisteredRepository{repository_id:row.get(1)?,root_path:row.get(2)?,display_name:row.get(3)?,worktree_id:row.get(4)?,worktree_path:row.get(5)?,registered:false},row.get::<_,u64>(6)?))
            ).optional()?;
            let Some((id, registered, revision)) = row else {return Ok(None)};
            let stored = load_relocation(connection, &id)?;
            if stored.native.owner_uid == 0 || !stored.native.identity.git.is_empty()
                || pending_for(connection, &registered.repository_id,&registered.worktree_id)? {
                return Err(blocked("retained project data has a changed or pending identity").into());
            }
            binding(connection, retained_history::Context {
                project: &stored.receipt.project_id, repository: &registered.repository_id, worktree: &registered.worktree_id,
                old: path, new: path, physical: path, owner: stored.native.owner_uid,
            }, revision)?;
            Ok(Some((registered, stored.native)))
        }).map_err(db_error)?;
        let Some((registered, native)) = result else {
            return Ok(None);
        };
        let current_identity = identity(
            path,
            Path::new(&registered.root_path),
            native.owner_uid,
            native.owner_gid,
            None,
        )?;
        if current_identity != native.identity {
            return Err(blocked("committed retained project directory was replaced"));
        }
        Ok(Some((registered, native.owner_uid)))
    }
}

#[cfg(target_os = "linux")]
pub(super) fn fingerprint(source: &Path) -> Result<(String, bool), ProtocolError> {
    fingerprint_v3::project_data(source)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn fingerprint(_: &Path) -> Result<(String, bool), ProtocolError> {
    Err(blocked("retained project directory custody requires Linux"))
}
