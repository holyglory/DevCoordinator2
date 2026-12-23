//! Closed module cohort proof boundary.
use super::*;

impl Plan {
    pub(in crate::repository::relocation) fn receipt_members(
        &self,
    ) -> Result<(Vec<api::ModuleMember>, Vec<api::ModuleHistory>), ProtocolError> {
        let mut actual = Vec::new();
        let mut historical = Vec::new();
        for module in &self.modules {
            for member in &module.members {
                let binding = member.binding.as_ref().ok_or_else(inventory_error)?;
                if let Some(endpoint) = &member.endpoint {
                    actual.push(api::ModuleMember {
                        repository_id: binding.repository_id.clone(),
                        worktree_id: binding
                            .native_worktree_id
                            .clone()
                            .ok_or_else(inventory_error)?,
                        module_relative_path: path_text(&module.source_relative)?,
                        git_common_relative_path: path_text(&module.common_relative)?,
                        old_path: path_text(&endpoint.old)?,
                        new_path: path_text(&endpoint.new)?,
                        role: if endpoint.contained {
                            "canonical_module"
                        } else {
                            "module_worktree"
                        }
                        .into(),
                    });
                } else {
                    historical.push(api::ModuleHistory {
                        repository_id: binding.repository_id.clone(),
                        checkout_id: binding.checkout_id.clone(),
                        registered_worktree_id: binding.native_worktree_id.clone(),
                        module_relative_path: path_text(&module.source_relative)?,
                        git_common_relative_path: path_text(&module.common_relative)?,
                        private_git_relative_path: path_text(&member.private_relative)?,
                        last_path: path_text(&member.membership.path)?,
                        recorded_head: member.membership.head.clone(),
                    });
                }
            }
        }
        Ok((actual, historical))
    }
}

#[cfg(target_os = "linux")]
impl Plan {
    pub(in crate::repository::relocation) fn hash_inputs(
        &self,
        source: &Path,
    ) -> Result<HashInputs, ProtocolError> {
        let location = if source == self.owner.old {
            Location::Original
        } else if source == self.owner.new {
            Location::Moved
        } else {
            return Err(blocked(
                "module fingerprint source differs from its exact owning receipt",
            ));
        };
        self.require_bindings(location)?;
        let mut inputs = HashInputs {
            owner: source.to_owned(),
            external: Vec::new(),
            repairs: std::collections::BTreeMap::new(),
        };
        for module in &self.modules {
            for member in &module.members {
                let Some(endpoint) = &member.endpoint else {
                    continue;
                };
                if endpoint.contained {
                    continue;
                }
                let worktree = match location {
                    Location::Original => &endpoint.old,
                    Location::Moved => &endpoint.new,
                };
                let private = source.join(&member.private_relative);
                inputs.external.push(worktree.clone());
                inputs.repairs.insert(
                    worktree.join(".git"),
                    Repair {
                        base: worktree.clone(),
                        expected: private.clone(),
                        gitfile: true,
                    },
                );
                inputs.repairs.insert(
                    private.join("gitdir"),
                    Repair {
                        base: private.clone(),
                        expected: worktree.join(".git"),
                        gitfile: false,
                    },
                );
            }
        }
        Ok(inputs)
    }

    pub(in crate::repository::relocation) fn bind_hash(
        &self,
        digest: &mut Sha256,
    ) -> Result<(), ProtocolError> {
        let encoded = serde_json::to_vec(self).map_err(|_| inventory_error())?;
        digest.update((encoded.len() as u64).to_be_bytes());
        digest.update(encoded);
        Ok(())
    }

    pub(in crate::repository::relocation) fn verify_discovered(
        &self,
        source: &Path,
        observed: &[DiscoveredModule],
    ) -> Result<(), ProtocolError> {
        let location = if source == self.owner.old {
            Location::Original
        } else if source == self.owner.new {
            Location::Moved
        } else {
            return Err(inventory_error());
        };
        self.require_bindings(location)?;
        if observed.len() != self.modules.len() {
            return Err(blocked(
                "module graph changed after its closed native capture",
            ));
        }
        for (node, module) in observed.iter().zip(&self.modules) {
            if node.worktree_relative != module.source_relative
                || node.common_relative != module.common_relative
            {
                return Err(blocked(
                    "module graph canonical source or administration changed",
                ));
            }
            let current = memberships(&node.membership_porcelain)?;
            if current.len() != module.members.len() {
                return Err(blocked(
                    "module native membership changed during relocation",
                ));
            }
            let canonical = source.join(&module.source_relative);
            let common = source.join(&module.common_relative);
            let mut expected = std::collections::BTreeMap::new();
            for (index, member) in module.members.iter().enumerate() {
                let path = if index == 0 {
                    canonical.clone()
                } else if let Some(endpoint) = &member.endpoint {
                    match location {
                        Location::Original => endpoint.old.clone(),
                        Location::Moved => endpoint.new.clone(),
                    }
                } else {
                    member.membership.path.clone()
                };
                let mut record = member.membership.clone();
                record.path = path.clone();
                expected.insert(path, record);
            }
            for (index, mut record) in current.into_iter().enumerate() {
                if index == 0 {
                    if record.path != canonical && record.path != common {
                        return Err(inventory_error());
                    }
                    record.path = canonical.clone();
                }
                if expected.remove(&record.path).as_ref() != Some(&record) {
                    return Err(blocked(
                        "module HEAD, branch, lock or retained membership changed",
                    ));
                }
            }
            if !expected.is_empty() {
                return Err(inventory_error());
            }
        }
        Ok(())
    }
}
