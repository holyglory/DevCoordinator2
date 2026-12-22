//! Cleanup never separates resources that share a destructive effect.
//! Plans and workers use the same connected components, in reviewed order.
use super::{Caller, Locator, Record, StoredPlan, api, conflict, hash, json};
use crate::database::{Connection, DatabaseError};
use std::collections::{BTreeMap, BTreeSet};

fn coupled(a: &Record, b: &Record, reviewed_membership: bool) -> bool {
    a.resource_key == b.resource_key
        || a.artifact.dependencies.contains(&b.artifact.artifact_id)
        || b.artifact.dependencies.contains(&a.artifact.artifact_id)
        || a.ancestor_keys.contains(&b.resource_key)
        || b.ancestor_keys.contains(&a.resource_key)
        || a.owner_deployment.is_some() && a.owner_deployment == b.owner_deployment
        || a.recovery_lineage.is_some() && a.recovery_lineage == b.recovery_lineage
        || !(matches!(a.locator, Locator::Docker{..}) && matches!(b.locator, Locator::Docker{..}))
        && a.private_aliases.iter().any(|left| {
            b.private_aliases.iter().any(|right| left.starts_with(right) || right.starts_with(left))
        })
        // Only exact checkout review excludes selected siblings from every
        // recovery proof and binds their individual Git registration hashes.
        || !reviewed_membership && matches!((&a.locator, &b.locator),
            (Locator::Directory { git_root: Some(left), .. }, Locator::Directory { git_root: Some(right), .. })
            if a.artifact.kind == api::Kind::Worktree
                && b.artifact.kind == api::Kind::Worktree && left == right)
}

pub(super) fn groups(
    records: &[Record],
    atomic: bool,
    reviewed_membership: bool,
    targets: &[super::lifecycle::BoundCheckout],
) -> Vec<Vec<usize>> {
    if atomic {
        return vec![(0..records.len()).collect()];
    }
    let mut owners = BTreeMap::new();
    for target in targets {
        owners.insert(&target.artifact_id, &target.artifact_id);
        for output in target.selected_outputs() {
            owners.insert(&output.id, &target.artifact_id);
        }
    }
    let mut groups = Vec::new();
    let mut visited = vec![false; records.len()];
    for start in 0..records.len() {
        if visited[start] {
            continue;
        }
        let mut group = vec![start];
        visited[start] = true;
        let mut cursor = 0;
        while cursor < group.len() {
            let item = &records[group[cursor]];
            for (index, other) in records.iter().enumerate() {
                let same_checkout = owners
                    .get(&item.artifact.artifact_id)
                    .is_some_and(|id| owners.get(&other.artifact.artifact_id) == Some(id));
                if !visited[index] && (same_checkout || coupled(item, other, reviewed_membership)) {
                    visited[index] = true;
                    group.push(index);
                }
            }
            cursor += 1;
        }
        group.sort_unstable();
        groups.push(group);
    }
    groups
}

pub(super) fn held_code(atomic: bool) -> &'static str {
    if atomic {
        "atomic_selection_blocked"
    } else {
        "coupled_item_blocked"
    }
}

pub(super) fn mark_held_groups(records: &[Record], items: &mut [api::PlanItem], atomic: bool) {
    for group in groups(records, atomic, false, &[]) {
        if group.iter().any(|i| items[*i].requires_revalidation)
            && group.iter().any(|i| !disposable_storage(&records[*i]))
        {
            // Do not promise automatic refresh of a group containing data
            // whose consequences require the original, unexpired review.
            for i in &group {
                let item = &mut items[*i];
                if item.requires_revalidation {
                    item.requires_revalidation = false;
                    item.blockers.push("checks_expired".into());
                }
            }
        }
        if group.iter().any(|i| !items[*i].blockers.is_empty()) {
            for i in group {
                if items[i].blockers.is_empty() {
                    items[i].blockers.push(held_code(atomic).into());
                }
            }
        }
    }
}

/// Use the same typed proof as storage.revalidate. An unavailable observation,
/// stale pin, unknown owner, or first-time adoption needs a separate review.
pub(super) fn targeted(record: &Record) -> bool {
    super::native::supports_revalidation(record)
        && record.disposal_approved
        && record.artifact.ownership == "cleanup_owned"
        && record.directory_baseline.is_some()
        && (record.artifact.kind != api::Kind::Worktree || record.worktree_baseline.is_some())
        && record.artifact.verified_at_ms.is_some()
        && !record.last_activity_signature.is_empty()
        && !record.fingerprint.is_empty()
        && !record.approved_legacy_next()
        && record.ignored_review.is_none()
}

fn disposable_storage(record: &Record) -> bool {
    let a = &record.artifact;
    if a.protected
        || a.removed_at_ms.is_some()
        || a.verified_at_ms.is_none()
        || a.ownership == "unknown"
        || record.fingerprint.is_empty()
        || record.resource_key.is_empty()
        || record.recovery_lineage.is_some()
        || record.owner_deployment.is_some()
    {
        return false;
    }
    if targeted(record) {
        return true;
    }
    if a.effect != api::Effect::Rebuildable || record.discovered_effect != api::Effect::Rebuildable
    {
        return false;
    }
    match &record.locator {
        Locator::Directory { .. } => {
            matches!(a.kind, api::Kind::BuildOutput | api::Kind::DependencyCache)
                && matches!(a.ownership.as_str(), "recognized" | "cleanup_owned")
                && record.directory_baseline.is_some()
                && !record.last_activity_signature.is_empty()
        }
        Locator::Docker {
            object_type,
            identity,
            created,
        } => {
            !identity.is_empty()
                && !created.is_empty()
                && ((a.kind == api::Kind::Image
                    && object_type == "image"
                    && a.repository_id.is_some()
                    && matches!(a.ownership.as_str(), "managed" | "cleanup_owned"))
                    || (a.kind == api::Kind::BuildCache
                        && object_type == "build_cache"
                        && a.ownership == "local_builder_cache"
                        && !record.last_activity_signature.is_empty()))
        }
        _ => false,
    }
}

impl StoredPlan {
    /// A target-only native probe compares ownership at both ends of a
    /// walk. Also bind it to the original proposal, before any queue delay.
    pub(super) fn ownership_witnesses(
        &self,
        c: &Connection,
    ) -> Result<BTreeMap<String, String>, DatabaseError> {
        let ids = self
            .records
            .iter()
            .filter(|record| {
                self.checkout_removal
                    .as_ref()
                    .is_none_or(|data| data.output(&record.artifact.artifact_id).is_some())
            })
            .map(|record| &record.artifact.artifact_id)
            .collect::<Vec<_>>();
        let mut query=c.prepare(
            "SELECT a.artifact_id, jsonb_build_array(
                 a.record_json#>>'{artifact,repository_id}', r.repository_id,
                 r.root_path,r.registered_by_uid,r.archived_at,r.merged_into_repository_id,
                 a.record_json#>>'{artifact,group_id}', s.root_id,s.revision,s.root_json,
                 (SELECT jsonb_agg(jsonb_build_array(w.worktree_id,w.repository_id,w.worktree_path) ORDER BY w.worktree_id)
                    FROM worktrees w WHERE w.worktree_path IN (a.record_json#>>'{locator,path}',a.record_json#>>'{locator,root}'))
             )::text
             FROM storage_artifacts a
             LEFT JOIN repositories r ON r.repository_id=a.record_json#>>'{artifact,repository_id}'
             LEFT JOIN storage_roots s ON s.root_id=a.record_json#>>'{artifact,group_id}'
             WHERE a.artifact_id IN (SELECT jsonb_array_elements_text($1::jsonb))
               AND (r.repository_id IS NOT NULL OR a.record_json#>>'{artifact,repository_id}' IS NULL)")?;
        let rows = query.query_map([json(&ids).map_err(DatabaseError::Domain)?], |row| {
            let facts: String = row.get(1)?;
            Ok((row.get::<_, String>(0)?, hash(facts.as_bytes())))
        })?;
        Ok(rows.collect::<crate::database::Result<BTreeMap<_, _>>>()?)
    }

    pub(super) fn require_owners(&self, c: &Connection) -> Result<(), DatabaseError> {
        let expected = self.records.len().saturating_sub(
            self.checkout_removal
                .as_ref()
                .map_or(0, |d| d.targets.len()),
        );
        if expected > 0
            && (self.local_uid.is_some() || self.checkout_removal.is_some())
            && (self.storage_witnesses.len() != expected
                || self.ownership_witnesses(c)? != self.storage_witnesses)
        {
            return Err(DatabaseError::Domain(conflict("artifact_changed")));
        }
        Ok(())
    }

    pub(super) fn groups(&self, atomic: bool) -> Vec<Vec<usize>> {
        let reviewed = self.checkout_removal.as_ref().is_some_and(|data| {
            data.targets
                .iter()
                .all(|target| target.independent || target.member.is_some())
        });
        let targets = self
            .checkout_removal
            .as_ref()
            .map_or(&[][..], |d| d.targets.as_slice());
        groups(&self.records, atomic, reviewed, targets)
    }

    pub(super) fn independent_groups(&self) -> bool {
        !self.public.atomic && self.groups(false).len() > 1
    }

    pub(super) fn can_refresh(&self, caller: &Caller) -> bool {
        !caller.is_console()
            && self.local_uid == Some(caller.uid)
            && self.predecessor_id.is_none()
            && !self.public.automatic
            && self
                .groups(self.public.atomic)
                .iter()
                .any(|group| self.disposable(group))
    }

    pub(super) fn disposable(&self, group: &[usize]) -> bool {
        group.iter().all(|i| {
            if !self.public.items[*i].blockers.is_empty() {
                return false;
            }
            if let Some(target) = self
                .checkout_removal
                .as_ref()
                .and_then(|d| d.targets.get(*i))
            {
                let data = self.checkout_removal.as_ref().expect("checked target");
                let effect = &target.observed;
                !target.data_loss_approved
                    && !self.records[*i].artifact.protected
                    && data.witnesses.contains_key(&target.binding.worktree_id)
                    && effect.blockers.is_empty()
                    && effect.possible_data_loss.is_empty()
                    && effect.protections.is_empty()
                    && effect.active_uses.is_empty()
                    && effect.remote_recoverable
                    && !effect.dirty
                    && !effect.nested_repositories
            } else {
                self.storage_witnesses
                    .contains_key(&self.records[*i].artifact.artifact_id)
                    && disposable_storage(&self.records[*i])
            }
        })
    }

    /// Keep the original request identity for authorization and replay. Only
    /// resources in this component can be claimed, validated and removed.
    pub(super) fn group(&self, indices: &[usize]) -> Self {
        let records = indices
            .iter()
            .map(|i| self.records[*i].clone())
            .collect::<Vec<_>>();
        let mut public = self.public.clone();
        public.items = indices
            .iter()
            .map(|i| self.public.items[*i].clone())
            .collect();
        public.reclaimable_bytes = reclaimable_bytes(&records, &public.items);
        let mut policies = self.policies.clone();
        policies.retain(|scope, _| {
            scope.is_empty()
                || records
                    .iter()
                    .any(|record| record.artifact.repository_id.as_ref() == Some(scope))
        });
        let checkout_removal = self.checkout_removal.as_ref().map(|data| {
            let mut selected = data.clone();
            selected.targets = indices
                .iter()
                .filter_map(|i| data.targets.get(*i).cloned())
                .collect();
            selected
        });
        let storage_witnesses = records
            .iter()
            .filter_map(|record| {
                let id = &record.artifact.artifact_id;
                self.storage_witnesses
                    .get(id)
                    .map(|witness| (id.clone(), witness.clone()))
            })
            .collect();
        Self {
            public,
            records,
            policies,
            checkout_removal,
            local_uid: self.local_uid,
            storage_witnesses,
            predecessor_id: None,
        }
    }
}

/// Count each eligible physical allocation once, omitting nested aliases.
pub(super) fn reclaimable_bytes(records: &[Record], items: &[api::PlanItem]) -> u64 {
    let eligible = records
        .iter()
        .zip(items)
        .filter(|(_, item)| item.blockers.is_empty())
        .map(|(r, _)| r.resource_key.clone())
        .collect::<BTreeSet<_>>();
    let mut physical = BTreeSet::new();
    records
        .iter()
        .zip(items)
        .filter(|(r, item)| {
            item.blockers.is_empty()
                && !r.ancestor_keys.iter().any(|key| eligible.contains(key))
                && physical.insert(r.resource_key.clone())
        })
        .map(|(_, item)| item.allocated_bytes.unwrap_or(0))
        .sum()
}
