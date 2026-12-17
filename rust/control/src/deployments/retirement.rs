//! Explicit keep-data retirement. A stale record or failed unit alone never
//! authorizes removing a managed process or releasing its checkout.
use super::*;
use devcoordinator2_api::params::{RemoveDeployment, SupersededDeployment};
use devcoordinator2_api::results::DeploymentRemoved;

fn refuse() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ConfigurationConflict,
        "retirement requires an exact stopped private process, no retained consumers or rollback, and a distinct verified serving successor",
    )
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 17
        && id.starts_with('d')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Deployments {
    pub(super) fn retirement_replay(
        &self,
        request: &RemoveDeployment,
        guard: &SupersededDeployment,
        caller: &Caller,
    ) -> Result<Option<DeploymentRemoved>, ProtocolError> {
        let id = request.deployment_id.as_deref().ok_or_else(refuse)?;
        if caller.via_edge
            || caller.identity.is_some()
            || request.path.is_some()
            || request.name.is_some()
            || request.delete_data
            || !valid_id(id)
            || !valid_id(&guard.successor_deployment_id)
            || id == guard.successor_deployment_id
            || guard.expected_generation == 0
            || guard.successor_generation == 0
        {
            return Err(refuse());
        }
        let Some(receipt) = self.store.retirement_receipt(id)? else {
            return Ok(None);
        };
        if receipt["handover"] != serde_json::json!(guard) {
            return Ok(None);
        }
        // A subsequent ordinary apply may reuse a deterministic ID. A stale
        // request must never act on that new process, even at generation one.
        if self.store.get(id)?.is_some() || receipt["actor_uid"] != caller.uid {
            return Err(refuse());
        }
        Ok(Some(DeploymentRemoved {
            deployment_id: id.into(),
            removed: false,
            data_deleted: false,
            deleted_volumes: Vec::new(),
        }))
    }

    pub(super) fn check_supersession(
        &self,
        target: &DeploymentTarget,
        guard: &SupersededDeployment,
        retained: Option<&Path>,
    ) -> Result<(), ProtocolError> {
        let row = self.store.get(&target.deployment_id)?.ok_or_else(refuse)?;
        let successor = self
            .store
            .get(&guard.successor_deployment_id)?
            .ok_or_else(refuse)?;
        if target.row.as_ref() != Some(&row)
            || row.previous_generation.is_some()
            || row.repository_id != successor.repository_id
            || row.worktree_id == successor.worktree_id
            || row.created_by_uid != successor.created_by_uid
            || (target.caller_uid != 0 && target.caller_uid != row.created_by_uid)
            || self.store.generations(&row.deployment_id)?.len() != 1
            || !self
                .store
                .shared_postgres_references(&row.deployment_id)?
                .is_empty()
        {
            return Err(refuse());
        }
        let old = self.checked_process(&row, guard.expected_generation, retained)?;
        let new = self.checked_process(&successor, guard.successor_generation, retained)?;
        if old.name != new.name
            || old.state != "stopped"
            || old.desired_state != "stopped"
            || successor.state != "running"
            || new.state != "running"
            || new.desired_state != "running"
            || new.health != "healthy"
        {
            return Err(refuse());
        }
        let prefix = self.config.deploy_unit_prefix();
        let slice = deployment_slice(&prefix, &row.deployment_id);
        let cgroup = self
            .systemd
            .control_group_path(&slice)
            .map_err(systemd_error)?;
        let units = self
            .systemd
            .list_matching_units(&format!("{prefix}-{}-*", row.deployment_id))
            .map_err(systemd_error)?;
        if !units.is_empty()
            || !self
                .systemd
                .prove_cgroup_empty(cgroup.as_deref(), Duration::ZERO)
        {
            return Err(refuse());
        }
        let blocked = self.database.read(|c| {
            c.query_row("SELECT EXISTS(SELECT 1 FROM relocation_consumers WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM deployment_recoveries WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM deployment_record_recoveries WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM generation_source_origins WHERE deployment_id=$1 OR worktree_id=$2)
                OR EXISTS(SELECT 1 FROM deployments WHERE worktree_id=$2 AND deployment_id<>$1)
                OR EXISTS(SELECT 1 FROM generations WHERE deployment_id<>$1 AND path=$3)
                OR EXISTS(SELECT 1 FROM port_assignments WHERE deployment_id=$1)
                OR EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1)",
                crate::database::params![row.deployment_id,row.worktree_id,target.worktree.to_string_lossy().into_owned()],
                |r|r.get::<_,bool>(0)).map_err(Into::into)
        }).map_err(database_error)?;
        if blocked {
            return Err(refuse());
        }
        let serving = self
            .systemd
            .process_state(new.binding_identity.as_deref().ok_or_else(refuse)?)
            .map_err(systemd_error)?;
        if serving.state != "running"
            || serving.main_pid <= 1
            || self.systemd.process_uids(serving.main_pid) != Some([successor.created_by_uid; 4])
        {
            return Err(refuse());
        }
        Ok(())
    }

    pub(super) fn checked_process(
        &self,
        row: &DeploymentRow,
        number: u32,
        retained: Option<&Path>,
    ) -> Result<ComponentRow, ProtocolError> {
        if row.source != "worktree"
            || row.current_generation != Some(number)
            || row.created_by_uid == 0
            || row.public
            || row.domain.is_some()
            || row.domain_override.is_some()
            || DeploymentStore::deployment_id(&row.worktree_id, &row.name, &row.source)
                != row.deployment_id
        {
            return Err(refuse());
        }
        self.registry.ensure_deployment_execution_available(
            &row.repository_id,
            &row.worktree_id,
            &row.deployment_id,
        )?;
        let specification = stored_deployment_specification(row)?;
        let [spec] = specification.components.as_slice() else {
            return Err(refuse());
        };
        match (retained, spec.persistent_paths.as_slice()) {
            (None, []) => {}
            (Some(expected), [path])
                if expected.as_os_str() == Path::new(path).as_os_str()
                    && crate::deployment_state::retained::valid_relative(expected)
                    && !specification.public
                    && specification.domains.is_empty() => {}
            _ => {
                return Err(ProtocolError::new(
                    ErrorCode::ConfigurationConflict,
                    "A detached process with persistent_paths requires a fresh version 3 review of the same single private file declaration on every owner. Keep its checkout and data in place.",
                ));
            }
        }
        let mut components = self.store.components(&row.deployment_id)?;
        if components.len() != 1
            || spec.kind != ComponentKind::Process
            || spec.wants_port
            || spec.route
            || spec.database.is_some()
            || spec.shared_from.is_some()
            || !spec.volumes.is_empty()
            || !spec.depends_on.is_empty()
        {
            return Err(refuse());
        }
        let component = components.pop().ok_or_else(refuse)?;
        let unit = process_unit_name(
            &self.config.deploy_unit_prefix(),
            &row.deployment_id,
            &spec.name,
            number,
        );
        let generation = self
            .store
            .generation(&row.deployment_id, number)?
            .ok_or_else(refuse)?;
        if component.name != spec.name
            || component.kind != "process"
            || component.generation != Some(number)
            || component.binding_kind.as_deref() != Some("unit")
            || component.binding_identity.as_deref() != Some(unit.as_str())
            || generation.state != "current"
            || generation.dirty
            || generation.commit_hash.is_none()
            || generation.path != self.worktree_path(&row.worktree_id)?
        {
            return Err(refuse());
        }
        let (path, repository, worktree) = self.registry.observed_worktree(
            &generation.path,
            Some((
                row.created_by_uid,
                primary_gid(row.created_by_uid).map_err(systemd_error)?,
            )),
        )?;
        if path != generation.path || repository != row.repository_id || worktree != row.worktree_id
        {
            return Err(refuse());
        }
        Ok(component)
    }
}
