//! The offline installer owns this handle while the daemon endpoint lease is
//! held. No request field or online Registry can enable canonical relocation.
use super::*;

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
        let info = resolve_worktree(path, Some((0, 0)))?;
        if info.repository_root != self.registry.canonical_source_root || info.worktree_root != path
        {
            return Err(blocked(
                "installer source snapshot belongs to another native repository",
            ));
        }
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
