//! Closed module cohort accounting boundary.
use super::*;

impl Plan {
    pub(in crate::repository::relocation) fn reserve(
        &self,
        connection: &Connection,
        relocation: &str,
        project: &str,
        uid: u32,
        now: &str,
        actor: &str,
    ) -> Result<(), DatabaseError> {
        self.validate_destinations(connection, project)?;
        self.require_bindings(Location::Original)
            .map_err(DatabaseError::Domain)?;
        self.assert_artifacts(connection)?;
        self.assert_idle(connection)?;
        for module in &self.modules {
            let repository = module
                .repository_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let source = module
                .source_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let canonical = self.owner.old.join(&module.source_relative);
            let name = module.source_relative.to_string_lossy();
            // Register the true canonical module source first. The public
            // resolver is deliberately unchanged; only this proven cohort can
            // bind an explicit common directory distinct from root/.git.
            for member in &module.members {
                if let Some(endpoint) = &member.endpoint {
                    let native = NativeIdentity {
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
                    };
                    let found = registration_for_info(
                        connection,
                        &WorktreeInfo {
                            repository_root: canonical.clone(),
                            worktree_root: endpoint.old.clone(),
                        },
                        &native,
                        Some((uid, now)),
                    )?;
                    let saved = member
                        .binding
                        .as_ref()
                        .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                    if found.repository_id != *repository
                        || saved.native_worktree_id.as_deref() != Some(found.worktree_id.as_str())
                    {
                        return Err(blocked(
                            "module native registration changed after the prepared preview",
                        )
                        .into());
                    }
                }
            }
            connection.execute("INSERT INTO project_sources(project_id,repository_id,name,primary_checkout_id,refresh_state) VALUES($1,$2,$3,$4,'local') ON CONFLICT(project_id,repository_id) DO NOTHING",(project,source,name.as_ref(),module.members[0].binding.as_ref().ok_or_else(||DatabaseError::Domain(inventory_error()))?.checkout_id.as_str()))?;
            connection.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES($1,$2,$3) ON CONFLICT(project_id,physical_repository_id) DO NOTHING",(project,source,repository))?;
            for member in &module.members {
                let binding = member
                    .binding
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                let path = member
                    .endpoint
                    .as_ref()
                    .map_or(&member.membership.path, |endpoint| &endpoint.old);
                let prior:Option<(u64,String)>=connection.query_row("SELECT revision,record_json::text FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2",(project,&binding.checkout_id),|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
                if prior.as_ref().map(|row| row.0) != binding.prior_revision
                    || prior
                        .as_ref()
                        .map(|row| lower_hex(&Sha256::digest(row.1.as_bytes())))
                        != binding.prior_record_sha256
                {
                    return Err(
                        blocked("module project checkout metadata changed after prepare").into(),
                    );
                }
                if prior.is_none() {
                    let roots=connection.prepare("SELECT absolute_path FROM project_roots WHERE project_id=$1 AND kind='source' ORDER BY length(absolute_path) DESC")?.query_map([project],|row|row.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
                    let relative = roots
                        .iter()
                        .find_map(|root| path.strip_prefix(root).ok())
                        .map(|relative| relative.to_string_lossy().into_owned())
                        .unwrap_or_else(|| {
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        });
                    let mut checkout = crate::project::empty_checkout(
                        &binding.checkout_id,
                        source,
                        path.to_str()
                            .ok_or_else(|| DatabaseError::Domain(inventory_error()))?,
                        relative,
                        "source".into(),
                        if member
                            .endpoint
                            .as_ref()
                            .is_some_and(|endpoint| endpoint.contained)
                        {
                            if source == repository {
                                "primary"
                            } else {
                                "clone"
                            }
                        } else {
                            "worktree"
                        },
                    );
                    checkout.exists = Some(member.endpoint.is_some());
                    checkout.head = member.membership.head.clone();
                    checkout.branch_name = member.membership.branch.clone();
                    checkout.registration_state = if member.endpoint.is_some() {
                        "registered"
                    } else {
                        "unregistered"
                    }
                    .into();
                    checkout.protection_reasons = vec![
                        if member.endpoint.is_some() {
                            "module source belongs to a closed owner relocation"
                        } else {
                            "retained absent module membership has no native working-tree identity"
                        }
                        .into(),
                    ];
                    checkout.owner = Some(format!("uid:{uid}"));
                    checkout.intent = Some(
                        "Preserve the exact owning module graph during source relocation".into(),
                    );
                    let json = serde_json::to_string(&checkout)
                        .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                    connection.execute("INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,protected_role,branch_name,head,exists_on_disk,owner,intent,record_json,updated_at,updated_by,registration_state) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",crate::database::params![project,binding.checkout_id,source,repository,path_text(path).map_err(DatabaseError::Domain)?,checkout.role,if checkout.role=="primary"{Some("primary")}else{None},checkout.branch_name,checkout.head,checkout.exists,checkout.owner,checkout.intent,json,now,actor,checkout.registration_state])?;
                } else {
                    let changed=connection.execute("UPDATE project_checkouts SET revision=revision+1,record_json=jsonb_set(record_json,'{revision}',to_jsonb(revision+1)),updated_at=$3,updated_by=$4 WHERE project_id=$1 AND worktree_id=$2 AND revision=$5",(project,&binding.checkout_id,now,actor,binding.prior_revision))?;
                    if changed != 1 {
                        return Err(blocked(
                            "module checkout revision changed before its reservation",
                        )
                        .into());
                    }
                }
                let (reserved_revision,reserved_record):(u64,String)=connection.query_row("SELECT revision,record_json::text FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2",(project,&binding.checkout_id),|row|Ok((row.get(0)?,row.get(1)?)))?;
                if Some(reserved_revision) != binding.prior_revision.unwrap_or(0).checked_add(1) {
                    return Err(blocked("module checkout revision cannot be reserved").into());
                }
                let kind = if member
                    .endpoint
                    .as_ref()
                    .is_some_and(|endpoint| endpoint.contained)
                {
                    "canonical"
                } else if member.endpoint.is_some() {
                    "external"
                } else {
                    "historical"
                };
                let encoded = serde_json::to_string(member)
                    .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                connection.execute("INSERT INTO relocation_module_members(relocation_id,project_id,module_repository_id,checkout_id,native_worktree_id,kind,module_relative_path,git_common_relative_path,private_git_relative_path,old_path,new_path,root_identity,git_identity,verified_location,location_verified_at,checkout_revision,checkout_record_sha256,native_json) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)",crate::database::params![relocation,project,repository,binding.checkout_id,binding.native_worktree_id,kind,path_text(&module.source_relative).map_err(DatabaseError::Domain)?,path_text(&module.common_relative).map_err(DatabaseError::Domain)?,path_text(&member.private_relative).map_err(DatabaseError::Domain)?,path_text(path).map_err(DatabaseError::Domain)?,member.endpoint.as_ref().map(|endpoint|path_text(&endpoint.new)).transpose().map_err(DatabaseError::Domain)?,member.endpoint.as_ref().map(|endpoint|endpoint.source.identity.clone()),member.private.identity,if member.endpoint.is_some(){"original"}else{"absent"},now,reserved_revision,lower_hex(&Sha256::digest(reserved_record.as_bytes())),encoded])?;
                connection.execute("INSERT INTO project_events(project_id,repository_id,physical_repository_id,target_id,kind,summary,actor,at) VALUES($1,$2,$3,$4,'module.relocation_prepared','Native module source and retained membership captured for one owning relocation',$5,$6)",(project,source,repository,&binding.checkout_id,actor,now))?;
            }
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn commit_members(
        &self,
        connection: &Connection,
        relocation: &str,
        project: &str,
        now: &str,
        actor: &str,
    ) -> Result<(), DatabaseError> {
        self.require_bindings(Location::Moved)
            .map_err(DatabaseError::Domain)?;
        self.validate_destinations(connection, project)?;
        self.assert_reservation(connection, relocation, project)?;
        let roots = connection.prepare("SELECT absolute_path FROM project_roots WHERE project_id=$1 AND kind='source' ORDER BY length(absolute_path) DESC")?.query_map([project], |row| row.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
        for module in &self.modules {
            let repository = module
                .repository_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let source = module
                .source_id
                .as_ref()
                .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
            let original = self.owner.old.join(&module.source_relative);
            let target = self.owner.new.join(&module.source_relative);
            let changed=connection.execute("UPDATE repositories SET root_path=$1,last_seen_at=$2 WHERE repository_id=$3 AND root_path=$4",(path_text(&target).map_err(DatabaseError::Domain)?,now,repository,path_text(&original).map_err(DatabaseError::Domain)?))?;
            if changed != 1 {
                return Err(blocked("module repository path changed before commit").into());
            }
            for member in &module.members {
                let binding = member
                    .binding
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                let Some(endpoint) = &member.endpoint else {
                    continue;
                };
                let id = binding
                    .native_worktree_id
                    .as_ref()
                    .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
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
                let changed=connection.execute("UPDATE worktrees SET worktree_path=$1,last_seen_at=$2 WHERE worktree_id=$3 AND repository_id=$4 AND worktree_path=$5",(path_text(&endpoint.new).map_err(DatabaseError::Domain)?,now,id,repository,path_text(&endpoint.old).map_err(DatabaseError::Domain)?))?;
                if changed != 1 {
                    return Err(blocked("module working-tree path changed before commit").into());
                }
                let (revision,raw):(u64,String)=connection.query_row("SELECT revision,record_json::text FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2 FOR UPDATE",(project,&binding.checkout_id),|row|Ok((row.get(0)?,row.get(1)?)))?;
                let mut record: devcoordinator2_api::project::Checkout = serde_json::from_str(&raw)
                    .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                record.absolute_path =
                    Some(path_text(&endpoint.new).map_err(DatabaseError::Domain)?);
                record.relative_path = roots
                    .iter()
                    .find_map(|root| endpoint.new.strip_prefix(root).ok())
                    .map(|relative| relative.to_string_lossy().into_owned())
                    .ok_or_else(|| {
                        DatabaseError::Domain(blocked("module target lost its project source root"))
                    })?;
                record.root_kind = "source".into();
                record.exists = Some(true);
                record.revision = record.revision.checked_add(1).ok_or_else(|| {
                    DatabaseError::Domain(blocked("module checkout revision exhausted"))
                })?;
                let encoded = serde_json::to_string(&record)
                    .map_err(|_| DatabaseError::Domain(inventory_error()))?;
                let changed=connection.execute("UPDATE project_checkouts SET absolute_path=$1,exists_on_disk=true,revision=revision+1,record_json=$2,updated_at=$3,updated_by=$4 WHERE project_id=$5 AND worktree_id=$6 AND revision=$7",crate::database::params![record.absolute_path,encoded,now,actor,project,binding.checkout_id,revision])?;
                if changed != 1 {
                    return Err(blocked("module checkout changed during commit").into());
                }
                connection.execute("UPDATE relocation_module_members SET verified_location='moved',location_verified_at=$1 WHERE relocation_id=$2 AND checkout_id=$3",(now,relocation,&binding.checkout_id))?;
                connection.execute("INSERT INTO registry_path_aliases(old_path,repository_id,worktree_id,new_path,relocation_id,created_at) VALUES($1,$2,$3,$4,$5,$6)",crate::database::params![path_text(&endpoint.old).map_err(DatabaseError::Domain)?,repository,id,path_text(&endpoint.new).map_err(DatabaseError::Domain)?,relocation,now])?;
                if !endpoint.contained {
                    let now_ms =
                        OffsetDateTime::now_utc().unix_timestamp_nanos().max(0) as u64 / 1_000_000;
                    crate::storage::relocate_source_paths(
                        connection,
                        &endpoint.old,
                        &endpoint.new,
                        relocation,
                        now_ms,
                    )?;
                }
                connection.execute("INSERT INTO project_events(project_id,repository_id,physical_repository_id,target_id,kind,summary,actor,at) VALUES($1,$2,$3,$4,'module.relocated','Module working tree moved with native identity and retained history preserved',$5,$6)",(project,source,repository,&binding.checkout_id,actor,now))?;
            }
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn validate_destinations(
        &self,
        connection: &Connection,
        project: &str,
    ) -> Result<(), DatabaseError> {
        let roots=connection.prepare("SELECT absolute_path FROM project_roots WHERE project_id=$1 AND kind='source' ORDER BY root_id")?.query_map([project],|row|row.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
        let mut sources = connection
            .prepare("SELECT repository_id FROM project_sources WHERE project_id=$1")?
            .query_map([project], |row| row.get::<_, String>(0))?
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        sources.extend(
            self.modules
                .iter()
                .filter_map(|module| module.source_id.clone()),
        );
        if sources.len() > 128 {
            return Err(blocked(
                "module cohort would exceed the owning project's existing source inventory bound",
            )
            .into());
        }
        for module in &self.modules {
            for member in &module.members {
                let Some(endpoint) = &member.endpoint else {
                    continue;
                };
                if !roots
                    .iter()
                    .any(|root| endpoint.new.starts_with(root) && endpoint.new != Path::new(root))
                {
                    return Err(blocked("every module cohort target must remain under an explicit owning project source root").into());
                }
                let collision:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_path=$1 AND worktree_path<>$2) OR EXISTS(SELECT 1 FROM project_checkouts WHERE absolute_path=$1 AND absolute_path<>$2) OR EXISTS(SELECT 1 FROM registry_path_aliases WHERE old_path=$1)",(path_text(&endpoint.new).map_err(DatabaseError::Domain)?,path_text(&endpoint.old).map_err(DatabaseError::Domain)?),|row|row.get(0))?;
                if collision {
                    return Err(blocked("module cohort target is already bound to another checkout or historical locator").into());
                }
            }
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn preview_identities(
        &mut self,
        connection: &Connection,
        project: &str,
    ) -> Result<(), DatabaseError> {
        self.require_bindings(Location::Original)
            .map_err(DatabaseError::Domain)?;
        for module in &mut self.modules {
            let canonical = self.owner.old.join(&module.source_relative);
            let mut repository_id: Option<String> = None;
            for member in &mut module.members {
                let (checkout_id, native_worktree_id, current_repository) = if let Some(endpoint) =
                    &member.endpoint
                {
                    let native = NativeIdentity {
                        repository_root: module.source.identity.clone(),
                        common: module.common.identity.clone(),
                        worktree_root: endpoint.source.identity.clone(),
                        git: member.private.identity.clone(),
                        git_relative: member
                            .private_relative
                            .strip_prefix(&module.common_relative)
                            .map_err(|_| DatabaseError::Domain(inventory_error()))?
                            .to_str()
                            .ok_or_else(|| DatabaseError::Domain(inventory_error()))?
                            .into(),
                    };
                    let info = WorktreeInfo {
                        repository_root: canonical.clone(),
                        worktree_root: endpoint.old.clone(),
                    };
                    let registered = registration_for_info(connection, &info, &native, None)?;
                    (
                        registered.worktree_id.clone(),
                        Some(registered.worktree_id),
                        registered.repository_id,
                    )
                } else {
                    let owner = repository_id
                        .as_ref()
                        .ok_or_else(|| DatabaseError::Domain(inventory_error()))?;
                    let prior:Option<(String,String)> = connection.query_row("SELECT worktree_id,repository_id FROM worktrees WHERE worktree_path=$1",[path_text(&member.membership.path).map_err(DatabaseError::Domain)?],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
                    if prior
                        .as_ref()
                        .is_some_and(|(_, repository)| repository != owner)
                    {
                        return Err(blocked(
                            "historical module membership belongs to another registered source",
                        )
                        .into());
                    }
                    let known = prior.map(|(id, _)| id);
                    let metadata = known.clone().unwrap_or_else(|| {
                        format!(
                            "missing-module-{}",
                            &lower_hex(&Sha256::digest(member.private.identity.as_bytes()))[..16]
                        )
                    });
                    (metadata, known, owner.clone())
                };
                if repository_id
                    .as_ref()
                    .is_some_and(|id| id != &current_repository)
                {
                    return Err(blocked(
                        "module member identities do not share the exact canonical module source",
                    )
                    .into());
                }
                repository_id = Some(current_repository.clone());
                let source:Option<String> = connection.query_row("SELECT repository_id FROM project_repository_memberships WHERE project_id=$1 AND physical_repository_id=$2",(project,&current_repository),|row|row.get(0)).optional()?;
                let source = source.unwrap_or_else(|| current_repository.clone());
                if module.source_id.as_ref().is_some_and(|id| id != &source) {
                    return Err(
                        blocked("module project source ownership changed during capture").into(),
                    );
                }
                module.source_id = Some(source.clone());
                let path = member
                    .endpoint
                    .as_ref()
                    .map_or(&member.membership.path, |endpoint| &endpoint.old);
                let prior:Option<(String,String,String,u64,String)> = connection.query_row("SELECT worktree_id,repository_id,physical_repository_id,revision,record_json::text FROM project_checkouts WHERE project_id=$1 AND absolute_path=$2",(project,path_text(path).map_err(DatabaseError::Domain)?),|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).optional()?;
                let checkout_id = if member.endpoint.is_none() {
                    prior
                        .as_ref()
                        .map(|row| row.0.clone())
                        .unwrap_or(checkout_id)
                } else {
                    checkout_id
                };
                if prior.as_ref().is_some_and(|row| {
                    row.0 != checkout_id || row.1 != source || row.2 != current_repository
                }) {
                    return Err(blocked("module checkout has an unverified or foreign project identity; preserve its metadata").into());
                }
                let other:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_checkouts WHERE worktree_id=$1 AND project_id<>$2)",(&checkout_id,project),|row|row.get(0))?;
                if other {
                    return Err(blocked("module member belongs to another project and requires coordinated owner authorization").into());
                }
                member.binding = Some(Binding {
                    repository_id: current_repository,
                    checkout_id,
                    native_worktree_id,
                    prior_revision: prior.as_ref().map(|row| row.3),
                    prior_record_sha256: prior
                        .map(|row| lower_hex(&Sha256::digest(row.4.as_bytes()))),
                });
            }
            module.repository_id = repository_id;
        }
        self.capture_artifacts(connection)?;
        self.validate_destinations(connection, project)?;
        Ok(())
    }
}
