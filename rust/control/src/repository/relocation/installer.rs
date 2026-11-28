//! The offline installer owns this handle while the daemon endpoint lease is
//! held. No request field or online Registry can enable canonical relocation.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineSourceProof {
    schema: u8,
    old_path: PathBuf,
    owner_uid: u32,
    owner_gid: u32,
    primary: NativeIdentity,
    linked: Vec<(String, PathBuf, NativeIdentity)>,
    installer_snapshots: Vec<(PathBuf, NativeIdentity)>,
}

impl OfflineSourceProof {
    pub fn execution_principal(&self) -> Result<(u32, u32), ProtocolError> {
        if self.schema != 1 || self.owner_uid == 0 {
            return Err(blocked(
                "offline source proof requires its verified non-root execution principal",
            ));
        }
        Ok((self.owner_uid, self.owner_gid))
    }

    /// Validate every write target before Git repairs any external marker. A
    /// broken marker is expected after an interrupted return rename.
    pub fn verify_repair_targets(&self, old: &Path) -> Result<(), ProtocolError> {
        let (uid, gid) = self.execution_principal()?;
        if old != self.old_path {
            return Err(blocked(
                "offline source recovery is bound to its exact original path",
            ));
        }
        let info = resolve_worktree(old, Some((uid, gid)))?;
        if info.worktree_root != old
            || info.repository_root != old
            || native_identity(&info)? != self.primary
        {
            return Err(blocked(
                "original canonical source native identity was not restored",
            ));
        }
        let mut expected = vec![old.to_path_buf()];
        expected.extend(self.linked.iter().map(|(_, path, _)| path.clone()));
        expected.extend(
            self.installer_snapshots
                .iter()
                .map(|(path, _)| path.clone()),
        );
        verify_git_scope(old, uid, gid, &expected, true)?;
        for (path, native) in self
            .linked
            .iter()
            .map(|(_, path, native)| (path, native))
            .chain(
                self.installer_snapshots
                    .iter()
                    .map(|(path, native)| (path, native)),
            )
        {
            let marker = std::fs::symlink_metadata(path.join(".git"))
                .map_err(|_| blocked("captured Git marker is unavailable before repair"))?;
            if !marker.is_file()
                || marker.file_type().is_symlink()
                || directory_identity(path)? != native.worktree_root
                || directory_identity(&old.join(".git").join(&native.git_relative))? != native.git
            {
                return Err(blocked(
                    "a captured checkout or Git directory was replaced before repair",
                ));
            }
        }
        for (path, _) in &self.installer_snapshots {
            snapshot_role(path)?;
        }
        Ok(())
    }

    /// Prove complete recovery without opening a stopped candidate database or
    /// deriving an original identity from a reused path.
    pub fn verify_original(&self, old: &Path) -> Result<(), ProtocolError> {
        self.verify_repair_targets(old)?;
        let (uid, gid) = self.execution_principal()?;
        for (_, path, native) in &self.linked {
            let info = resolve_worktree(path, Some((uid, gid)))?;
            if info.worktree_root != *path
                || info.repository_root != old
                || native_identity(&info)? != *native
            {
                return Err(blocked(
                    "an original linked checkout is unrepaired or its native identity changed",
                ));
            }
        }
        for (path, native) in &self.installer_snapshots {
            if observed_snapshot(path, old)? != *native {
                return Err(blocked(
                    "an original installer pin is unrepaired or its native identity changed",
                ));
            }
        }
        Ok(())
    }
}

fn snapshot_role(path: &Path) -> Result<(), ProtocolError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| blocked("installer source snapshot is unavailable"))?;
    let marker = std::fs::symlink_metadata(path.join(".git"))
        .map_err(|_| blocked("installer source snapshot Git pointer is unavailable"))?;
    if metadata.uid() != 0
        || !metadata.is_dir()
        || marker.uid() != 0
        || !marker.is_file()
        || marker.file_type().is_symlink()
    {
        return Err(blocked(
            "installer source snapshot must retain its root-owned directory and exact Git pointer",
        ));
    }
    Ok(())
}

fn observed_snapshot(path: &Path, canonical: &Path) -> Result<NativeIdentity, ProtocolError> {
    snapshot_role(path)?;
    let info = resolve_worktree(path, Some((0, 0)))?;
    if info.repository_root != canonical || info.worktree_root != path {
        return Err(blocked(
            "installer source snapshot belongs to another native repository",
        ));
    }
    native_identity(&info)
}

impl Registry {
    pub(super) fn installer_snapshot_identity(
        &self,
        path: &Path,
    ) -> Result<NativeIdentity, ProtocolError> {
        let native = observed_snapshot(path, &self.canonical_source_root)?;
        self.database.read(|connection|{
            let repository_id=connection.query_row("SELECT repository_id FROM repositories WHERE root_path=$1 AND archived_at IS NULL",[self.canonical_source_root.to_string_lossy().into_owned()],|row|row.get::<_,String>(0))?;
            let worktree=connection.query_row("SELECT worktree_id,repository_id FROM worktrees WHERE worktree_path=$1",[path.to_string_lossy().into_owned()],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).optional()?;
            if let Some((worktree_id,owner))=worktree {
                if owner!=repository_id{return Err(blocked("installer snapshot path belongs to another registered repository").into());}
                let (_,bound)=validate_native_bindings(connection,&repository_id,&worktree_id,&native)?;
                if !bound{return Err(blocked("registered installer snapshot has no generation-bearing native binding; verify its original checkout before handoff").into());}
            } else {
                let proposed=ids::worktree_id(path).map_err(id_error).map_err(DatabaseError::Domain)?;
                let (_,bound)=validate_native_bindings(connection,&repository_id,&proposed,&native)?;
                if bound{return Err(blocked("installer snapshot already has a registered physical identity; preserve its explicit binding").into());}
            }
            Ok(())
        }).map_err(db_error)?;
        Ok(native)
    }
}

pub struct OfflineSourceRelocation {
    registry: Registry,
    _endpoint: crate::socket_endpoint::EndpointLease,
}

impl OfflineSourceRelocation {
    pub fn physical_identity(path: &Path) -> Result<String, ProtocolError> {
        directory_identity(path)
    }

    /// Installation-owned immutable snapshots retain root-only Git metadata.
    pub fn include_installer_snapshot(&mut self, path: &Path) -> Result<(), ProtocolError> {
        self.registry.installer_snapshot_identity(path)?;
        self.registry
            .installer_snapshot_paths
            .insert(path.to_path_buf());
        Ok(())
    }
    pub fn acquire(
        database: Database,
        socket: &Path,
        canonical: &Path,
    ) -> Result<Self, ProtocolError> {
        if unsafe { libc::geteuid() } != 0 {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "offline source handoff requires the root installer",
            ));
        }
        directory_identity(canonical)?;
        crate::storage::fs::open_directory(
            socket
                .parent()
                .ok_or_else(|| blocked("offline source handoff requires an exact daemon socket"))?,
        )?;
        let endpoint=crate::socket_endpoint::EndpointLease::acquire(socket)
            .map_err(|_|blocked("the daemon still owns its endpoint; finish the reviewed installation drain and stop first"))?;
        let mut registry = Registry::new(database);
        registry.canonical_source_root = canonical.to_path_buf();
        registry.installer_relocation = true;
        Ok(Self {
            registry,
            _endpoint: endpoint,
        })
    }

    pub fn prepare(
        &self,
        request: api::Prepare,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        if Path::new(&request.old_path) != self.registry.canonical_source_root {
            return Err(blocked(
                "offline source handoff is bound to one exact installed checkout",
            ));
        }
        self.registry.relocate_prepare(request, caller)
    }

    pub fn prepared_source_proof(
        &self,
        reference: &api::Reference,
        caller: &Caller,
    ) -> Result<OfflineSourceProof, ProtocolError> {
        let stored = self.registry.relocation_reference(reference, caller)?;
        if Path::new(&stored.receipt.old_path) != self.registry.canonical_source_root
            || stored.native.copied
            || !stored.native.moves_repository_root
        {
            return Err(blocked(
                "offline source proof requires this exact prepared canonical rename",
            ));
        }
        for (path, expected) in &stored.native.installer_snapshots {
            if self.registry.installer_snapshot_identity(path)? != *expected {
                return Err(blocked(
                    "installer pin changed after canonical source preparation",
                ));
            }
        }
        let proof = OfflineSourceProof {
            schema: 1,
            old_path: PathBuf::from(stored.receipt.old_path),
            owner_uid: stored.native.owner_uid,
            owner_gid: stored.native.owner_gid,
            primary: stored.native.identity,
            linked: stored.native.linked,
            installer_snapshots: stored.native.installer_snapshots,
        };
        proof.verify_original(&proof.old_path)?;
        Ok(proof)
    }

    pub fn verify(
        &self,
        reference: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        self.registry.relocate_verify(reference, caller)
    }

    pub fn commit(
        &self,
        reference: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        self.registry.relocate_commit(reference, caller)
    }

    pub fn cancel(
        &self,
        reference: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        self.registry.relocate_cancel(reference, caller)
    }
}
