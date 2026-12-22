//! Value-free relocation authority for explicitly opted-in Compose rebinding.
//! Private expanded recipes and native mutations belong to Deployments.
use super::*;
use serde_json::{Value, json};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub component: String,
    pub project: String,
    pub override_path: PathBuf,
    pub override_sha: String,
}

pub(crate) fn binding(
    connection: &Connection,
    deployment: &str,
    component: &str,
) -> Result<Option<Binding>, DatabaseError> {
    let row: Option<String> = connection.query_row(
        "SELECT part::text FROM repository_relocations m CROSS JOIN LATERAL jsonb_array_elements(coalesce(m.native_json->'compose_rebind_journals','[]'::jsonb)) journal CROSS JOIN LATERAL jsonb_array_elements(coalesce(journal->'bindings','[]'::jsonb)) part JOIN components c ON c.deployment_id=journal#>>'{original,deployment_id}' WHERE c.deployment_id=$1 AND c.name=$2 AND c.binding_kind='compose' AND journal->>'phase'='rebound' AND m.state IN('prepared','verified','committed') AND part->>'component'=$2 AND part->>'project'=c.binding_identity AND journal->>'schema'='1' ORDER BY m.prepared_at DESC LIMIT 1",
        (deployment,component), |row|row.get(0),
    ).optional()?;
    row.map(|row| {
        serde_json::from_str(&row)
            .map_err(|_| blocked("stored Compose rebind authority is invalid").into())
    })
    .transpose()
}

/// Stop remains usable while the old source/config path is temporarily absent.
/// Return only the exact current native IDs retained by this pending plan.
pub(crate) fn pending_stop_ids(
    connection: &Connection,
    deployment: &str,
    component: &str,
    project: &str,
) -> Result<Option<Vec<String>>, DatabaseError> {
    let mut query=connection.prepare("SELECT native_json::text FROM repository_relocations WHERE state IN('prepared','verified') AND native_json->>'allow_compose_rebind'='true' ORDER BY prepared_at DESC")?;
    let rows = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for row in rows {
        let native: PreparedNative = serde_json::from_str(&row).map_err(|_| {
            DatabaseError::Domain(blocked("pending relocation native authority is invalid"))
        })?;
        if let Some(saved) = native
            .consumers
            .iter()
            .find(|consumer| consumer.deployment_id == deployment)
            .and_then(|consumer| {
                consumer.components.iter().find(|saved| {
                    saved.name == component && saved.binding_identity.as_deref() == Some(project)
                })
            })
        {
            return Ok(Some(saved.container_ids.clone()));
        }
    }
    Ok(None)
}

/// Retained recovery data joins the existing exact storage protection sets.
/// A project name never protects unrelated containers that later share labels.
pub(crate) fn retained_resources(
    connection: &Connection,
) -> Result<(Vec<String>, Vec<String>), DatabaseError> {
    let mut query=connection.prepare("SELECT c.snapshot_json::text FROM relocation_consumers c JOIN repository_relocations m USING(relocation_id) WHERE m.native_json->>'allow_compose_rebind'='true' UNION ALL SELECT journal::text FROM repository_relocations m CROSS JOIN LATERAL jsonb_array_elements(coalesce(m.native_json->'compose_rebind_journals','[]'::jsonb)) journal")?;
    let rows = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut containers = std::collections::BTreeSet::new();
    let mut images = std::collections::BTreeSet::new();
    for row in rows {
        let value: Value = serde_json::from_str(&row).map_err(|_| {
            DatabaseError::Domain(blocked(
                "retained source-rebind protection journal is invalid",
            ))
        })?;
        if value["schema"].as_u64() != Some(1) {
            return Err(blocked("retained source-rebind protection schema is unsupported").into());
        }
        for component in value
            .pointer("/original/components")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for id in component["container_ids"].as_array().into_iter().flatten() {
                let id = id.as_str().ok_or_else(|| {
                    DatabaseError::Domain(blocked(
                        "retained recovery container identity is invalid",
                    ))
                })?;
                crate::docker::ExactContainerId::parse(id.to_owned()).map_err(|_| {
                    DatabaseError::Domain(blocked(
                        "retained recovery container identity is invalid",
                    ))
                })?;
                containers.insert(id.to_owned());
            }
        }
        for component in value["bindings"].as_array().into_iter().flatten() {
            for container in component["containers"].as_array().into_iter().flatten() {
                if let Some(image) = container["snapshot"].as_str() {
                    images.insert(image.to_owned());
                }
            }
        }
        images.extend(
            value["recovery_images"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    if images.iter().any(|image| {
        !image.starts_with("sha256:")
            || image.len() != 71
            || !image[7..].bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(blocked("retained recovery image identity is invalid").into());
    }
    Ok((
        containers.into_iter().collect(),
        images.into_iter().collect(),
    ))
}

pub(crate) fn retains_deployment(
    connection: &Connection,
    deployment: &str,
) -> Result<bool, DatabaseError> {
    connection.query_row("SELECT EXISTS(SELECT 1 FROM relocation_consumers c JOIN repository_relocations m USING(relocation_id) WHERE c.deployment_id=$1 AND m.native_json->>'allow_compose_rebind'='true') OR EXISTS(SELECT 1 FROM repository_relocations m CROSS JOIN LATERAL jsonb_array_elements(coalesce(m.native_json->'compose_rebind_journals','[]'::jsonb)) journal WHERE journal#>>'{original,deployment_id}'=$1 AND journal->>'schema'='1')",[deployment],|row|row.get(0)).map_err(DatabaseError::from)
}

pub(super) fn require_rebound(consumers: &[RelocationConsumer]) -> Result<(), ProtocolError> {
    if consumers
        .iter()
        .flat_map(|consumer| &consumer.components)
        .any(|component| component.compose_rebind_required)
    {
        return Err(blocked(
            "stopped Compose source bindings require the explicit relocation rebind freeze/apply steps before verify or commit",
        ));
    }
    Ok(())
}

/// The first reversible Compose binding plan pins the original host payload
/// inodes. A cross-device copy needs its own qualified rebinding contract.
/// Unaffected v4 transfers and same-backing retargets do not enter this gate.
pub(super) fn require_supported_copy(
    copied: bool,
    consumers: &[RelocationConsumer],
) -> Result<(), ProtocolError> {
    if copied
        && consumers
            .iter()
            .flat_map(|consumer| &consumer.components)
            .any(|component| component.kind == "compose")
    {
        return Err(blocked(
            "cross-filesystem relocation with an affected Compose deployment requires a qualified copied-payload rebind; preserve the source and bindings",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn owned_compose(
    info: &Value,
    id: &str,
    deployment: &str,
    repository: &str,
    worktree: &str,
    component: &str,
    generation: u32,
    project: &str,
    root: &Path,
    files: &[String],
) -> Result<(), ProtocolError> {
    if ["Running", "Paused", "Restarting"].iter().any(|field| {
        info.get("State")
            .and_then(|state| state.get(field))
            .and_then(Value::as_bool)
            != Some(false)
    }) {
        return Err(blocked(
            "Compose native identity, owner or actual stopped state differs from its recorded deployment",
        ));
    }
    verify_compose_owner(
        info, id, deployment, repository, worktree, component, generation, project, root, files,
    )
}

/// Check native ownership without authorizing a start or a source rebind.
/// Those operations must additionally prove the container is stopped.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_compose_owner(
    info: &Value,
    id: &str,
    deployment: &str,
    repository: &str,
    worktree: &str,
    component: &str,
    generation: u32,
    project: &str,
    root: &Path,
    files: &[String],
) -> Result<(), ProtocolError> {
    let labels = info
        .pointer("/Config/Labels")
        .ok_or_else(|| blocked("Compose ownership labels are absent"))?;
    let generation = generation.to_string();
    let expected = [
        ("devcoordinator2.deployment", deployment),
        ("devcoordinator2.repository", repository),
        ("devcoordinator2.worktree", worktree),
        ("devcoordinator2.component", component),
        ("devcoordinator2.generation", generation.as_str()),
    ];
    if info["Id"].as_str() != Some(id)
        || labels["com.docker.compose.project"].as_str() != Some(project)
        || expected.iter().any(|(key, value)| {
            labels
                .get(key)
                .is_some_and(|actual| actual.as_str() != Some(value))
        })
    {
        return Err(blocked(
            "Compose native identity or owner differs from its recorded deployment",
        ));
    }
    if expected.iter().all(|(key, _)| labels.get(key).is_some()) {
        return Ok(());
    }
    let actual = labels["com.docker.compose.project.config_files"]
        .as_str()
        .ok_or_else(|| blocked("recorded Compose file ownership cannot be proven"))?
        .split(',')
        .map(PathBuf::from)
        .collect::<std::collections::BTreeSet<_>>();
    let expected = files
        .iter()
        .map(|file| root.join(file))
        .collect::<std::collections::BTreeSet<_>>();
    let working_directories = files
        .iter()
        .filter_map(|file| Path::new(file).parent())
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| root.join(parent))
        .collect::<std::collections::BTreeSet<_>>();
    let actual_working_directory = labels
        .get("com.docker.compose.project.working_dir")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let working_directory_matches = actual_working_directory.as_deref().is_some_and(|actual| {
        actual == root || (working_directories.len() == 1 && working_directories.contains(actual))
    });
    let hash = labels["com.docker.compose.config-hash"]
        .as_str()
        .unwrap_or("");
    if !working_directory_matches
        || actual != expected
        || expected.is_empty()
        || hash.len() != 64
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        || labels["com.docker.compose.service"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err(blocked(
            "legacy Compose ownership requires its exact saved project, generation directory, config files and native config hash",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_compose_accepts_a_shared_config_subdirectory() {
        let root = Path::new("/tmp/legacy-config");
        let info = serde_json::json!({
            "Id": "container-id",
            "State": {"Running": false, "Paused": false, "Restarting": false},
            "Config": {"Labels": {
                "com.docker.compose.project": "compose-project",
                "com.docker.compose.project.config_files": "/tmp/legacy-config/deploy/compose.yml",
                "com.docker.compose.project.working_dir": "/tmp/legacy-config/deploy",
                "com.docker.compose.config-hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "com.docker.compose.service": "smtp"
            }}
        });
        owned_compose(
            &info,
            "container-id",
            "deployment-id",
            "repository-id",
            "worktree-id",
            "smtp",
            11,
            "compose-project",
            root,
            &["deploy/compose.yml".to_owned()],
        )
        .unwrap();
    }
}

/// Admit only typed host bind sources inside this move or a recorded retained
/// generation. Derived Compose locator labels may change; commands/environment
/// and arbitrary absolute configuration references remain protected.
pub(super) fn classify(
    info: &Value,
    old: &Path,
    generations: &[(u32, PathBuf)],
) -> Result<(), ProtocolError> {
    let mut normalized = info.clone();
    let mounts = info
        .get("Mounts")
        .and_then(Value::as_array)
        .ok_or_else(|| blocked("Compose mount inventory is unavailable"))?;
    for mount in mounts {
        if mount.get("Type").and_then(Value::as_str) != Some("bind") {
            continue;
        }
        let source = mount
            .get("Source")
            .and_then(Value::as_str)
            .ok_or_else(|| blocked("Compose bind source is unavailable"))?;
        let path = Path::new(source);
        if !path.is_absolute()
            || !(path.starts_with(old)
                || generations.iter().any(|(_, root)| path.starts_with(root)))
        {
            return Err(blocked(
                "Compose has an external or ambiguous bind source; only this source and verified retained generations can be rebound",
            ));
        }
    }
    if let Some(values) = normalized.get_mut("Mounts").and_then(Value::as_array_mut) {
        for mount in values {
            if mount.get("Type").and_then(Value::as_str) == Some("bind") {
                mount["Source"] = json!("covered-bind-source");
            }
        }
    }
    if let Some(host) = normalized
        .get_mut("HostConfig")
        .and_then(Value::as_object_mut)
    {
        host.remove("Binds");
        if let Some(values) = host.get_mut("Mounts").and_then(Value::as_array_mut) {
            for mount in values {
                if mount.get("Type").and_then(Value::as_str) == Some("bind") {
                    mount["Source"] = json!("covered-bind-source");
                }
            }
        }
    }
    if let Some(labels) = normalized
        .pointer_mut("/Config/Labels")
        .and_then(Value::as_object_mut)
    {
        labels.remove("com.docker.compose.project.working_dir");
        labels.remove("com.docker.compose.project.config_files");
        labels.remove("com.docker.compose.project.environment_file");
    }
    if consumers::value_bound(&normalized, old) {
        return Err(blocked(
            "Compose command, environment or another immutable setting still refers to the old source path",
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct State {
    pub receipt: api::Receipt,
    pub consumers: Vec<RelocationConsumer>,
}
impl State {
    pub(crate) fn checkpoint(&self) -> Result<(), ProtocolError> {
        if crate::docker::DockerCommandBudget::exhausted() {
            return Err(blocked(
                "this rebind action exhausted its Docker command budget; original data and recovery state were retained",
            ));
        }
        Ok(())
    }
}

pub(crate) fn metadata(connection: &Connection, deployment: &str) -> Result<String, DatabaseError> {
    let ports:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(p) ORDER BY to_jsonb(p)::text),'[]'::jsonb)::text FROM port_assignments p WHERE deployment_id=$1",[deployment],|row|row.get(0))?;
    let grants:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(g) ORDER BY to_jsonb(g)::text),'[]'::jsonb)::text FROM grants g WHERE deployment_id=$1",[deployment],|row|row.get(0))?;
    let routes:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text),'[]'::jsonb)::text FROM domain_routes r WHERE deployment_id=$1",[deployment],|row|row.get(0))?;
    let completions:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(c) ORDER BY to_jsonb(c)::text),'[]'::jsonb)::text FROM compose_completions c WHERE deployment_id=$1",[deployment],|row|row.get(0))?;
    let desires:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(c) ORDER BY to_jsonb(c)::text),'[]'::jsonb)::text FROM compose_service_desires c WHERE deployment_id=$1",[deployment],|row|row.get(0))?;
    Ok(lower_hex(&Sha256::digest(
        serde_json::to_vec(&(ports, grants, routes, completions, desires)).unwrap(),
    )))
}

impl Registry {
    pub(crate) fn rebind_state(
        &self,
        reference: &api::Reference,
        caller: &Caller,
    ) -> Result<State, ProtocolError> {
        let stored = self.relocation_reference(reference, caller)?;
        if !stored.native.allow_compose_rebind
            || stored.native.copied
            || !matches!(stored.receipt.state.as_str(), "prepared" | "verified")
        {
            return Err(blocked(
                "Compose rebinding requires an explicitly opted-in pending same-filesystem relocation",
            ));
        }
        Ok(State {
            receipt: stored.receipt,
            consumers: stored.native.consumers,
        })
    }

    pub(crate) fn rebind_check_contents(
        &self,
        reference: &api::Reference,
        caller: &Caller,
        at_source: bool,
    ) -> Result<(), ProtocolError> {
        let stored = self.relocation_reference(reference, caller)?;
        if !stored.native.allow_compose_rebind || stored.native.copied {
            return Err(blocked("source rebind was not prepared"));
        }
        if !at_source {
            self.verify_relocation_target_mode(&stored, false)?;
            return Ok(());
        }
        let native = &stored.native;
        let old = Path::new(&stored.receipt.old_path);
        let new = Path::new(&stored.receipt.new_path);
        if !crate::storage::fs::absent(new)? {
            return Err(blocked(
                "freeze or restore requires the original source and an absent destination",
            ));
        }
        let info = resolve_worktree(old, Some((native.owner_uid, native.owner_gid)))?;
        let fingerprint = native.fingerprint(old, &native.repository_root, &native.identity)?;
        if native_identity(&info)? != native.identity || fingerprint != stored.receipt.fingerprint {
            return Err(blocked(
                "the original source no longer matches its prepared content and identity",
            ));
        }
        let affected = affected_paths(old, new, native);
        super::mounted::inactive(&affected, native.bind.as_ref(), old, new, false)?;
        self.database
            .read(|connection| {
                inactive_resources(
                    connection,
                    &stored.receipt.repository_id,
                    native.moves_repository_root,
                    &affected,
                )
            })
            .map_err(db_error)
    }

    pub(crate) fn rebind_journal(
        &self,
        reference: &api::Reference,
        deployment: &str,
        caller: &Caller,
    ) -> Result<Value, ProtocolError> {
        self.rebind_state(reference, caller)?;
        self.database.read(|connection| {
            let value:String=connection.query_row("SELECT snapshot_json FROM relocation_consumers WHERE relocation_id=$1 AND deployment_id=$2",(&reference.relocation_id,deployment),|row|row.get(0))?;
            serde_json::from_str(&value).map_err(|_|blocked("Compose rebind journal is invalid").into())
        }).map_err(db_error)
    }

    pub(crate) fn rebind_save(
        &self,
        reference: &api::Reference,
        deployment: &str,
        journal: &Value,
        caller: &Caller,
    ) -> Result<(), ProtocolError> {
        self.rebind_state(reference, caller)?;
        self.database.transaction(|connection| {
            let changed=connection.execute("UPDATE relocation_consumers SET snapshot_json=$3,state='recreating' WHERE relocation_id=$1 AND deployment_id=$2 AND state IN('stopped','recreating','rebound')",(&reference.relocation_id,deployment,journal.to_string()))?;
            if changed!=1 {return Err(blocked("Compose rebind journal changed; reread the prepared relocation").into());}
            Ok(())
        }).map_err(db_error)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rebind_publish(
        &self,
        reference: &api::Reference,
        deployment: &str,
        journal: &Value,
        bindings: &[(String, String)],
        metadata_expected: &str,
        caller: &Caller,
        restore: bool,
    ) -> Result<(), ProtocolError> {
        let _ = self.rebind_state(reference, caller)?;
        self.database.transaction(|connection| {
            connection.query_row("SELECT pg_advisory_xact_lock(29162844963183719)",[],|_|Ok(()))?;
            let mut stored=load_relocation(connection,&reference.relocation_id)?;
            if metadata(connection,deployment)?!=metadata_expected {return Err(blocked("deployment ports, grants or routes changed during Compose rebinding").into());}
            for (component,project) in bindings {
                let changed=connection.execute("UPDATE components SET binding_identity=$3 WHERE deployment_id=$1 AND name=$2 AND type='compose' AND binding_kind='compose' AND state='stopped' AND desired_state='stopped'",(deployment,component,project))?;
                if changed!=1 {return Err(blocked("Compose component ownership or stopped state changed during rebinding").into());}
            }
            let phase=if restore{"stopped"}else{"rebound"};
            connection.execute("UPDATE relocation_consumers SET snapshot_json=$3,state=$4,rebound_at=$5 WHERE relocation_id=$1 AND deployment_id=$2",(&reference.relocation_id,deployment,journal.to_string(),phase,timestamp()?))?;
            stored.native.compose_rebind_journals.retain(|entry|entry.pointer("/original/deployment_id").and_then(Value::as_str)!=Some(deployment));
            stored.native.compose_rebind_journals.push(journal.clone());
            connection.execute("UPDATE repository_relocations SET native_json=$2 WHERE relocation_id=$1",(&reference.relocation_id,encode_native(&stored.native)?))?;
            let old=Path::new(&stored.receipt.old_path);
            let new=(!restore).then_some(Path::new(&stored.receipt.new_path));
            let observed=consumers::collect_for_rebind(connection,&stored.receipt.repository_id,&stored.receipt.worktree_id,old,stored.native.moves_repository_root,new)?;
            let current=observed.into_iter().find(|consumer|consumer.deployment_id==deployment).ok_or_else(||DatabaseError::Domain(blocked("rebound deployment ownership cannot be proven")))?;
            let original:RelocationConsumer=serde_json::from_value(journal["original"].clone()).map_err(|_|DatabaseError::Domain(blocked("original deployment receipt is invalid")))?;
            let mut comparable=current.clone();comparable.components=original.components.clone();
            if comparable!=original {return Err(blocked("deployment specification or retained generations changed during Compose rebinding").into());}
            let expected=stored.native.consumers.iter_mut().find(|consumer|consumer.deployment_id==deployment).ok_or_else(||DatabaseError::Domain(blocked("deployment is not a prepared relocation consumer")))?;
            *expected=current;
            connection.execute("UPDATE repository_relocations SET native_json=$2,state='prepared',verified_at=NULL WHERE relocation_id=$1",(&reference.relocation_id,encode_native(&stored.native)?))?;
            Ok(())
        }).map_err(db_error)
    }
}
