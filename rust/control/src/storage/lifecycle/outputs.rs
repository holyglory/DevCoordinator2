//! Explicit checkout associations and storage deletion authority are separate.
//! A checkout selects only its exclusive rebuildable outputs. Reuse storage's
//! normal projection and mutation path, including protection and tree claims.
use super::*;
use crate::database::{Connection, params};
use crate::project::artifacts;
use checkout::ArtifactDisposition::{self, Remove, RemoveWithCheckout, Retain};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct BoundOutput {
    pub(crate) id: String,
    pub(crate) link: Option<(String, u64)>,
    pub(crate) disposition: ArtifactDisposition,
    pub(crate) locator: Locator,
    pub(crate) revision: u64,
    pub(crate) witness: String,
}

impl BoundOutput {
    pub(crate) fn path(&self) -> Result<&Path, ProtocolError> {
        match &self.locator {
            Locator::Directory { path, .. } | Locator::Mount { target: path, .. } => Ok(path),
            _ => Err(blocked("checkout_artifact_identity_unverified")),
        }
    }

    pub(crate) fn selected(&self) -> bool {
        self.disposition != Retain
    }
}

fn other_owner(
    c: &Connection,
    b: &CheckoutBinding,
    path: &Path,
    device: u64,
    inode: u64,
) -> Result<bool, DatabaseError> {
    Ok(c.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM project_checkout_artifacts p JOIN storage_artifacts s USING(artifact_id)
            WHERE p.active AND (p.project_id<>$1 OR p.worktree_id<>$2 OR p.ownership<>'exclusive')
              AND ((p.bound_device=$4 AND p.bound_inode=$5)
                OR EXISTS (
                    SELECT 1 FROM (VALUES(s.record_json#>>'{locator,path}'),(s.record_json#>>'{locator,target}')) location(path)
                    WHERE path=$3 OR starts_with(path,$3||'/') OR starts_with($3,path||'/'))))",
        params![b.project_id, b.worktree_id, path.to_string_lossy().into_owned(), device.to_string(), inode.to_string()],
        |r| r.get(0),
    )?)
}

fn bind_output(
    c: &Connection,
    b: &CheckoutBinding,
    roots: &[(String, String)],
    record: &Record,
) -> Result<(BoundOutput, Vec<String>), DatabaseError> {
    let a = &record.artifact;
    let (path, device, inode) = match &record.locator {
        Locator::Directory {
            path,
            device,
            inode,
            ..
        } => (path, *device, *inode),
        Locator::Mount {
            target,
            device,
            inode,
            ..
        } => (target, *device, *inode),
        _ => return Err(blocked("checkout_artifact_identity_unverified").into()),
    };
    let link = c.query_row(
        "SELECT association_id,revision,ownership,provenance,bound_device,bound_inode
         FROM project_checkout_artifacts WHERE project_id=$1 AND worktree_id=$2 AND artifact_id=$3 AND active",
        params![b.project_id,b.worktree_id,a.artifact_id], |r| Ok((
            r.get::<_,String>(0)?,r.get::<_,u64>(1)?,r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,
        ))) .optional()?;
    if a.repository_id.as_ref() != Some(&b.physical_repository_id)
        || link
            .as_ref()
            .is_some_and(|l| l.4 != device.to_string() || l.5 != inode.to_string())
    {
        return Err(conflict("checkout_artifact_identity_unverified").into());
    }
    let root = roots.iter().find(|(_, root)| path.starts_with(root));
    let build = root.filter(|(kind, root)| kind == "build" && path != Path::new(root));
    let mut blockers = Vec::new();
    let disposition = if path.starts_with(&b.path) {
        RemoveWithCheckout
    } else if a.kind == api::Kind::BuildOutput
        && build.is_some()
        && link
            .as_ref()
            .is_some_and(|l| l.2 == "exclusive" && l.3 == "explicit")
    {
        Remove
    } else {
        Retain
    };
    let mut root_identity = None;
    if disposition != Retain {
        if other_owner(c, b, path, device, inode)? {
            blockers.push(if disposition == Remove {
                "checkout_output_shared".into()
            } else {
                "shared_artifact_inside_checkout".into()
            });
        }
        if !matches!(record.locator, Locator::Directory { .. })
            || record.resource_key != format!("fs:{device}:{inode}")
            || record.private_aliases.iter().any(|alias| alias != path)
            || a.effect != api::Effect::Rebuildable
            || !matches!(a.kind, api::Kind::BuildOutput | api::Kind::DependencyCache)
            || record.owner_deployment.is_some()
            || record.recovery_lineage.is_some()
            || !matches!(
                a.ownership.as_str(),
                "recognized" | "cleanup_owned" | "managed"
            )
        {
            blockers.push("checkout_artifact_identity_unverified".into());
        }
        if disposition == Remove {
            let (_, root) = build.expect("external build root");
            root_identity = Some((root, fs::identity(Path::new(root))?));
            if record.directory_baseline.is_none()
                || record.last_activity_signature.is_empty()
                || record.fingerprint.is_empty()
                || record.private_aliases.is_empty()
                || (record.discovered_effect != api::Effect::Rebuildable
                    && !record.disposal_approved)
            {
                blockers.push("checkout_output_revalidation_required".into());
            }
            if c.query_row(
                "SELECT EXISTS(SELECT 1 FROM storage_artifacts peer
                 WHERE peer.removed_at_ms IS NULL AND peer.artifact_id<>$1 AND (
                    peer.projection_resource_key=$2 OR (
                      peer.projection_dependencies @> jsonb_build_array($1::text)
                      AND NOT EXISTS (SELECT 1 FROM project_checkout_artifacts p
                         WHERE p.project_id=$3 AND p.worktree_id=$4 AND p.active
                           AND p.artifact_id=peer.artifact_id AND p.ownership='exclusive'
                           AND p.provenance='explicit' AND peer.kind='build_output'))))",
                params![
                    a.artifact_id,
                    record.resource_key,
                    b.project_id,
                    b.worktree_id
                ],
                |r| r.get::<_, bool>(0),
            )? {
                blockers.push("checkout_output_shared".into());
            }
            if c.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_checkouts
                    WHERE absolute_path=$1 OR starts_with(absolute_path,$1||'/')
                       OR starts_with($1,absolute_path||'/'))",
                [path.to_string_lossy().into_owned()],
                |r| r.get::<_, bool>(0),
            )? {
                blockers.push("checkout_output_overlaps_source".into());
            }
        }
    }
    let witness = hash(
        json(&(
            &link,
            &root_identity,
            &record.locator,
            &record.resource_key,
            &record.fingerprint,
            &record.directory_baseline,
            &record.last_activity_signature,
            &record.artifact.dependencies,
            &record.artifact.ownership,
            &record.artifact.repository_id,
            record.artifact.effect,
            record.artifact.allocated_bytes,
            &blockers,
        ))?
        .as_bytes(),
    );
    Ok((
        BoundOutput {
            id: a.artifact_id.clone(),
            link: link.map(|(id, revision, ..)| (id, revision)),
            disposition,
            locator: record.locator.clone(),
            revision: a.revision,
            witness,
        },
        blockers,
    ))
}

#[derive(Default)]
struct Inventory {
    bindings: Vec<BoundOutput>,
    effects: Vec<checkout::CheckoutArtifact>,
    shared_inside: bool,
}

fn inventory(c: &Connection, target: &BoundCheckout) -> Result<Inventory, DatabaseError> {
    let b = &target.binding;
    let records = artifacts::checkout_records(
        c,
        &b.project_id,
        &b.worktree_id,
        &b.physical_repository_id,
        &b.path,
    )?;
    let roots = artifacts::roots(c, &b.project_id)?;
    let mut result = Inventory {
        shared_inside: other_owner(c, b, &b.path, target.device, target.inode)?,
        ..Inventory::default()
    };
    for record in records {
        let (bound, blockers) = bind_output(c, b, &roots, &record)?;
        result.effects.push(checkout::CheckoutArtifact {
            artifact_id: bound.id.clone(),
            revision: bound.revision,
            kind: record.artifact.kind,
            allocated_bytes: record.artifact.allocated_bytes,
            disposition: bound.disposition,
            blockers,
        });
        result.bindings.push(bound);
    }
    Ok(result)
}

impl BoundCheckout {
    pub(crate) fn selected_outputs(&self) -> impl Iterator<Item = &BoundOutput> {
        self.outputs.iter().filter(|o| o.selected())
    }

    pub(in crate::storage) fn require_inventory(
        &self,
        c: &Connection,
    ) -> Result<(), DatabaseError> {
        // Historical plans retain all external outputs. Never add a new
        // removal to an old review, even when the link is now exclusive.
        if self.outputs.is_empty() && self.observed.retained_external_artifacts > 0 {
            if checkout_artifact_retention(c, &self.binding)?
                == (
                    self.observed.retained_external_artifacts,
                    self.observed.retained_external_bytes,
                    false,
                )
            {
                return Ok(());
            }
        } else {
            let current = inventory(c, self)?;
            if current.shared_inside {
                return Err(blocked("shared_artifact_inside_checkout").into());
            }
            if current.bindings == self.outputs {
                return Ok(());
            }
        }
        Err(blocked("checkout_external_outputs_changed").into())
    }
}

impl CheckoutPlanData {
    pub(in crate::storage) fn output(&self, id: &str) -> Option<(&BoundCheckout, &BoundOutput)> {
        self.targets
            .iter()
            .find_map(|t| t.selected_outputs().find(|o| o.id == id).map(|o| (t, o)))
    }

    pub(in crate::storage) fn require_output(
        &self,
        c: &Connection,
        record: &Record,
    ) -> Result<(), DatabaseError> {
        let Some((target, output)) = self.output(&record.artifact.artifact_id) else {
            if self
                .targets
                .iter()
                .any(|target| target.artifact_id == record.artifact.artifact_id)
            {
                return Ok(());
            }
            return Err(conflict("checkout_plan_changed").into());
        };
        let b = &target.binding;
        let roots = artifacts::roots(c, &b.project_id)?;
        let (current, blockers) = bind_output(c, b, &roots, record)?;
        if current != *output || !blockers.is_empty() {
            return Err(blocked("checkout_external_outputs_changed").into());
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
pub(super) struct OutputPlan {
    pub(super) records: Vec<Record>,
    pub(super) policies: BTreeMap<String, u64>,
}

impl StorageService {
    pub(super) fn review_outputs(
        &self,
        target: &mut BoundCheckout,
        source: &mut Record,
        local_uid: Option<u32>,
        prior: &OutputPlan,
    ) -> Result<OutputPlan, ProtocolError> {
        // Keep only this target's outputs in the pending step. Earlier
        // targets still participate in limits, policy and allocation checks.
        let mut pending = OutputPlan::default();
        let observed = self
            .database
            .read(|c| inventory(c, target))
            .map_err(db_error)?;
        target.outputs = observed.bindings;
        target.observed.artifacts = observed.effects;
        let mut blockers = BTreeSet::new();
        if observed.shared_inside {
            blockers.insert("shared_artifact_inside_checkout".to_owned());
        }
        let ids = target
            .selected_outputs()
            .map(|o| o.id.clone())
            .collect::<Vec<_>>();
        if ids.len().saturating_add(prior.records.len()) >= MAX_PLAN_ITEMS {
            return Err(blocked("cleanup_group_too_large"));
        }
        if !ids.is_empty() {
            let draft = self.prepare_plan(
                &api::PlanRequest {
                    artifact_ids: ids.clone(),
                    automatic: false,
                    atomic: Some(false),
                    include_persistent_data: false,
                },
                false,
                local_uid,
                None,
            )?;
            // A linked output never gives authority over its dependencies,
            // unlisted descendants or other projects' allocations.
            if draft
                .records
                .iter()
                .any(|r| !ids.contains(&r.artifact.artifact_id))
            {
                blockers.insert("checkout_output_dependency_not_owned".to_owned());
            }
            for (record, item) in draft.records.into_iter().zip(draft.public.items) {
                let Some(effect) = target
                    .observed
                    .artifacts
                    .iter_mut()
                    .find(|e| e.artifact_id == item.artifact_id && e.disposition != Retain)
                else {
                    continue;
                };
                if item.revision != effect.revision || item.kind != effect.kind {
                    return Err(conflict("artifact_changed"));
                }
                effect.blockers.extend(item.blockers);
                if item.requires_revalidation && !target.observed.possible_data_loss.is_empty() {
                    effect.blockers.push("checks_expired".into());
                }
                effect.blockers.sort();
                effect.blockers.dedup();
                blockers.extend(effect.blockers.iter().cloned());
                pending.records.push(record);
            }
            for (scope, revision) in draft.policies {
                if prior
                    .policies
                    .get(&scope)
                    .is_some_and(|old| *old != revision)
                {
                    return Err(conflict("policy_changed"));
                }
                pending.policies.insert(scope, revision);
            }
        }
        let mut retained = target
            .observed
            .artifacts
            .iter()
            .filter(|a| a.disposition == Retain);
        target.observed.retained_external_artifacts = retained.clone().count() as u32;
        target.observed.retained_external_bytes =
            retained.try_fold(0u64, |size, a| size.checked_add(a.allocated_bytes?));
        let records = || prior.records.iter().chain(&pending.records);
        target.observed.estimated_reclaimable_bytes = target
            .observed
            .estimated_reclaimable_bytes
            .and_then(|size| {
                target
                    .observed
                    .artifacts
                    .iter()
                    .filter(|a| a.disposition == Remove)
                    .filter(|a| {
                        !records().any(|r| {
                            r.artifact.artifact_id == a.artifact_id
                                && records()
                                    .any(|parent| r.ancestor_keys.contains(&parent.resource_key))
                        })
                    })
                    .try_fold(size, |size, a| size.checked_add(a.allocated_bytes?))
            });
        source.blockers.extend(blockers.iter().cloned());
        target.observed.blockers.extend(blockers);
        Ok(pending)
    }
}
