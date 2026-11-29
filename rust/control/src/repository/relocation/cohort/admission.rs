//! Closed module cohort admission boundary.
use super::*;

type ReservedCheckout = (u64, String, u64, String, String, String, String, String);

impl Plan {
    pub(in crate::repository::relocation) fn assert_reservation(
        &self,
        connection: &Connection,
        relocation: &str,
        project: &str,
    ) -> Result<(), DatabaseError> {
        let mut count = 0usize;
        for module in &self.modules {
            let source = module
                .source_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            for member in &module.members {
                let binding = member
                    .binding
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                let row:Option<ReservedCheckout>=connection.query_row("SELECT g.checkout_revision,g.checkout_record_sha256,c.revision,c.record_json::text,c.repository_id,c.physical_repository_id,c.absolute_path,g.native_json::text FROM relocation_module_members g JOIN project_checkouts c ON c.project_id=g.project_id AND c.worktree_id=g.checkout_id WHERE g.relocation_id=$1 AND g.project_id=$2 AND g.checkout_id=$3",(relocation,project,&binding.checkout_id),|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?))).optional()?;
                let (reserved, hash, revision, record, logical, physical, path, native) = row
                    .ok_or_else(|| {
                        DatabaseError::Domain(blocked(
                            "module reservation or project checkout disappeared",
                        ))
                    })?;
                let expected_path = member
                    .endpoint
                    .as_ref()
                    .map_or(&member.membership.path, |endpoint| &endpoint.old);
                let expected_native = serde_json::to_value(member)
                    .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                let native: serde_json::Value = serde_json::from_str(&native)
                    .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                if Some(reserved) != binding.prior_revision.unwrap_or(0).checked_add(1)
                    || reserved != revision
                    || lower_hex(&Sha256::digest(record.as_bytes())) != hash
                    || &logical != source
                    || physical != binding.repository_id
                    || Path::new(&path) != expected_path
                    || native != expected_native
                {
                    return Err(blocked(
                        "captured module checkout ownership, revision or receipt changed",
                    )
                    .into());
                }
                count += 1;
            }
        }
        let observed: u64 = connection.query_row(
            "SELECT count(*) FROM relocation_module_members WHERE relocation_id=$1",
            [relocation],
            |row| row.get(0),
        )?;
        if observed != count as u64 {
            return Err(blocked("module reservation membership changed").into());
        }
        self.permitted_nested_ids(connection)?;
        self.assert_artifacts(connection)?;
        Ok(())
    }

    pub(in crate::repository::relocation) fn observe_members(
        &self,
        connection: &Connection,
        relocation: &str,
        project: &str,
        location: Location,
        now: &str,
    ) -> Result<(), DatabaseError> {
        self.require_bindings(location)
            .map_err(DatabaseError::Domain)?;
        self.assert_reservation(connection, relocation, project)?;
        for module in &self.modules {
            for member in &module.members {
                if member.endpoint.is_none() {
                    continue;
                }
                let binding = member
                    .binding
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                let changed=connection.execute("UPDATE relocation_module_members SET verified_location=$1,location_verified_at=$2 WHERE relocation_id=$3 AND checkout_id=$4",(match location {Location::Original=>"original",Location::Moved=>"moved"},now,relocation,&binding.checkout_id))?;
                if changed != 1 {
                    return Err(
                        blocked("module reservation changed during location observation").into(),
                    );
                }
            }
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn permitted_nested_ids(
        &self,
        connection: &Connection,
    ) -> Result<(Vec<String>, Vec<String>), DatabaseError> {
        let mut repositories = Vec::new();
        let mut worktrees = Vec::new();
        for module in &self.modules {
            let repository = module
                .repository_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let registered: Option<String> = connection
                .query_row(
                    "SELECT root_path FROM repositories WHERE repository_id=$1",
                    [repository],
                    |row| row.get(0),
                )
                .optional()?;
            let original = self.owner.old.join(&module.source_relative);
            let moved = self.owner.new.join(&module.source_relative);
            if registered
                .as_ref()
                .is_some_and(|path| Path::new(path) != original && Path::new(path) != moved)
            {
                return Err(
                    blocked("captured module repository path changed outside the cohort").into(),
                );
            }
            for member in &module.members {
                let binding = member
                    .binding
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                let Some(id) = &binding.native_worktree_id else {
                    continue;
                };
                let row: Option<(String, String)> = connection
                    .query_row(
                        "SELECT repository_id,worktree_path FROM worktrees WHERE worktree_id=$1",
                        [id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if let Some((owner, path)) = row {
                    let expected = member.endpoint.as_ref().map_or(
                        path == path_text(&member.membership.path)
                            .map_err(DatabaseError::Domain)?,
                        |endpoint| {
                            Path::new(&path) == endpoint.old || Path::new(&path) == endpoint.new
                        },
                    );
                    if &owner != repository || !expected {
                        return Err(
                            blocked("captured module checkout path or owner changed").into()
                        );
                    }
                    if let Some(endpoint) = &member.endpoint {
                        validate_native_bindings(
                            connection,
                            repository,
                            id,
                            &NativeIdentity {
                                repository_root: module.source.identity.clone(),
                                common: module.common.identity.clone(),
                                worktree_root: endpoint.source.identity.clone(),
                                git: member.private.identity.clone(),
                                git_relative: member
                                    .private_relative
                                    .strip_prefix(&module.common_relative)
                                    .map_err(|_| DatabaseError::Domain(inventory_error()))?
                                    .to_string_lossy()
                                    .into_owned(),
                            },
                        )?;
                    } else {
                        let git:Option<String>=connection.query_row("SELECT git_identity FROM worktree_native_identities WHERE worktree_id=$1",[id],|row|row.get(0)).optional()?;
                        if git
                            .as_ref()
                            .is_some_and(|git| git != &member.private.identity)
                        {
                            return Err(blocked("retained module private identity changed").into());
                        }
                    }
                }
                worktrees.push(id.clone());
            }
            repositories.push(repository.clone());
        }
        Ok((repositories, worktrees))
    }

    pub(in crate::repository::relocation) fn affected_paths(&self) -> Vec<PathBuf> {
        let mut paths = std::collections::BTreeSet::new();
        for module in &self.modules {
            for member in &module.members {
                if let Some(endpoint) = &member.endpoint {
                    paths.insert(endpoint.old.clone());
                    paths.insert(endpoint.new.clone());
                } else {
                    paths.insert(member.membership.path.clone());
                }
                paths.insert(self.owner.old.join(&member.private_relative));
                paths.insert(self.owner.new.join(&member.private_relative));
            }
        }
        paths.into_iter().collect()
    }

    pub(in crate::repository::relocation) fn assert_idle(
        &self,
        connection: &Connection,
    ) -> Result<(), DatabaseError> {
        for module in &self.modules {
            let repository = module
                .repository_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let canonical = module
                .members
                .first()
                .and_then(|member| member.binding.as_ref())
                .and_then(|binding| binding.native_worktree_id.as_ref())
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let mut paths = Vec::new();
            for member in &module.members {
                if let Some(endpoint) = &member.endpoint {
                    paths.push(endpoint.old.clone());
                    paths.push(endpoint.new.clone());
                    if !endpoint.contained {
                        let binding = member
                            .binding
                            .as_ref()
                            .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                        let actual = consumers::collect_for(
                            connection,
                            repository,
                            binding
                                .native_worktree_id
                                .as_ref()
                                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?,
                            &endpoint.old,
                            false,
                        )?;
                        if !actual.is_empty() {
                            return Err(blocked("an external module member has a deployment consumer requiring a separately verified rebind").into());
                        }
                    }
                }
                paths.push(self.owner.old.join(&member.private_relative));
                paths.push(self.owner.new.join(&member.private_relative));
            }
            let canonical_path = self.owner.old.join(&module.source_relative);
            let actual = consumers::collect_for_at(
                connection,
                repository,
                canonical,
                &canonical_path,
                true,
                None,
                false,
                consumers::DraftPolicy::default(),
            )?;
            if !actual.is_empty() {
                return Err(blocked("module common administration has a deployment consumer requiring coordinated source support").into());
            }
            inactive_resources(connection, repository, true, &paths)?;
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn assert_extra_activity(
        &self,
        registry: &Registry,
    ) -> Result<(), ProtocolError> {
        for module in &self.modules {
            let repository = module.repository_id.as_ref().ok_or_else(inventory_error)?;
            for member in &module.members {
                let Some(endpoint) = &member.endpoint else {
                    continue;
                };
                let old_busy = registry
                    .additional_archive_blockers
                    .first_blocker(repository, &endpoint.old)?
                    .is_some();
                let new_busy = registry
                    .additional_archive_blockers
                    .first_blocker(repository, &endpoint.new)?
                    .is_some();
                if old_busy || new_busy {
                    return Err(blocked(
                        "an active test or process still uses a module cohort member",
                    ));
                }
            }
        }
        Ok(())
    }
}
