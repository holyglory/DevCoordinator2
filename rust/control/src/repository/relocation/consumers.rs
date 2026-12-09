//! Exact deployment consumers and content-pinned stopped-source rebinding.
use super::*;

mod draft;
mod external_reads;
mod inactive_finite_compose;
mod inputs;
#[cfg(target_os = "linux")]
mod missing_argument;
#[cfg(not(target_os = "linux"))]
mod missing_argument {
    pub(super) fn prove(
        _: &std::path::Path,
        _: &std::path::Path,
        _: &std::path::Path,
    ) -> Option<String> {
        None
    }
}
mod native;
mod owned_environment;
mod scoped_inputs;
mod unbound;

pub(super) use scoped_inputs::TestReference;

#[derive(Clone, Copy, Default)]
pub(super) struct DraftPolicy<'a> {
    pub enabled: bool,
    pub destination: Option<&'a Path>,
    pub inputs: Option<&'a DeploymentInputContext>,
    pub scoped_configuration: bool,
    pub pin_test_aliases: bool,
    pub test_references: Option<&'a std::sync::Mutex<Vec<TestReference>>>,
    pub expected_test_references: Option<&'a [TestReference]>,
    pub allow_unbound_failed_process: bool,
    pub preserve_external_environment_reads: bool,
    pub preserve_stopped_source_environment: bool,
    pub preserve_inactive_finite_compose: bool,
}

pub(super) fn require_supported_transfer(
    copied: bool,
    consumers: &[RelocationConsumer],
) -> Result<(), ProtocolError> {
    super::compose_rebind::require_supported_copy(copied, consumers)?;
    if copied
        && consumers.iter().any(|consumer| {
            consumer.components.iter().any(|component| {
                component
                    .runtime_fields
                    .contains_key("unbound_process_absence")
            })
        })
    {
        return Err(blocked(
            "unbound failed-process history requires an inode-preserving same-volume relocation",
        ));
    }
    if copied
        && consumers
            .iter()
            .any(|consumer| matches!(consumer.snapshot_version, 2..=6))
    {
        return Err(blocked(
            "retained deployment inputs require an inode-preserving same-volume relocation",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RelocationComponent {
    pub name: String,
    pub kind: String,
    pub desired_state: String,
    pub state: String,
    pub generation: Option<u32>,
    pub binding_kind: Option<String>,
    pub binding_identity: Option<String>,
    #[serde(default)]
    pub container_ids: Vec<String>,
    #[serde(default)]
    pub runtime_fingerprint: String,
    #[serde(default)]
    pub spec_fingerprint: String,
    #[serde(default)]
    pub compose_rebind_required: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub runtime_fields: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RelocationConsumer {
    pub deployment_id: String,
    pub worktree_id: String,
    pub current_generation: Option<u32>,
    pub previous_generation: Option<u32>,
    pub spec_fingerprint: String,
    pub specification: serde_json::Value,
    pub generation_paths: Vec<(u32, PathBuf)>,
    pub components: Vec<RelocationComponent>,
    #[serde(default)]
    pub repository_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub generation_origins: Vec<(u32, String, PathBuf)>,
    #[serde(default)]
    pub snapshot_version: u32,
    #[serde(default)]
    pub record_fingerprint: String,
    #[serde(default)]
    pub input_fingerprint: String,
    #[serde(default)]
    pub owner_uid: u32,
}

impl Registry {
    // Repository-wide admission is retained for legacy receipts and callers.
    #[allow(dead_code)]
    pub(crate) fn ensure_execution_available(
        &self,
        repository_id: &str,
    ) -> Result<(), ProtocolError> {
        self.database.read(|connection|{
            if pending(connection,repository_id)? {return Err(blocked("source relocation is pending; stop remains available and execution must wait").into());}
            Ok(())
        }).map_err(db_error)
    }
}

impl RelocationComponent {
    fn input_generation(&self, specification: &serde_json::Value) -> Option<u32> {
        use crate::deployment_state::DeploymentStore;
        use crate::repository_config::ComponentSpec;

        let number = self.generation?;
        if number != 0 {
            return Some(number);
        }
        // Runtime persistence uses zero for a stable binding. Prove its saved
        // definition before excluding that sentinel from application generations.
        let stable = specification["components"]
            .as_array()
            .and_then(|components| {
                components.iter().find(|saved| {
                    saved["name"].as_str() == Some(&self.name)
                        && DeploymentStore::fingerprint(saved) == self.spec_fingerprint
                })
            })
            .and_then(|saved| serde_json::from_value::<ComponentSpec>(saved.clone()).ok())
            .is_some_and(|saved| {
                saved.kind.as_str() == self.kind
                    && DeploymentStore::is_owned(&saved)
                    && !DeploymentStore::is_generation_scoped(&saved)
            });
        (!stable).then_some(number)
    }
}

pub(super) fn assert_supported(
    observed: &[RelocationConsumer],
    expected: &[RelocationConsumer],
) -> Result<(), ProtocolError> {
    if observed
        .iter()
        .chain(expected)
        .any(|consumer| !matches!(consumer.snapshot_version, 1..=6))
    {
        return Err(blocked(
            "deployment-bound relocation is unavailable; preserve applied and rollback generation paths until verified runtime rebinding is implemented",
        ));
    }
    if observed != expected {
        let mut changed = std::collections::BTreeSet::new();
        for (current, prior) in observed.iter().zip(expected) {
            let current = serde_json::to_value(current).unwrap();
            let prior = serde_json::to_value(prior).unwrap();
            for key in current.as_object().unwrap().keys() {
                if current[key] != prior[key] {
                    changed.insert(key.clone());
                }
            }
        }
        for (current, prior) in observed
            .iter()
            .zip(expected)
            .flat_map(|(current, prior)| current.components.iter().zip(&prior.components))
        {
            if current.runtime_fields != prior.runtime_fields {
                for key in current
                    .runtime_fields
                    .keys()
                    .chain(prior.runtime_fields.keys())
                {
                    if current.runtime_fields.get(key) != prior.runtime_fields.get(key) {
                        changed.insert(format!("native/{key}"));
                    }
                }
            }
            if current.compose_rebind_required != prior.compose_rebind_required {
                changed.insert("compose_rebind_required".into());
            }
        }
        return Err(
            blocked("deployment ownership changed after relocation preparation").with_detail(
                format!(
                    "changed_fields={changed:?}; observed_count={}; expected_count={}",
                    observed.len(),
                    expected.len()
                ),
            ),
        );
    }
    Ok(())
}

pub(super) fn collect(
    connection: &Connection,
    repository_id: &str,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    let consumed: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM deployments WHERE repository_id=$1 AND (state<>'removed' OR current_generation IS NOT NULL OR previous_generation IS NOT NULL))",
        [repository_id],
        |row| row.get(0),
    )?;
    if consumed {
        return Err(blocked(
            "deployment-bound relocation is unavailable; preserve applied and rollback generation paths until verified runtime rebinding is implemented",
        ).into());
    }
    Ok(Vec::new())
}

pub(super) fn assert_unchanged(
    connection: &Connection,
    repository_id: &str,
    expected: &[RelocationConsumer],
) -> Result<(), DatabaseError> {
    let current = collect(connection, repository_id)?;
    assert_supported(&current, expected).map_err(DatabaseError::Domain)
}

/// Select consumers of this physical move, rather than every deployment that
/// happens to share its Git repository. A root move also changes the common Git
/// store used by siblings, whereas a linked-worktree move does not.
pub(super) fn collect_for(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    old: &Path,
    moves_repository_root: bool,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    collect_for_at(
        connection,
        repository_id,
        worktree_id,
        old,
        moves_repository_root,
        None,
        false,
        DraftPolicy::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_for_at(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    old: &Path,
    moves_repository_root: bool,
    relocated: Option<&Path>,
    allow_compose_rebind: bool,
    draft_policy: DraftPolicy<'_>,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    let mut query = connection.prepare("SELECT d.deployment_id,d.repository_id,d.worktree_id,d.state,d.source,d.current_generation,d.previous_generation,d.spec_fingerprint,d.spec_json,w.worktree_path,d.name,d.created_by_uid FROM deployments d JOIN worktrees w USING(worktree_id) WHERE d.state<>'removed' OR d.current_generation IS NOT NULL OR d.previous_generation IS NOT NULL OR EXISTS(SELECT 1 FROM generations g WHERE g.deployment_id=d.deployment_id) ORDER BY d.deployment_id")?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<u32>>(5)?,
                row.get::<_, Option<u32>>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                PathBuf::from(row.get::<_, String>(9)?),
                row.get::<_, String>(10)?,
                row.get::<_, u32>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let owned_environment = if draft_policy.preserve_stopped_source_environment {
        if !moves_repository_root {
            return Err(blocked(
                "preserving an owned source environment requires the complete primary directory",
            )
            .into());
        }
        let mut environment = owned_environment::OwnedEnvironment::new(old, relocated)?;
        for (_, repository, worktree, state, source, _, _, _, raw, path, name, _) in &rows {
            if repository == repository_id
                && worktree == worktree_id
                && source == "worktree"
                && path == old
            {
                let spec = serde_json::from_str(raw).map_err(|_| {
                    DatabaseError::Domain(blocked("invalid saved owner environment specification"))
                })?;
                if value_bound(&spec, old) && state != "stopped" {
                    return Err(
                        blocked("owned source environment deployment must be stopped").into(),
                    );
                }
                environment.include(name, &spec)?;
            }
        }
        (!environment.is_empty()).then_some(environment)
    } else {
        None
    };
    let mut consumers = Vec::new();
    let mut test_references = Vec::new();
    for (
        deployment_id,
        owner_repository,
        owner_worktree,
        state,
        source,
        current_generation,
        previous_generation,
        spec_fingerprint,
        spec_json,
        source_path,
        name,
        uid,
    ) in rows
    {
        let specification: serde_json::Value = serde_json::from_str(&spec_json).map_err(|_| {
            DatabaseError::Domain(blocked("saved deployment specification is invalid"))
        })?;
        if draft_policy.allow_unbound_failed_process {
            if specification
                .get("name")
                .and_then(serde_json::Value::as_str)
                != Some(name.as_str())
                || specification
                    .get("source")
                    .and_then(serde_json::Value::as_str)
                    != Some(source.as_str())
            {
                return Err(blocked("saved deployment specification is unavailable; preserve its exact historical inputs").into());
            }
            let components = specification.get("components").ok_or_else(|| {
                DatabaseError::Domain(blocked(
                    "saved deployment component specification is unavailable",
                ))
            })?;
            crate::repository_config::decode_saved_components(components).map_err(|_| {
                DatabaseError::Domain(blocked(
                    "saved deployment component specification is invalid",
                ))
            })?;
        }
        let mut query = connection.prepare("SELECT number,path,commit_hash,dirty,fingerprint,state FROM generations WHERE deployment_id=$1 ORDER BY number")?;
        let generations = query
            .query_map([&deployment_id], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    PathBuf::from(row.get::<_, String>(1)?),
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let generation_paths: Vec<_> = generations
            .iter()
            .map(|(number, path, ..)| (*number, path.clone()))
            .collect();
        let mut query = connection.prepare("SELECT number,worktree_id,path FROM generation_source_origins WHERE deployment_id=$1 ORDER BY number")?;
        let generation_origins = query
            .query_map([&deployment_id], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, String>(1)?,
                    PathBuf::from(row.get::<_, String>(2)?),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut components = recorded_components(connection, &deployment_id)?;
        let mut required_generations: Vec<u32> = [current_generation, previous_generation]
            .into_iter()
            .flatten()
            .collect();
        required_generations.extend(
            components
                .iter()
                .filter_map(|component| component.input_generation(&specification)),
        );
        if draft_policy.preserve_inactive_finite_compose
            && moves_repository_root
            && repository_id == owner_repository
            && worktree_id == owner_worktree
            && source == "worktree"
            && source_path == old
            && current_generation.is_none()
            && previous_generation.is_none()
            && matches!(state.as_str(), "failed" | "stopped")
            && components.len() == 1
            && components[0].kind == "compose"
            && !generations.is_empty()
            && generations
                .iter()
                .all(|g| g.1 == old && matches!(g.5.as_str(), "candidate" | "failed"))
            && components[0]
                .generation
                .is_some_and(|n| generations.iter().any(|g| g.0 == n))
            && generation_origins
                .iter()
                .all(|(_, id, path)| id == worktree_id && path == old)
        {
            let input_fingerprint = inactive_finite_compose::observe(
                connection,
                (&deployment_id, &name),
                &state,
                old,
                relocated,
                &specification,
                &mut components[0],
            )?;
            let metadata = super::compose_rebind::metadata(connection, &deployment_id)?;
            let record_fingerprint = digest(&serde_json::json!([
                name,
                uid,
                source_path,
                generations,
                metadata
            ]));
            consumers.push(RelocationConsumer {
                deployment_id,
                worktree_id: owner_worktree,
                current_generation,
                previous_generation,
                spec_fingerprint,
                specification,
                generation_paths,
                components,
                repository_id: owner_repository,
                state,
                source,
                generation_origins,
                snapshot_version: 5,
                record_fingerprint,
                input_fingerprint,
                owner_uid: uid,
            });
            continue;
        }
        let scoped = if draft_policy.scoped_configuration {
            Some(scoped_inputs::configuration_inputs(
                &source_path,
                &generation_paths,
                &required_generations,
                &specification,
                &deployment_id,
                &name,
                &source,
                old,
                draft_policy.destination,
                relocated,
                draft_policy.pin_test_aliases,
                allow_compose_rebind,
            )?)
        } else {
            None
        };
        let configuration_bound = if let Some(scoped) = &scoped {
            scoped.application_bound
        } else {
            inputs::configuration_bound(
                &source_path,
                &generation_paths,
                &specification,
                old,
                relocated,
            )?
        };
        let selected = (owner_repository == repository_id
            && (owner_worktree == worktree_id || moves_repository_root))
            || path_bound(&source_path, old)
            || generation_paths
                .iter()
                .any(|(_, path)| path_bound(path, old))
            || generation_origins
                .iter()
                .any(|(_, id, path)| id == worktree_id || path_bound(path, old))
            || value_bound(&specification, old)
            || configuration_bound
            || native::references(&components, old)?;
        if let Some(scoped) = scoped
            && (!scoped.test_roots.is_empty() || scoped.pinned_missing_argument)
        {
            for root in &scoped.test_roots {
                scoped_inputs::quiet_test_input(&relocated_path(root, old, relocated))?;
            }
            test_references.push(TestReference {
                deployment_id: deployment_id.clone(),
                roots: scoped.test_roots,
                fingerprint: digest(&serde_json::json!([
                    name,
                    uid,
                    source_path,
                    generations,
                    generation_origins,
                    specification,
                    spec_fingerprint,
                    current_generation,
                    previous_generation,
                    scoped.fingerprint
                ])),
            });
        }
        if !selected {
            continue;
        }
        if draft_policy.allow_unbound_failed_process
            && owner_repository == repository_id
            && owner_worktree == worktree_id
            && state == "stopped"
        {
            if specification
                .get("name")
                .and_then(serde_json::Value::as_str)
                != Some(name.as_str())
                || specification
                    .get("source")
                    .and_then(serde_json::Value::as_str)
                    != Some(source.as_str())
            {
                return Err(blocked("saved deployment specification is unavailable; preserve its exact historical inputs").into());
            }
            let components = specification.get("components").ok_or_else(|| {
                DatabaseError::Domain(blocked(
                    "saved deployment component specification is unavailable",
                ))
            })?;
            crate::repository_config::decode_saved_components(components).map_err(|_| {
                DatabaseError::Domain(blocked(
                    "saved deployment component specification is invalid",
                ))
            })?;
        }
        if state != "stopped" {
            return Err(blocked(
                "deployment-bound relocation requires the affected deployment to be stopped",
            )
            .into());
        }
        let owner_environment = owned_environment.as_ref().filter(|_| {
            owner_repository == repository_id
                && owner_worktree == worktree_id
                && source == "worktree"
                && source_path == old
        });
        if owner_environment.is_some() {
            let serving = connection.query_row("SELECT EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1 AND port IS NOT NULL)",[&deployment_id],|row|row.get::<_,bool>(0))?;
            if serving
                || components.iter().any(|component| {
                    component.state != "stopped" || component.desired_state != "stopped"
                })
            {
                return Err(blocked("the original source environment requires stopped components and offline routes").into());
            }
        }
        let external_reads = if owner_environment.is_none() && value_bound(&specification, old) {
            if !draft_policy.preserve_external_environment_reads {
                return Err(blocked("deployment specification still contains an old source path; update and reapply it before relocation").into());
            }
            if owner_repository == repository_id
                || path_bound(&source_path, old)
                || generation_paths.iter().any(|(_, p)| path_bound(p, old))
                || generation_origins
                    .iter()
                    .any(|(_, id, p)| id == worktree_id || path_bound(p, old))
            {
                return Err(blocked("retained external reads must belong to a separate repository and independent generation source").into());
            }
            if components
                .iter()
                .any(|c| c.state != "stopped" || c.desired_state != "stopped")
            {
                return Err(
                    blocked("every affected external read component must be stopped").into(),
                );
            }
            let serving=connection.query_row("SELECT EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1 AND port IS NOT NULL)",[&deployment_id],|row|row.get::<_,bool>(0))?;
            if serving {
                return Err(blocked("a retained external environment read requires all affected routes to be offline").into());
            }
            Some(external_reads::Reads::capture(
                &specification,
                old,
                relocated,
            )?)
        } else {
            None
        };
        for number in [current_generation, previous_generation]
            .into_iter()
            .flatten()
        {
            if !generation_paths
                .iter()
                .any(|(recorded, _)| *recorded == number)
            {
                return Err(blocked("applied or rollback generation receipt is missing").into());
            }
        }
        // A failed apply deletes its checkout but retains the diagnostic row.
        // Keep every row and path in the snapshot/history. Only a missing,
        // failed, unselected generation with no runtime reference may omit a
        // physical input read; extant or still-referenced data stays required.
        let mut input_generations = Vec::new();
        for (number, path, _, _, _, generation_state) in &generations {
            let required = current_generation == Some(*number)
                || previous_generation == Some(*number)
                || components
                    .iter()
                    .any(|component| component.generation == Some(*number));
            let physical = relocated_path(path, old, relocated);
            if generation_state == "failed"
                && !required
                && crate::storage::fs::absent(&physical).map_err(DatabaseError::Domain)?
            {
                continue;
            }
            input_generations.push((*number, path.clone()));
        }
        let normal_inputs = inputs::verify(
            &source_path,
            &input_generations,
            &specification,
            &name,
            &source,
            old,
            relocated,
            draft_policy.enabled,
            current_generation,
            draft_policy.scoped_configuration,
            allow_compose_rebind,
            external_reads.as_ref(),
            owner_environment,
        );
        let (input, inactive_history) = match normal_inputs {
            Ok(inputs) => (inputs, false),
            Err(error) if allow_compose_rebind => {
                let current_matches = current_generation.is_none_or(|current| {
                    generations.iter().any(|generation| {
                        generation.0 == current && generation.4 == spec_fingerprint
                    })
                });
                let exact_worktree = source == "worktree"
                    && source_path == old
                    && input_generations
                        .iter()
                        .all(|(_, path)| *path == source_path);
                let compose_only = !components.is_empty()
                    && components.iter().all(|component| {
                        component.kind == "compose"
                            && component.binding_kind.as_deref() == Some("compose")
                            && component.binding_identity.is_some()
                    });
                if !exact_worktree
                    || !compose_only
                    || !current_matches
                    || previous_generation.is_some()
                    || configuration_bound
                {
                    return Err(error);
                }
                let serving = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM domain_routes WHERE deployment_id=$1 AND port IS NOT NULL)",
                    [&deployment_id],|row| row.get::<_,bool>(0),
                )?;
                let physical = relocated_path(old, old, relocated);
                let missing_declaration =
                    crate::repository_config::list_deployment_names(&physical)
                        .is_ok_and(|names| !names.contains(&name));
                if serving || !missing_declaration {
                    return Err(error);
                }
                let Some(inputs) =
                    inputs::inactive_source(&specification, &name, &source, old, relocated)?
                else {
                    return Err(error);
                };
                (inputs, true)
            }
            Err(error) => return Err(error),
        };

        // Every deployment above participates in cross-repository selection.
        // Only a selected deployment needs its historical Compose rebind identity.
        let projects = components
            .iter()
            .filter(|component| component.kind == "compose")
            .map(|component| {
                let binding =
                    super::compose_rebind::binding(connection, &deployment_id, &component.name)?;
                Ok((
                    component.name.clone(),
                    binding.map_or_else(
                        || crate::docker::compose_project(&deployment_id, &component.name),
                        |binding| binding.project,
                    ),
                ))
            })
            .collect::<Result<std::collections::BTreeMap<_, _>, DatabaseError>>()?;
        native::verify(
            &deployment_id,
            &owner_repository,
            &owner_worktree,
            uid,
            &generation_paths,
            &specification,
            old,
            relocated,
            &mut components,
            allow_compose_rebind,
            inactive_history,
            &projects,
            current_generation,
            draft_policy.inputs,
            draft_policy.allow_unbound_failed_process
                && current_generation.is_none()
                && previous_generation.is_none()
                && input_generations.is_empty()
                && generations
                    .iter()
                    .all(|generation| generation.5 == "failed"),
        )?;
        let mut record_fingerprint =
            digest(&serde_json::json!([name, uid, source_path, generations]));
        let mut input_fingerprint = input.fingerprint;
        if input.unapplied_draft {
            let applied = draft::applied_inputs(
                draft_policy.inputs,
                &deployment_id,
                current_generation,
                previous_generation,
                &spec_fingerprint,
                &generations,
                &input_generations,
                &components,
                old,
                allow_compose_rebind,
                external_reads.as_ref(),
            )?;
            input_fingerprint = digest(&serde_json::json!([input_fingerprint, applied]));
            let metadata = super::compose_rebind::metadata(connection, &deployment_id)?;
            record_fingerprint = digest(&serde_json::json!([record_fingerprint, metadata]));
        }
        if let Some(environment) = owner_environment {
            if components.iter().any(|c| c.compose_rebind_required) {
                return Err(blocked(
                    "the preserved source environment cannot modify a native component binding",
                )
                .into());
            }
            input_fingerprint = digest(&serde_json::json!([input_fingerprint, environment]));
        }
        if let Some(reads) = external_reads.as_ref() {
            if components.iter().any(|c| c.compose_rebind_required) {
                return Err(blocked(
                    "retained external reads cannot change a native component binding",
                )
                .into());
            }
            let metadata = super::compose_rebind::metadata(connection, &deployment_id)?;
            input_fingerprint = digest(&serde_json::json!([input_fingerprint, reads]));
            record_fingerprint = digest(&serde_json::json!([record_fingerprint, metadata]));
        }
        if inactive_history {
            let metadata = super::compose_rebind::metadata(connection, &deployment_id)?;
            record_fingerprint = digest(&serde_json::json!([record_fingerprint, metadata]));
        }
        consumers.push(RelocationConsumer {
            deployment_id,
            worktree_id: owner_worktree,
            current_generation,
            previous_generation,
            spec_fingerprint,
            specification,
            generation_paths,
            components,
            repository_id: owner_repository,
            state,
            source,
            generation_origins,
            snapshot_version: if owner_environment.is_some() {
                6
            } else if external_reads.is_some() {
                4
            } else if inactive_history {
                3
            } else if input.unapplied_draft {
                2
            } else {
                1
            },
            record_fingerprint,
            input_fingerprint,
            owner_uid: uid,
        });
    }
    assert_supported(&consumers, &consumers).map_err(DatabaseError::Domain)?;
    if let Some(expected) = draft_policy.expected_test_references
        && test_references != expected
    {
        return Err(
            blocked("deployment input identity changed after relocation preparation").into(),
        );
    }
    if let Some(output) = draft_policy.test_references {
        *output
            .lock()
            .map_err(|_| DatabaseError::Domain(blocked("test input snapshot is unavailable")))? =
            test_references;
    }
    Ok(consumers)
}

pub(super) fn collect_for_rebind(
    connection: &Connection,
    repository: &str,
    worktree: &str,
    old: &Path,
    root: bool,
    relocated: Option<&Path>,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    collect_for_at(
        connection,
        repository,
        worktree,
        old,
        root,
        relocated,
        true,
        DraftPolicy::default(),
    )
}

pub(super) fn collect_mode(
    connection: &Connection,
    repository: &str,
    worktree: &str,
    old: &Path,
    root: bool,
    relocated: Option<&Path>,
    allow_rebind: bool,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    collect_for_at(
        connection,
        repository,
        worktree,
        old,
        root,
        relocated,
        allow_rebind,
        DraftPolicy::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_with_draft(
    connection: &Connection,
    repository: &str,
    worktree: &str,
    old: &Path,
    root: bool,
    relocated: Option<&Path>,
    allow_rebind: bool,
    policy: DraftPolicy<'_>,
) -> Result<Vec<RelocationConsumer>, DatabaseError> {
    if !policy.enabled && !policy.scoped_configuration {
        return collect_mode(
            connection,
            repository,
            worktree,
            old,
            root,
            relocated,
            allow_rebind,
        );
    }
    collect_for_at(
        connection,
        repository,
        worktree,
        old,
        root,
        relocated,
        allow_rebind,
        policy,
    )
}

fn recorded_components(
    connection: &Connection,
    deployment_id: &str,
) -> Result<Vec<RelocationComponent>, DatabaseError> {
    let mut query=connection.prepare("SELECT name,type,desired_state,state,generation,binding_kind,binding_identity,spec_fingerprint FROM components WHERE deployment_id=$1 ORDER BY name")?;
    Ok(query
        .query_map([deployment_id], |row| {
            Ok(RelocationComponent {
                name: row.get(0)?,
                kind: row.get(1)?,
                desired_state: row.get(2)?,
                state: row.get(3)?,
                generation: row.get(4)?,
                binding_kind: row.get(5)?,
                binding_identity: row.get(6)?,
                container_ids: Vec::new(),
                runtime_fingerprint: String::new(),
                spec_fingerprint: row.get(7)?,
                compose_rebind_required: false,
                runtime_fields: std::collections::BTreeMap::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
pub(super) fn assert_unchanged_for(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    old: &Path,
    moves_repository_root: bool,
    expected: &[RelocationConsumer],
) -> Result<(), DatabaseError> {
    let current = collect_for(
        connection,
        repository_id,
        worktree_id,
        old,
        moves_repository_root,
    )?;
    if current != expected {
        return Err(blocked("deployment ownership changed after relocation preparation").into());
    }
    Ok(())
}

pub(super) fn path_bound(path: &Path, old: &Path) -> bool {
    path.starts_with(old)
        || path
            .canonicalize()
            .is_ok_and(|physical| physical.starts_with(old))
}

pub(super) fn text_bound(value: &str, old: &Path) -> bool {
    let Some(old) = old.to_str() else {
        return true;
    };
    value.match_indices(old).any(|(offset, _)| {
        let before = value[..offset].chars().next_back();
        let after = value[offset + old.len()..].chars().next();
        before.is_none_or(|c| c.is_whitespace() || matches!(c, '=' | ':' | '\'' | '"' | '[' | '('))
            && after.is_none_or(|c| {
                c == '/'
                    || c.is_whitespace()
                    || matches!(c, ':' | '\'' | '"' | ']' | ')' | ',' | ';')
            })
    }) || (value.starts_with('/') && path_bound(Path::new(value), Path::new(old)))
}

pub(super) fn value_bound(value: &serde_json::Value, old: &Path) -> bool {
    match value {
        serde_json::Value::String(value) => text_bound(value, old),
        serde_json::Value::Array(values) => values.iter().any(|value| value_bound(value, old)),
        serde_json::Value::Object(values) => values.values().any(|value| value_bound(value, old)),
        _ => false,
    }
}

fn digest(value: &serde_json::Value) -> String {
    Sha256::digest(serde_json::to_vec(value).expect("JSON value is serializable"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn relocated_path(path: &Path, old: &Path, relocated: Option<&Path>) -> PathBuf {
    relocated
        .and_then(|new| {
            path.strip_prefix(old).ok().map(|relative| {
                if relative.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(relative)
                }
            })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Revalidate the stopped runtime and retained content before changing durable
/// path receipts. The enclosing relocation transaction owns atomic publication.
#[allow(clippy::too_many_arguments)]
pub(super) fn rebind_stopped(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    old: &Path,
    new: &Path,
    moves_repository_root: bool,
    expected: &[RelocationConsumer],
    allow_rebind: bool,
    draft_policy: DraftPolicy<'_>,
) -> Result<(), DatabaseError> {
    let observed = collect_for_at(
        connection,
        repository_id,
        worktree_id,
        old,
        moves_repository_root,
        Some(new),
        allow_rebind,
        draft_policy,
    )?;
    assert_supported(&observed, expected).map_err(DatabaseError::Domain)?;
    for consumer in expected {
        for (number, path) in &consumer.generation_paths {
            let replacement = relocated_path(path, old, Some(new));
            if replacement != *path {
                let changed=connection.execute("UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=$3 AND path=$4",(replacement.to_string_lossy().into_owned(),&consumer.deployment_id,*number,path.to_string_lossy().into_owned()))?;
                if changed != 1 {
                    return Err(blocked("deployment generation changed during relocation").into());
                }
            }
        }
        for (number, id, path) in &consumer.generation_origins {
            let replacement = relocated_path(path, old, Some(new));
            if replacement != *path {
                let changed=connection.execute("UPDATE generation_source_origins SET path=$1 WHERE deployment_id=$2 AND number=$3 AND worktree_id=$4 AND path=$5",(replacement.to_string_lossy().into_owned(),&consumer.deployment_id,*number,id,path.to_string_lossy().into_owned()))?;
                if changed != 1 {
                    return Err(
                        blocked("deployment source origin changed during relocation").into(),
                    );
                }
            }
        }
    }
    Ok(())
}
