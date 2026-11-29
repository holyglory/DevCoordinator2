//! Closed module cohort native boundary.
use super::*;

impl Plan {
    pub(in crate::repository::relocation) fn capture(
        old: &Path,
        new: &Path,
        requested: &[api::ModuleMemberMove],
        principal: (u32, u32),
    ) -> Result<Self, ProtocolError> {
        if requested.len() > MAX_MEMBERS {
            return Err(blocked(
                "module cohort exceeds its bounded member inventory",
            ));
        }
        let owner = Endpoint::external(old.to_owned(), new.to_owned())?;
        let source = crate::storage::fs::open_directory(old)?;
        let discovered = fingerprint_v3::discover_module_group(old, principal)?;
        let mut destinations = std::collections::BTreeMap::new();
        for entry in requested {
            let from = PathBuf::from(&entry.old_path);
            let target = PathBuf::from(&entry.new_path);
            validate_absolute_path(&from).map_err(|_| inventory_error())?;
            validate_absolute_path(&target).map_err(|_| inventory_error())?;
            if destinations.insert(from, target).is_some() {
                return Err(blocked(
                    "module cohort selects a working tree more than once",
                ));
            }
        }
        let mut plan = Self {
            schema: 1,
            owner,
            modules: Vec::new(),
            artifacts: Vec::new(),
        };
        let mut source_identities =
            std::collections::BTreeSet::from([plan.owner.source.identity.clone()]);
        let mut private_identities = std::collections::BTreeSet::new();
        let mut total = 0usize;
        let mut additional = 0usize;
        for node in discovered {
            let actual = old.join(&node.worktree_relative);
            let common_path = old.join(&node.common_relative);
            let canonical = Directory::capture(&actual)?;
            let common = Directory::capture(&common_path)?;
            let records = memberships(&node.membership_porcelain)?;
            if canonical.device != plan.owner.source.device
                || common.device != plan.owner.source.device
                || !source_identities.insert(canonical.identity.clone())
                || !private_identities.insert(common.identity.clone())
                || records[0].bare
                || (records[0].path != actual && records[0].path != common_path)
            {
                return Err(blocked(
                    "module canonical source or common administration is outside the closed owner graph",
                ));
            }
            let canonical_source = crate::storage::fs::open_directory(&actual)?;
            if pointer(&canonical_source, Path::new(".git"), &actual, true)? != common_path {
                return Err(blocked(
                    "module canonical working tree does not point to its exact contained administration",
                ));
            }
            let mut admin = std::collections::BTreeMap::<PathBuf, (PathBuf, Directory)>::new();
            let private_root = common_path.join("worktrees");
            if !crate::storage::fs::absent(&private_root)? {
                let directory = crate::storage::fs::open_directory(&private_root)?;
                let mut names =
                    rustix::fs::Dir::read_from(&directory).map_err(|_| inventory_error())?;
                for entry in &mut names {
                    let entry = entry.map_err(|_| inventory_error())?;
                    let bytes = entry.file_name().to_bytes();
                    if bytes == b"." || bytes == b".." {
                        continue;
                    }
                    let name = std::str::from_utf8(bytes).map_err(|_| inventory_error())?;
                    let relative = node.common_relative.join("worktrees").join(name);
                    let absolute = old.join(&relative);
                    let identity = Directory::capture(&absolute)?;
                    if identity.device != common.device
                        || !private_identities.insert(identity.identity.clone())
                    {
                        return Err(blocked(
                            "module private Git administration is mounted or aliased",
                        ));
                    }
                    let backlink = pointer(&source, &relative.join("gitdir"), &absolute, false)?;
                    if backlink.file_name() != Some(OsStr::new(".git"))
                        || pointer(&source, &relative.join("commondir"), &absolute, false)?
                            != common_path
                    {
                        return Err(blocked(
                            "module private administration has an invalid common directory or worktree backlink",
                        ));
                    }
                    let worktree = backlink.parent().ok_or_else(inventory_error)?.to_owned();
                    if admin.insert(worktree, (relative, identity)).is_some()
                        || admin.len() > MAX_MEMBERS
                    {
                        return Err(inventory_error());
                    }
                }
            }
            let canonical_endpoint =
                Endpoint::contained(actual.clone(), new.join(&node.worktree_relative))?;
            let mut module = Module {
                source_relative: node.worktree_relative,
                common_relative: node.common_relative.clone(),
                source: canonical,
                common: common.clone(),
                members: vec![Member {
                    membership: records[0].clone(),
                    private_relative: node.common_relative,
                    private: common,
                    endpoint: Some(canonical_endpoint),
                    binding: None,
                }],
                repository_id: None,
                source_id: None,
            };
            total += 1;
            for record in records.into_iter().skip(1) {
                total += 1;
                additional += 1;
                if total > MAX_MEMBERS || record.bare {
                    return Err(inventory_error());
                }
                let (private_relative, private) = admin.remove(&record.path).ok_or_else(|| {
                    blocked("module native membership and private backlinks disagree")
                })?;
                let endpoint = if crate::storage::fs::absent(&record.path)? {
                    if destinations.contains_key(&record.path) {
                        return Err(blocked(
                            "an absent historical module membership cannot be assigned a fabricated move target",
                        ));
                    }
                    None
                } else {
                    if record.locked || record.path.starts_with(old) || record.path.starts_with(new)
                    {
                        return Err(blocked(
                            "locked or nested additional module working trees require separate reviewed coordination",
                        ));
                    }
                    let target = destinations.remove(&record.path).ok_or_else(|| blocked("module cohort must select every actual external working tree exactly once"))?;
                    let endpoint = Endpoint::external(record.path.clone(), target)?;
                    if endpoint.source.device != plan.owner.source.device
                        || !source_identities.insert(endpoint.source.identity.clone())
                    {
                        return Err(blocked(
                            "module cohort external working tree is cross-device or aliased",
                        ));
                    }
                    let directory = crate::storage::fs::open_directory(&record.path)?;
                    if pointer(&directory, Path::new(".git"), &record.path, true)?
                        != old.join(&private_relative)
                    {
                        return Err(blocked(
                            "module external working tree has a foreign or replaced private Git pointer",
                        ));
                    }
                    Some(endpoint)
                };
                module.members.push(Member {
                    membership: record,
                    private_relative,
                    private,
                    endpoint,
                    binding: None,
                });
            }
            if !admin.is_empty() {
                return Err(blocked(
                    "module common administration contains an unaccounted worktree record",
                ));
            }
            plan.modules.push(module);
        }
        if plan.modules.is_empty()
            || total > MAX_MEMBERS
            || additional == 0
            || !destinations.is_empty()
        {
            return Err(blocked(
                "module cohort request does not match a complete external or retained membership graph",
            ));
        }
        let external = plan
            .modules
            .iter()
            .flat_map(|module| &module.members)
            .filter_map(|member| member.endpoint.as_ref())
            .filter(|endpoint| !endpoint.contained)
            .collect::<Vec<_>>();
        for (index, endpoint) in external.iter().enumerate() {
            if endpoint.new.starts_with(old) || endpoint.new.starts_with(new) {
                return Err(blocked(
                    "module external targets must remain outside the moving owner tree",
                ));
            }
            for other in external.iter().skip(index + 1) {
                if [&endpoint.old, &endpoint.new].iter().any(|a| {
                    [&other.old, &other.new]
                        .iter()
                        .any(|b| a.starts_with(b) || b.starts_with(a))
                }) {
                    return Err(blocked("module cohort source or target trees overlap"));
                }
            }
        }
        plan.require_bindings(Location::Original)?;
        Ok(plan)
    }

    pub(in crate::repository::relocation) fn require_location(
        &self,
        expected: Location,
    ) -> Result<(), ProtocolError> {
        if self.schema != 1 || self.owner.location()? != expected {
            return Err(blocked(
                "module owning checkout has not reached the required cohort location",
            ));
        }
        for module in &self.modules {
            for member in &module.members {
                if let Some(endpoint) = &member.endpoint {
                    if endpoint.location()? != expected {
                        return Err(blocked(
                            "every module member must reach the same complete cohort phase",
                        ));
                    }
                } else if !crate::storage::fs::absent(&member.membership.path)? {
                    return Err(blocked(
                        "an absent historical module path was reused; preserve the replacement",
                    ));
                }
            }
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn require_bindings(
        &self,
        expected: Location,
    ) -> Result<(), ProtocolError> {
        self.require_location(expected)?;
        let owner = match expected {
            Location::Original => &self.owner.old,
            Location::Moved => &self.owner.new,
        };
        for module in &self.modules {
            let common = owner.join(&module.common_relative);
            let canonical = owner.join(&module.source_relative);
            module.common.unchanged(&common)?;
            module.source.unchanged(&canonical)?;
            let directory = crate::storage::fs::open_directory(&canonical)?;
            if pointer(&directory, Path::new(".git"), &canonical, true)? != common {
                return Err(blocked(
                    "module canonical Git pointer has not been repaired for the complete cohort phase",
                ));
            }
            for member in &module.members {
                let private = owner.join(&member.private_relative);
                member.private.unchanged(&private)?;
                if member.private_relative == module.common_relative {
                    continue;
                }
                let directory = crate::storage::fs::open_directory(&private)?;
                if pointer(&directory, Path::new("commondir"), &private, false)? != common {
                    return Err(blocked(
                        "module member common-directory pointer differs from its captured owner",
                    ));
                }
                let worktree = if let Some(endpoint) = &member.endpoint {
                    match expected {
                        Location::Original => &endpoint.old,
                        Location::Moved => &endpoint.new,
                    }
                } else {
                    &member.membership.path
                };
                if pointer(&directory, Path::new("gitdir"), &private, false)?
                    != worktree.join(".git")
                {
                    return Err(blocked(
                        "module private backlink has not been repaired for the complete cohort phase",
                    ));
                }
                if member.endpoint.is_some() {
                    let directory = crate::storage::fs::open_directory(worktree)?;
                    if pointer(&directory, Path::new(".git"), worktree, true)? != private {
                        return Err(blocked(
                            "module working-tree pointer has not been repaired for the complete cohort phase",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
