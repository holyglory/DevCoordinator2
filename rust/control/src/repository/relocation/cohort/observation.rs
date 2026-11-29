//! Native project observation only for explicitly captured module identities.
use super::*;

impl ProjectModule {
    pub(crate) fn checkout(&self, path: &Path) -> Result<RegisteredRepository, ProtocolError> {
        self.source.unchanged(&self.canonical)?;
        self.common_identity.unchanged(&self.common)?;
        let (id, _, root, private) = self
            .members
            .iter()
            .find(|(_, candidate, _, _)| candidate == path)
            .ok_or_else(|| blocked("module checkout is outside its captured owning graph"))?;
        root.unchanged(path)?;
        let directory = crate::storage::fs::open_directory(path)?;
        let git = pointer(&directory, Path::new(".git"), path, true)?;
        private.unchanged(&git)?;
        if path != self.canonical {
            let directory = crate::storage::fs::open_directory(&git)?;
            if pointer(&directory, Path::new("commondir"), &git, false)? != self.common
                || pointer(&directory, Path::new("gitdir"), &git, false)? != path.join(".git")
            {
                return Err(blocked(
                    "module checkout backlinks no longer match its permanent identity",
                ));
            }
        } else if git != self.common {
            return Err(blocked(
                "module canonical working tree changed its common administration",
            ));
        }
        Ok(RegisteredRepository {
            repository_id: self.repository_id.clone(),
            root_path: path_text(&self.canonical)?,
            worktree_id: id.clone(),
            worktree_path: path_text(path)?,
            display_name: self
                .canonical
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            registered: false,
        })
    }

    pub(crate) fn canonicalize_main(&self, path: &mut String) -> Result<(), ProtocolError> {
        if Path::new(path) == self.common {
            *path = path_text(&self.canonical)?;
        }
        Ok(())
    }
}

impl Registry {
    pub(crate) fn project_module(
        &self,
        repository: &str,
    ) -> Result<Option<ProjectModule>, ProtocolError> {
        self.database.read(|connection|{
            if pending(connection,repository)? {return Err(blocked("module source relocation is pending").into());}
            let raw:Option<(String,String)>=connection.query_row("SELECT m.native_json::text,r.root_path FROM relocation_module_members g JOIN repository_relocations m USING(relocation_id) JOIN repositories r ON r.repository_id=g.module_repository_id WHERE g.module_repository_id=$1 AND g.kind='canonical' AND m.state IN('committed','cancelled') ORDER BY m.prepared_at DESC,m.relocation_id DESC LIMIT 1",[repository],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
            let Some((raw,canonical))=raw else{return Ok(None);};
            let native:PreparedNative=serde_json::from_str(&raw).map_err(|_|DatabaseError::Domain(blocked("module observation proof is invalid")))?;
            let group=native.module_group.ok_or_else(||DatabaseError::Domain(inventory_error()))?;
            let module=group.modules.into_iter().find(|module|module.repository_id.as_deref()==Some(repository)).ok_or_else(||DatabaseError::Domain(inventory_error()))?;
            let canonical=PathBuf::from(canonical);module.source.unchanged(&canonical).map_err(DatabaseError::Domain)?;
            let mut owner=canonical.clone();for _ in module.source_relative.components(){if !owner.pop(){return Err(inventory_error().into());}}
            if owner.join(&module.source_relative)!=canonical {return Err(inventory_error().into());}
            let common=owner.join(&module.common_relative);module.common.unchanged(&common).map_err(DatabaseError::Domain)?;
            let mut members=Vec::new();
            for member in module.members {
                let Some(endpoint)=member.endpoint else{continue;};
                let id=member.binding.and_then(|binding|binding.native_worktree_id).ok_or_else(||DatabaseError::Domain(inventory_error()))?;
                let path:Option<String>=connection.query_row("SELECT w.worktree_path FROM worktrees w JOIN worktree_native_identities n USING(worktree_id) WHERE w.worktree_id=$1 AND w.repository_id=$2 AND n.root_identity=$3 AND n.git_identity=$4",(&id,repository,&endpoint.source.identity,&member.private.identity),|row|row.get(0)).optional()?;
                let path=path.ok_or_else(||DatabaseError::Domain(blocked("module worktree permanent identity changed")))?;
                members.push((id,PathBuf::from(path),endpoint.source,member.private));
            }
            let observation=ProjectModule{common,canonical:canonical.clone(),repository_id:repository.into(),members,source:module.source,common_identity:module.common};
            observation.checkout(&canonical).map_err(DatabaseError::Domain)?;
            Ok(Some(observation))
        }).map_err(db_error)
    }
}
