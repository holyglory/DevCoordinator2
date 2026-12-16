//! Native PostgreSQL fixtures for deployment ownership. These records and paths
//! belong only to this disposable fixture, never to the installed Coordinator.
use super::*;

struct World {
    _temporary: tempfile::TempDir,
    database: Database,
    old: PathBuf,
    sibling: PathBuf,
}

impl World {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let old = temporary.path().join("idle-worktree");
        let sibling = temporary.path().join("deployment-worktree");
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let database = Database::open(temporary.path().join("ownership.fixture")).unwrap();
        database.transaction(|connection| {
            connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('r-consumers',$1,'fixture','t',1000,'t')", [temporary.path().to_string_lossy().into_owned()])?;
            connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('w-idle','r-consumers',$1,'t','t'),('w-service','r-consumers',$2,'t','t')", (&old.to_string_lossy().into_owned(),&sibling.to_string_lossy().into_owned()))?;
            Ok(())
        }).unwrap();
        Self {
            _temporary: temporary,
            database,
            old,
            sibling,
        }
    }

    fn deployment(&self, state: &str) {
        self.database.transaction(|connection| {
            connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,previous_generation,created_at,created_by_uid,client,updated_at) VALUES('d-service','r-consumers','w-service','service','worktree','f','{}',$1,2,1,'t',1000,'fixture','t')", [state])?;
            for number in [1_u32,2] {
                connection.execute("INSERT INTO generations(deployment_id,number,path,fingerprint,created_at,state) VALUES('d-service',$1,$2,'f','t','retained')", (number,self.sibling.to_string_lossy().into_owned()))?;
            }
            Ok(())
        }).unwrap();
    }

    fn collect(&self) -> Result<Vec<RelocationConsumer>, DatabaseError> {
        self.database
            .read(|connection| collect_for(connection, "r-consumers", "w-idle", &self.old, false))
    }
}

#[test]
fn native_idle_worktree_ignores_unrelated_active_and_retained_deployment() {
    let world = World::new();
    world.deployment("running");
    let destination = world.old.with_file_name("destination");
    let current_policy = DraftPolicy::preparing(&destination);
    // The untouched legacy collector reproduces the original blanket refusal.
    assert!(
        world
            .database
            .read(|connection| collect(connection, "r-consumers"))
            .is_err()
    );
    for state in ["running", "stopped", "failed", "removed"] {
        world
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE deployments SET state=$1 WHERE deployment_id='d-service'",
                    [state],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            world.collect().unwrap().is_empty(),
            "unrelated {state} current/rollback deployment must not own the idle worktree"
        );
        let current = world.database.read(|connection| {
            collect_with_draft(
                connection,
                "r-consumers",
                "w-idle",
                &world.old,
                false,
                None,
                false,
                current_policy,
            )
        });
        assert!(
            current.unwrap().is_empty(),
            "an unrelated {state} historical recipe does not belong to this move"
        );
        world
            .database
            .read(|connection| {
                assert_unchanged_for(connection, "r-consumers", "w-idle", &world.old, false, &[])
            })
            .unwrap();
    }
    #[cfg(target_os = "linux")]
    {
        let absent_alias = world.sibling.join("optional");
        let declaration = world.sibling.join(".devcoordinator.toml");
        std::os::unix::fs::symlink("missing", &absent_alias).unwrap();
        std::fs::write(&declaration, "schema=999\nargument='optional'\n").unwrap();
        let captured = std::sync::Mutex::new(Vec::new());
        let observe = |expected: Option<&[TestReference]>| {
            world.database.read(|connection| {
                collect_with_draft(
                    connection,
                    "r-consumers",
                    "w-idle",
                    &world.old,
                    false,
                    None,
                    false,
                    DraftPolicy {
                        test_references: Some(&captured),
                        expected_test_references: expected,
                        ..current_policy
                    },
                )
            })
        };
        assert!(observe(None).unwrap().is_empty());
        let witnesses = captured.lock().unwrap().clone();
        assert_eq!(witnesses.len(), 1);
        assert!(witnesses[0].roots.is_empty());
        assert!(observe(Some(&witnesses)).unwrap().is_empty());
        std::fs::rename(&world.old, &destination).unwrap();
        assert!(observe(Some(&witnesses)).unwrap().is_empty());
        std::fs::rename(&destination, &world.old).unwrap();
        std::fs::rename(&absent_alias, world.sibling.join("retired-link")).unwrap();
        std::os::unix::fs::symlink("also-missing", &absent_alias).unwrap();
        assert!(
            observe(Some(&witnesses)).is_err(),
            "a changed lookup requires a fresh plan"
        );
        for (name, target) in [
            ("into-source", &world.old),
            ("into-destination", &destination),
        ] {
            std::os::unix::fs::symlink(target, world.sibling.join(name)).unwrap();
            std::fs::write(
                &declaration,
                format!("schema=999\narguments=['optional','{name}/child']\n"),
            )
            .unwrap();
            assert!(
                observe(None).is_err(),
                "later real or future path must still refuse"
            );
        }
        std::fs::remove_file(&absent_alias).unwrap();
        std::os::unix::fs::symlink("optional", &absent_alias).unwrap();
        std::fs::write(&declaration, "schema=999\nargument='optional'\n").unwrap();
        assert!(
            observe(None).is_err(),
            "a loop is not a proven missing path"
        );
    }
}

#[test]
fn native_exact_active_source_and_common_repository_move_remain_protected() {
    let world = World::new();
    world.deployment("running");
    assert!(
        world
            .database
            .read(|connection| collect_for(
                connection,
                "r-consumers",
                "w-service",
                &world.sibling,
                false
            ))
            .is_err()
    );
    assert!(
        world
            .database
            .read(|connection| collect_for(connection, "r-consumers", "w-idle", &world.old, true))
            .is_err()
    );
}

#[test]
fn native_retained_generation_origin_spec_and_compose_paths_own_their_source() {
    for cause in [
        "generation",
        "origin",
        "specification",
        "configuration",
        "relative-configuration",
    ] {
        let world = World::new();
        world.deployment("running");
        world.database.transaction(|connection| {
            match cause {
                "generation" => {connection.execute("UPDATE generations SET path=$1 WHERE number=1",[world.old.to_string_lossy().into_owned()])?;},
                "origin" => {connection.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('d-service',2,'w-idle',$1)",[world.old.to_string_lossy().into_owned()])?;},
                "specification" => {connection.execute("UPDATE deployments SET spec_json=$1",[serde_json::json!({"components":[{"volumes":[format!("{}:/data",world.old.display())]}]}).to_string()])?;},
                "configuration" => {
                    connection.execute("UPDATE deployments SET spec_json=$1",[serde_json::json!({"components":[{"compose_files":["compose.yaml"]}]}).to_string()])?;
                    std::fs::write(world.sibling.join("compose.yaml"),format!("services:\n  worker:\n    volumes: ['{}:/data']\n",world.old.display())).unwrap();
                },
                "relative-configuration" => {
                    connection.execute("UPDATE deployments SET spec_json=$1",[serde_json::json!({"components":[{"compose_files":["compose.yaml"]}]}).to_string()])?;
                    std::fs::write(world.sibling.join("compose.yaml"),"services:\n  worker:\n    volumes: ['../idle-worktree:/data']\n").unwrap();
                },
                _ => unreachable!(),
            }
            Ok(())
        }).unwrap();
        assert!(
            world.collect().is_err(),
            "{cause} dependency must remain protected"
        );
        assert!(
            world
                .database
                .read(|connection| collect_with_draft(
                    connection,
                    "r-consumers",
                    "w-idle",
                    &world.old,
                    false,
                    None,
                    false,
                    DraftPolicy::preparing(&world.old.with_file_name("destination"))
                ))
                .is_err(),
            "new scoped input receipts preserve the {cause} dependency"
        );
        assert!(
            world
                .database
                .read(|connection| assert_unchanged_for(
                    connection,
                    "r-consumers",
                    "w-idle",
                    &world.old,
                    false,
                    &[]
                ))
                .is_err()
        );
    }
}

#[test]
fn native_path_prefix_siblings_and_legacy_snapshot_defaults_stay_distinct() {
    let world = World::new();
    world.deployment("running");
    let other = PathBuf::from(format!("{}-copy", world.old.display()));
    std::fs::create_dir(&other).unwrap();
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE generations SET path=$1",
                [other.to_string_lossy().into_owned()],
            )?;
            connection.execute(
                "UPDATE deployments SET spec_json=$1",
                [serde_json::json!({"path":format!("{}:/data",other.display())}).to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(world.collect().unwrap().is_empty());
    let legacy:RelocationConsumer=serde_json::from_value(serde_json::json!({"deployment_id":"d-old","worktree_id":"w-idle","current_generation":1,"previous_generation":null,"spec_fingerprint":"f","specification":{},"generation_paths":[],"components":[]})).unwrap();
    assert_eq!(legacy.snapshot_version, 0);
    assert!(
        assert_supported(std::slice::from_ref(&legacy), std::slice::from_ref(&legacy)).is_err()
    );
}

fn write_process_config(path: &Path, version: u32) -> serde_json::Value {
    std::fs::write(path.join(".devcoordinator.toml"),format!("schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='process'\ncommand=['/bin/sh','-c','printf {version} >> starts; exec /usr/bin/sleep 300']\n")).unwrap();
    crate::repository_config::load_deployment_spec(path, "service")
        .unwrap()
        .canonical("worktree")
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn native_stopped_process_rebind_preserves_current_rollback_and_restarts() {
    use crate::systemd::{PersistentUnitSpec, SystemdControl};
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        unsafe { libc::geteuid() },
        0,
        "run only in the native root fixture driver"
    );
    let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert_ne!(uid, 0);
    let world = World::new();
    let current = world.old.join("current");
    let rollback = world.old.join("rollback");
    std::fs::create_dir(&current).unwrap();
    std::fs::create_dir(&rollback).unwrap();
    let saved = write_process_config(&world.old, 2);
    write_process_config(&current, 2);
    write_process_config(&rollback, 1);
    let environment = world._temporary.path().join("runtime.env");
    std::fs::write(&environment, "").unwrap();
    let log = world._temporary.path().join("runtime.log");
    std::fs::write(&log, "").unwrap();
    for path in [
        world._temporary.path(),
        &world.old,
        &current,
        &rollback,
        &environment,
        &log,
    ] {
        let native = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::chown(native.as_ptr(), uid, gid) }, 0);
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(if path.is_dir() { 0o755 } else { 0o640 }),
        )
        .unwrap();
    }
    let unit = format!(
        "devcoordinator2-rustint-relocation-{}-d-service-worker-g2.service",
        std::process::id()
    );
    let rollback_unit = unit.replace("-g2.service", "-g1.service");
    let systemd = crate::systemd::SystemdCli::default();
    struct Units(Vec<String>, String);
    impl Drop for Units {
        fn drop(&mut self) {
            let systemd = crate::systemd::SystemdCli::default();
            for unit in &self.0 {
                let _ = systemd.stop_unit(unit);
                let _ = systemd.reset_failed(unit);
            }
            if let Ok(cgroup) = systemd.control_group_path(&self.1)
                && systemd.prove_cgroup_empty(cgroup.as_deref(), std::time::Duration::ZERO)
            {
                let _ = systemd.stop_unit(&self.1);
            }
        }
    }
    let _units = Units(
        vec![unit.clone(), rollback_unit.clone()],
        format!(
            "devcoordinator2-rustint-relocation-{}.slice",
            std::process::id()
        ),
    );
    let start = |unit: &str, path: &Path, version: u32| {
        systemd.start_persistent(&PersistentUnitSpec {
            unit: unit.into(),
            slice_name: format!(
                "devcoordinator2-rustint-relocation-{}.slice",
                std::process::id()
            ),
            uid,
            gid,
            working_directory: path.to_path_buf(),
            environment_file: environment.clone(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("printf {version} >> starts; exec /usr/bin/sleep 300").into(),
            ],
            log_path: log.clone(),
            allow_new_privileges: false,
        })
    };
    start(&unit, &current, 2).unwrap();
    let wait_for = |path: &Path, expected: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(path).ok().as_deref() != Some(expected) {
            assert!(
                std::time::Instant::now() < deadline,
                "fixture service did not write its expected result"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    wait_for(&current.join("starts"), "2");
    let worker: crate::repository_config::ComponentSpec =
        serde_json::from_value(saved["components"][0].clone()).unwrap();
    let component_fingerprint =
        crate::deployment_state::DeploymentStore::component_fingerprint(&worker);
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,previous_generation,created_at,created_by_uid,client,updated_at) VALUES('d-service','r-consumers','w-idle','service','worktree','original-fingerprint',$1,'stopped',2,1,'t',$2,'fixture','t')",(saved.to_string(),uid))?;
        for (number,path) in [(1_u32,&rollback),(2_u32,&current)] {
            connection.execute("INSERT INTO generations(deployment_id,number,path,fingerprint,created_at,state) VALUES('d-service',$1,$2,$3,'t','retained')",(number,path.to_string_lossy().into_owned(),format!("generation-{number}")))?;
            connection.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('d-service',$1,'w-idle',$2)",(number,world.old.to_string_lossy().into_owned()))?;
        }
        connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES('d-service','worker','process',0,$2,'stopped','stopped','none',2,'unit',$1,'t')",(&unit,&component_fingerprint))?;
        Ok(())
    }).unwrap();
    assert!(
        world.collect().is_err(),
        "a stopped database record cannot hide a native active process"
    );
    systemd.stop_unit(&unit).unwrap();
    let snapshot = world.collect().unwrap();
    assert_eq!(snapshot.len(), 1);
    let new = world._temporary.path().join("relocated");
    std::fs::rename(&world.old, &new).unwrap();
    let source_config = new.join(".devcoordinator.toml");
    let original_config = std::fs::read(&source_config).unwrap();
    let mut modified = original_config.clone();
    modified.extend_from_slice(b"\n# changed after preparation\n");
    std::fs::write(&source_config, modified).unwrap();
    assert!(
        world
            .database
            .transaction(|connection| rebind_stopped(
                connection,
                "r-consumers",
                "w-idle",
                &world.old,
                &new,
                false,
                &snapshot,
                false,
                DraftPolicy::default(),
            ))
            .is_err(),
        "changed retained inputs must not partially update generation paths"
    );
    assert_eq!(
        crate::deployment_state::DeploymentStore::new(world.database.clone())
            .generation("d-service", 2)
            .unwrap()
            .unwrap()
            .path,
        current
    );
    std::fs::write(&source_config, original_config).unwrap();
    world
        .database
        .transaction(|connection| {
            rebind_stopped(
                connection,
                "r-consumers",
                "w-idle",
                &world.old,
                &new,
                false,
                &snapshot,
                false,
                DraftPolicy::default(),
            )?;
            connection.execute(
                "UPDATE worktrees SET worktree_path=$1 WHERE worktree_id='w-idle'",
                [new.to_string_lossy().into_owned()],
            )?;
            Ok(())
        })
        .unwrap();
    let store = crate::deployment_state::DeploymentStore::new(world.database.clone());
    let row = store.get("d-service").unwrap().unwrap();
    assert_eq!(
        (
            row.current_generation,
            row.previous_generation,
            row.spec_fingerprint.as_str()
        ),
        (Some(2), Some(1), "original-fingerprint")
    );
    assert_eq!(
        store.generation("d-service", 2).unwrap().unwrap().path,
        new.join("current")
    );
    assert_eq!(
        store
            .generation_origin("d-service", 1)
            .unwrap()
            .unwrap()
            .path,
        new
    );
    start(&unit, &new.join("current"), 2).unwrap();
    wait_for(&new.join("current/starts"), "22");
    systemd.stop_unit(&unit).unwrap();
    let retained = store.generation("d-service", 1).unwrap().unwrap();
    start(&rollback_unit, &retained.path, 1).unwrap();
    wait_for(&new.join("rollback/starts"), "1");
    systemd.stop_unit(&rollback_unit).unwrap();
    assert!(!world.old.exists());
}

#[test]
#[ignore = "requires root driver and the existing postgres:16-alpine native fixture image"]
fn native_container_bind_mount_protects_source_while_unrelated_active_container_does_not() {
    use crate::docker::{DockerControl, DockerInvocation, ExactContainerId};
    assert_eq!(
        unsafe { libc::geteuid() },
        0,
        "native container fixture requires its root driver"
    );
    let world = World::new();
    world.deployment("running");
    std::fs::write(world.sibling.join(".devcoordinator.toml"),"schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='docker'\nimage='postgres:16-alpine'\ncommand=['/bin/sh','-c','exec sleep 300']\n").unwrap();
    let saved = crate::repository_config::load_deployment_spec(&world.sibling, "service")
        .unwrap()
        .canonical("worktree");
    world
        .database
        .transaction(|connection| {
            connection.execute("UPDATE deployments SET spec_json=$1", [saved.to_string()])?;
            Ok(())
        })
        .unwrap();
    let docker = crate::docker::DockerCli::system();
    struct Containers(Vec<ExactContainerId>);
    impl Drop for Containers {
        fn drop(&mut self) {
            let docker = crate::docker::DockerCli::system();
            for identity in &self.0 {
                let _ = docker.remove_container(identity, true);
            }
        }
    }
    let mut cleanup = Containers(Vec::new());
    let create = |bound: bool| {
        let mut args: Vec<std::ffi::OsString> = vec![
            "create".into(),
            "--network=none".into(),
            "--label=devcoordinator2.deployment=d-service".into(),
            "--label=devcoordinator2.repository=r-consumers".into(),
            "--label=devcoordinator2.worktree=w-service".into(),
            "--label=devcoordinator2.component=worker".into(),
            "--label=devcoordinator2.generation=2".into(),
            "--entrypoint=/bin/sh".into(),
        ];
        if bound {
            args.push(
                format!(
                    "--mount=type=bind,src={},dst=/source,readonly",
                    world.old.display()
                )
                .into(),
            );
        }
        args.extend([
            "postgres:16-alpine".into(),
            "-c".into(),
            "exec sleep 300".into(),
        ]);
        let output = docker
            .invoke(DockerInvocation::new(args, std::time::Duration::from_secs(30)).unwrap())
            .unwrap();
        assert!(
            output.success(),
            "isolated native container creation failed"
        );
        ExactContainerId::parse(output.stdout.trim().to_owned()).unwrap()
    };
    let unrelated = create(false);
    cleanup.0.push(unrelated.clone());
    docker.start_container(&unrelated).unwrap();
    let worker: crate::repository_config::ComponentSpec =
        serde_json::from_value(saved["components"][0].clone()).unwrap();
    let component_fingerprint =
        crate::deployment_state::DeploymentStore::component_fingerprint(&worker);
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES('d-service','worker','docker',0,$2,'running','running','healthy',2,'container',$1,'t')",(unrelated.as_str(),&component_fingerprint))?;Ok(())
    }).unwrap();
    assert!(
        world.collect().unwrap().is_empty(),
        "an unrelated live native deployment must not own the idle worktree"
    );
    let bound = create(true);
    cleanup.0.push(bound.clone());
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE components SET binding_identity=$1,desired_state='stopped',state='stopped'",
                [bound.as_str()],
            )?;
            Ok(())
        })
        .unwrap();
    let active_error = world.collect().unwrap_err();
    assert!(
        matches!(active_error, DatabaseError::Domain(_)),
        "active indirect ownership must refuse relocation"
    );
    world
        .database
        .transaction(|connection| {
            connection.execute("UPDATE deployments SET state='stopped'", [])?;
            Ok(())
        })
        .unwrap();
    let error = world.collect().unwrap_err();
    match error {
        DatabaseError::Domain(error) => assert!(
            error.message.contains("still binds the old source path"),
            "{}",
            error.message
        ),
        other => panic!("unexpected fixture failure: {other}"),
    };
    assert!(world.old.is_dir());
}

#[test]
fn scoped_reference_requires_real_generations_and_proves_stable_postgres_zero() {
    use crate::deployment_state::DeploymentStore;

    let world = World::new();
    world.deployment("stopped");
    let declaration = format!(
        "schema=2\n[test.qa]\nenv={{INPUT={}}}\n[[test.qa.check]]\nname='read'\ntier='development'\ncommand=['cat']\n[deployment.service]\nsource='worktree'\ncomponents=['db']\n[deployment.service.component.db]\ntype='postgres'\ndatabase='app'\nuser='app'\n",
        serde_json::to_string(world.old.to_str().unwrap()).unwrap()
    );
    std::fs::write(world.sibling.join(".devcoordinator.toml"), declaration).unwrap();
    let spec = crate::repository_config::load_deployment_spec(&world.sibling, "service").unwrap();
    let fingerprint = DeploymentStore::component_fingerprint(&spec.components[0]);
    world.database.transaction(|connection| {
        connection.execute("UPDATE deployments SET spec_json=$1 WHERE deployment_id='d-service'", [spec.canonical("worktree").to_string()])?;
        connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,updated_at) VALUES('d-service','db','postgres',0,$1,'stopped','stopped','unknown',0,'t')", [&fingerprint])?;
        Ok(())
    }).unwrap();
    let collect = || {
        world.database.read(|connection| {
            collect_with_draft(
                connection,
                "r-consumers",
                "w-idle",
                &world.old,
                false,
                None,
                false,
                DraftPolicy {
                    scoped_configuration: true,
                    ..Default::default()
                },
            )
        })
    };
    assert!(collect().unwrap().is_empty());
    for sql in [
        "UPDATE components SET generation=3",
        "UPDATE components SET generation=0, type='process'",
        "UPDATE components SET type='postgres', spec_fingerprint='different'",
    ] {
        world
            .database
            .transaction(|connection| {
                connection.execute_batch(sql)?;
                Ok(())
            })
            .unwrap();
        assert!(
            collect()
                .unwrap_err()
                .to_string()
                .contains("missing applied or rollback")
        );
    }
}
