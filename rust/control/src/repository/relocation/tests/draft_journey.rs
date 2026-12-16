//! An inactive applied process and an unapplied source draft are different
//! snapshots. This fixture never applies the draft or starts it after stopping.
use super::*;
use crate::deployment_state::DeploymentStore;

struct Cleanup {
    deployments: crate::deployments::Deployments,
    ids: Vec<String>,
    caller: Caller,
    configuration: crate::config::Config,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        use crate::systemd::SystemdControl;
        let systemd = crate::systemd::SystemdCli::default();
        for id in &self.ids {
            let _ = self
                .deployments
                .control("stop", None, None, Some(id), None, &self.caller);
            let slice = format!("{}-{id}.slice", self.configuration.deploy_unit_prefix());
            if let Ok(cgroup) = systemd.control_group_path(&slice)
                && systemd.prove_cgroup_empty(cgroup.as_deref(), Duration::ZERO)
            {
                let _ = systemd.stop_unit(&slice);
            }
        }
        for slice in [
            format!("{}.slice", self.configuration.deploy_unit_prefix()),
            self.configuration.slice_name.clone(),
        ] {
            if let Ok(cgroup) = systemd.control_group_path(&slice)
                && systemd.prove_cgroup_empty(cgroup.as_deref(), Duration::ZERO)
            {
                let _ = systemd.stop_unit(&slice);
            }
        }
    }
}

fn saved(database: &Database, ids: &[String]) -> serde_json::Value {
    database.read(|connection|{
        let mut rows=Vec::new();
        for id in ids {
            let row:String=connection.query_row("SELECT to_jsonb(d)::text FROM deployments d WHERE deployment_id=$1",[id],|row|row.get(0))?;
            let components:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(c) ORDER BY name),'[]'::jsonb)::text FROM components c WHERE deployment_id=$1",[id],|row|row.get(0))?;
            rows.push(serde_json::json!([row,components]));
        }
        Ok(serde_json::json!(rows))
    }).unwrap()
}

fn refused(world: &World, ids: &[String], authority: &serde_json::Value, label: &str) {
    let result = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    assert!(result.is_err(), "unsafe draft prepare accepted: {label}");
    assert!(world.old.exists() && !world.new.exists());
    assert_eq!(
        saved(&world.database, ids),
        *authority,
        "refused prepare changed authoritative state: {label}"
    );
    world
        .database
        .read(|connection| {
            assert_eq!(
                connection
                    .query_row("SELECT count(*) FROM repository_relocations", [], |row| row
                        .get::<_, i64>(0))?,
                0,
                "refusal reserved a relocation: {label}"
            );
            Ok(())
        })
        .unwrap();
}

fn unbound_stop_preserves_unrecorded_native_process(
    world: &World,
    deployments: &crate::deployments::Deployments,
    configuration: &crate::config::Config,
    id: &str,
    ids: &[String],
) {
    use crate::systemd::{PersistentUnitSpec, SystemdControl};
    struct Unit {
        unit: String,
        slice: String,
    }
    impl Drop for Unit {
        fn drop(&mut self) {
            let systemd = crate::systemd::SystemdCli::default();
            let _ = systemd.stop_unit(&self.unit);
            if let Ok(group) = systemd.control_group_path(&self.slice)
                && systemd.prove_cgroup_empty(group.as_deref(), Duration::ZERO)
            {
                let _ = systemd.stop_unit(&self.slice);
            }
        }
    }
    let unit = format!(
        "{}-{id}-web-g77.service",
        configuration.deploy_unit_prefix()
    );
    let slice = format!("{}-unrecorded.slice", configuration.deploy_unit_prefix());
    let environment = world.old.with_file_name("unrecorded-process.env");
    write_owned(&environment, b"FIXTURE=unrecorded\n");
    let log = world.old.with_file_name("unrecorded-process.log");
    write_owned(&log, b"");
    let _unit = Unit {
        unit: unit.clone(),
        slice: slice.clone(),
    };
    let systemd = crate::systemd::SystemdCli::default();
    systemd
        .start_persistent(&PersistentUnitSpec {
            unit: unit.clone(),
            slice_name: slice,
            uid: world.caller.uid,
            gid: world.caller.gid,
            working_directory: world._temporary.path().to_owned(),
            environment_file: environment,
            command: vec!["/usr/bin/sleep".into(), "300".into()],
            log_path: log,
            allow_new_privileges: false,
        })
        .unwrap();
    assert_eq!(systemd.process_state(&unit).unwrap().state, "running");
    let before = saved(&world.database, ids);
    let error = deployments
        .control("stop", None, None, Some(id), None, &world.caller)
        .unwrap_err();
    assert!(error.message.contains("native resources"));
    assert_eq!(
        saved(&world.database, ids),
        before,
        "an unknown native process must not be relabeled as stopped"
    );
    assert_eq!(
        systemd.process_state(&unit).unwrap().state,
        "running",
        "stop must never touch a process without its recorded binding"
    );
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err(),
        "relocation must also refuse an unrecorded native process outside the moving source"
    );
    systemd.stop_unit(&unit).unwrap();
    let store = DeploymentStore::new(world.database.clone());
    let failed_row = store.generations(id).unwrap().into_iter().next().unwrap();
    let checkout_revision: u64 = world.database.read(|connection| {
        connection.query_row(
            "SELECT revision FROM project_checkouts WHERE project_id='p-relocation' AND worktree_id=$1",
            [world.registered.worktree_id.clone()],
            |row| row.get(0),
        )
        .map_err(DatabaseError::from)
    }).unwrap();
    world
        .database
        .transaction(|connection| {
            connection.execute("DELETE FROM generations WHERE deployment_id=$1", [id])?;
            Ok(())
        })
        .unwrap();
    let mut absence_request = world.request.clone();
    absence_request.idempotency_key = "unbound-process-absence-proof".into();
    let prepared = world
        .registry
        .relocate_prepare(absence_request, &world.caller)
        .expect("a stopped, unbound process with no current or rollback generation has a complete native-absence proof");
    // This receipt has no applied draft. The absence proof itself must pin
    // the instance whose process and slice inventories were checked.
    let mut different_prefix = configuration.clone();
    different_prefix.unit_prefix.push_str("-different");
    let changed = world
        .registry
        .clone()
        .with_deployment_inputs(&different_prefix)
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        changed
            .message
            .contains("saved deployment input context changed")
    );
    let cancelled = world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(cancelled.state, "cancelled");
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM repository_relocations WHERE relocation_id=$1",
                [&prepared.relocation_id],
            )?;
            connection.execute("UPDATE project_checkouts SET revision=$1 WHERE project_id='p-relocation' AND worktree_id=$2",(checkout_revision,&world.registered.worktree_id))?;
            Ok(())
        })
        .unwrap();
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
                (
                    &failed_row.deployment_id,
                    failed_row.number,
                    &failed_row.commit_hash,
                    failed_row.dirty,
                    failed_row.path.to_string_lossy().into_owned(),
                    &failed_row.fingerprint,
                    &failed_row.created_at,
                    &failed_row.state,
                ),
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
#[ignore = "root Git/PostgreSQL/systemd process fixtures; no Docker, ports, or live services"]
fn real_stopped_worktree_and_failed_unselected_deployment_preserve_saved_spec_and_unapplied_draft()
{
    let mut world = World::new();
    let configuration = super::deployment_journey::config(&world);
    world.registry = world.registry.with_deployment_inputs(&configuration);
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let store = DeploymentStore::new(world.database.clone());
    let data = world.old.with_file_name("draft-fixture-data");
    std::fs::create_dir(&data).unwrap();
    own(&data);
    let declaration = format!(
        "schema=2\n[deployment.preview]\nsource='worktree'\ncomponents=['web']\n[deployment.preview.component.web]\ntype='process'\ncommand=['/bin/sh','-c','printf applied >> \"$DATA_ROOT/history\"; exec /usr/bin/sleep 300']\nenv={{DATA_ROOT={}}}\n[deployment.translations-preview]\nsource='checkout'\ncomponents=['web']\n[deployment.translations-preview.component.web]\ntype='process'\ncommand=['/usr/bin/sleep','300']\n",
        serde_json::to_string(data.to_str().unwrap()).unwrap()
    );
    write_owned(world.old.join(".devcoordinator.toml"), &declaration);
    git(&world.old, &["add", ".devcoordinator.toml"]);
    git(&world.old, &["commit", "-qm", "saved process declarations"]);
    let preview =
        DeploymentStore::deployment_id(&world.registered.worktree_id, "preview", "worktree");
    let failed = DeploymentStore::deployment_id(
        &world.registered.worktree_id,
        "translations-preview",
        "checkout",
    );
    let ids = vec![preview.clone(), failed.clone()];
    let _cleanup = Cleanup {
        deployments: deployments.clone(),
        ids: ids.clone(),
        caller: world.caller.clone(),
        configuration: configuration.clone(),
    };
    deployments
        .apply(world.old.to_str(), Some("preview"), None, &world.caller)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read(data.join("history")).ok().as_deref() != Some(b"applied") {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }

    // The normal non-root checkout creation can fail after registration but
    // before adding a generation. Restore only this fixture's permission and
    // use the normal stop control; no hand-written deployment rows are needed.
    use std::os::unix::fs::PermissionsExt;
    let administrative = world.old.join(".git/worktrees");
    std::fs::create_dir(&administrative).unwrap();
    own(&administrative);
    let permissions = std::fs::metadata(&administrative).unwrap().permissions();
    std::fs::set_permissions(&administrative, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = deployments.apply(
        world.old.to_str(),
        Some("translations-preview"),
        None,
        &world.caller,
    );
    std::fs::set_permissions(&administrative, permissions).unwrap();
    assert!(result.is_err());
    assert!(store.generations(&failed).unwrap().is_empty());
    // A later real failed build leaves a diagnostic generation row even though
    // this component never acquired a generation or native runtime binding.
    // This is the retained-row shape of the originally stopped live profile.
    let failed_build = declaration.replace(
        "[deployment.translations-preview]\n",
        "[deployment.translations-preview]\nbuild=['/bin/false']\n",
    );
    write_owned(world.old.join(".devcoordinator.toml"), failed_build);
    assert!(
        deployments
            .apply(
                world.old.to_str(),
                Some("translations-preview"),
                None,
                &world.caller
            )
            .is_err()
    );
    write_owned(world.old.join(".devcoordinator.toml"), &declaration);
    let diagnostic = store.generations(&failed).unwrap();
    assert_eq!(diagnostic.len(), 1);
    assert_eq!(diagnostic[0].state, "failed");
    assert!(!diagnostic[0].path.exists());
    for id in &ids {
        deployments
            .control("stop", None, None, Some(id), None, &world.caller)
            .unwrap();
        // A never-applied profile can report degraded readiness while its
        // authoritative desired/runtime rows are correctly stopped.
        assert_eq!(store.get(id).unwrap().unwrap().state, "stopped");
        for component in store.components(id).unwrap() {
            assert_eq!(
                (component.desired_state.as_str(), component.state.as_str()),
                ("stopped", "stopped")
            );
        }
    }
    let current = store.get(&preview).unwrap().unwrap();
    let number = current.current_generation.unwrap();
    assert!(current.previous_generation.is_none());
    let generation = store.generation(&preview, number).unwrap().unwrap();
    assert_eq!(generation.path, world.old);
    assert!(
        store
            .get(&failed)
            .unwrap()
            .unwrap()
            .current_generation
            .is_none()
    );
    unbound_stop_preserves_unrecorded_native_process(
        &world,
        &deployments,
        &configuration,
        &failed,
        &ids,
    );
    let authority = saved(&world.database, &ids);
    let history = std::fs::read(data.join("history")).unwrap();

    let draft = declaration
        .replace("printf applied", "printf draft-never-applied")
        .replace("'/usr/bin/sleep','300'", "'/usr/bin/sleep','301'");
    write_owned(world.old.join(".devcoordinator.toml"), &draft);
    write_owned(
        world.old.join("ignored/draft-input"),
        b"private unapplied input must remain unchanged",
    );
    assert!(
        world
            .database
            .read(|connection| super::super::consumers::collect_mode(
                connection,
                &world.registered.repository_id,
                &world.registered.worktree_id,
                &world.old,
                true,
                None,
                false
            ))
            .is_err(),
        "legacy receipt collection must not silently upgrade to unapplied-draft semantics"
    );
    let failed_spec = store.get(&failed).unwrap().unwrap().spec_json;
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE deployments SET spec_json='{}' WHERE deployment_id=$1",
                [&failed],
            )?;
            Ok(())
        })
        .unwrap();
    let unavailable = saved(&world.database, &ids);
    refused(
        &world,
        &ids,
        &unavailable,
        "absent historical saved specification must never be fabricated from draft",
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE deployments SET spec_json=$1 WHERE deployment_id=$2",
                (&failed_spec, &failed),
            )?;
            Ok(())
        })
        .unwrap();
    let layout = crate::deployment_files::DeploymentFiles::new(
        configuration.deployments_dir(),
        configuration.secrets_dir(),
    );
    let environment = layout.environment_path(&preview, "web", number).unwrap();
    let environment_bytes = std::fs::read(&environment).unwrap();
    let hidden = environment.with_extension("fixture-preserved");
    std::fs::rename(&environment, &hidden).unwrap();
    refused(
        &world,
        &ids,
        &authority,
        "required saved environment missing",
    );
    std::fs::rename(&hidden, &environment).unwrap();
    let mut old_reference = environment_bytes.clone();
    old_reference.extend_from_slice(format!("\nOLD_SOURCE={}\n", world.old.display()).as_bytes());
    std::fs::write(&environment, old_reference).unwrap();
    refused(
        &world,
        &ids,
        &authority,
        "unloaded unit's saved environment refers to old source",
    );
    std::fs::write(&environment, &environment_bytes).unwrap();
    let forbidden = draft.replace(
        "DATA_ROOT=",
        &format!(
            "OLD_SOURCE={},DATA_ROOT=",
            serde_json::to_string(world.old.to_str().unwrap()).unwrap()
        ),
    );
    write_owned(world.old.join(".devcoordinator.toml"), forbidden);
    refused(
        &world,
        &ids,
        &authority,
        "draft contains old absolute source reference",
    );
    write_owned(world.old.join(".devcoordinator.toml"), &draft);
    world.database.transaction(|connection|{connection.execute("UPDATE generations SET fingerprint='mismatched-applied-source' WHERE deployment_id=$1 AND number=$2",(&preview,number))?;Ok(())}).unwrap();
    refused(
        &world,
        &ids,
        &authority,
        "current generation fingerprint differs from saved applied receipt",
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE generations SET fingerprint=$1 WHERE deployment_id=$2 AND number=$3",
                (&generation.fingerprint, &preview, number),
            )?;
            Ok(())
        })
        .unwrap();
    let missing = world.old.with_file_name("missing-current-generation");
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=$3",
                (missing.to_string_lossy().into_owned(), &preview, number),
            )?;
            Ok(())
        })
        .unwrap();
    refused(
        &world,
        &ids,
        &authority,
        "selected generation data must remain available",
    );
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE generations SET path=$1 WHERE deployment_id=$2 AND number=$3",
                (world.old.to_string_lossy().into_owned(), &preview, number),
            )?;
            Ok(())
        })
        .unwrap();
    let destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(destination.path());
    assert_ne!(
        std::fs::metadata(destination.path()).unwrap().dev(),
        std::fs::metadata(&world.old).unwrap().dev()
    );
    world.database.transaction(|connection|{connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','draft-copy-destination','source','Destination',$1)",[destination.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    let mut copied = world.request.clone();
    copied.new_path = destination
        .path()
        .join("unsupported-draft-copy")
        .to_string_lossy()
        .into_owned();
    let error = world
        .registry
        .relocate_prepare(copied, &world.caller)
        .unwrap_err();
    assert!(error.message.contains("same-volume"), "{error:?}");
    assert_eq!(
        std::fs::read_dir(destination.path()).unwrap().count(),
        0,
        "draft copy refusal must precede transfer custody"
    );
    assert_eq!(saved(&world.database, &ids), authority);
    let prepared = world.prepare();
    assert_eq!(prepared.method, "rename");
    assert_eq!(prepared.pending_deployments.len(), 2);
    assert_eq!(
        saved(&world.database, &ids),
        authority,
        "prepare must not apply draft commands or change desired state"
    );
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    let mut different = configuration.clone();
    different.state_dir = world.old.with_file_name("different-runtime-context");
    assert!(
        world
            .registry
            .clone()
            .with_deployment_inputs(&different)
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "pending applied-input proof must not switch its configured runtime root"
    );
    let mut changed = environment_bytes.clone();
    changed.extend_from_slice(b"\nCHANGED_AFTER_PREPARE=1\n");
    std::fs::write(&environment, changed).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "saved environment drift must reject verification"
    );
    std::fs::write(&environment, &environment_bytes).unwrap();
    std::fs::rename(&environment, &hidden).unwrap();
    std::fs::write(&environment, &environment_bytes).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "same-byte replacement of saved environment must reject verification"
    );
    std::fs::remove_file(&environment).unwrap();
    std::fs::rename(&hidden, &environment).unwrap();
    write_owned(
        world.new.join("ignored/draft-input"),
        b"changed unapplied input",
    );
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "unapplied input drift must reject verification"
    );
    write_owned(
        world.new.join("ignored/draft-input"),
        b"private unapplied input must remain unchanged",
    );
    let mut changed = draft.clone();
    changed.push_str("\n# changed draft after prepare\n");
    write_owned(world.new.join(".devcoordinator.toml"), changed);
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err(),
        "draft changes must reject verification"
    );
    write_owned(world.new.join(".devcoordinator.toml"), &draft);
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        saved(&world.database, &ids),
        authority,
        "migration preserves the exact saved applied/failed specifications and stopped desired state"
    );
    assert_eq!(
        std::fs::read_to_string(world.new.join(".devcoordinator.toml")).unwrap(),
        draft
    );
    assert_eq!(
        std::fs::read(world.new.join("ignored/draft-input")).unwrap(),
        b"private unapplied input must remain unchanged"
    );
    assert_eq!(
        std::fs::read(data.join("history")).unwrap(),
        history,
        "migration must never start the stopped preview or execute the draft"
    );
    let moved = store.generation(&preview, number).unwrap().unwrap();
    assert_eq!(moved.path, world.new);
    assert_eq!(
        (moved.number, moved.commit_hash, moved.fingerprint),
        (
            generation.number,
            generation.commit_hash,
            generation.fingerprint
        )
    );
    assert_eq!(
        store.get(&preview).unwrap().unwrap().current_generation,
        Some(number)
    );
    assert!(
        store
            .get(&failed)
            .unwrap()
            .unwrap()
            .current_generation
            .is_none()
    );
}
