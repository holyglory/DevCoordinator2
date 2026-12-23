//! Scoped relocation extends the existing real Git/PostgreSQL acceptance world.
use super::*;

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_retained_generation_adoption_checks_its_recorded_head_before_registration() {
    for mismatch in [false, true] {
        let world = World::new();
        let declaration = "schema=2\n[deployment.service]\nsource='checkout'\ncomponents=['worker']\n[deployment.service.component.worker]\ntype='process'\ncommand=['/bin/true']\n";
        write_owned(world.old.join(".devcoordinator.toml"), declaration);
        write_owned(world.old.join("version"), "one\n");
        git(&world.old, &["add", ".devcoordinator.toml", "version"]);
        git(&world.old, &["commit", "-qm", "recorded generation"]);
        let expected_head = git(&world.old, &["rev-parse", "HEAD"]);
        let generation = world.old.with_file_name("retained-generation");
        git(
            &world.old,
            &[
                "worktree",
                "add",
                "--detach",
                "-q",
                generation.to_str().unwrap(),
                &expected_head,
            ],
        );
        write_owned(world.old.join("version"), "two\n");
        git(&world.old, &["add", "version"]);
        git(
            &world.old,
            &["commit", "-qm", "different code, unchanged configuration"],
        );
        if mismatch {
            let changed_head = git(&world.old, &["rev-parse", "HEAD"]);
            git(&generation, &["checkout", "--detach", "-q", &changed_head]);
        }
        let specification =
            crate::repository_config::load_deployment_spec(&world.old, "service").unwrap();
        let fingerprint = crate::deployment_state::DeploymentStore::component_fingerprint(
            &specification.components[0],
        );
        let unit = format!(
            "devcoordinator2-rustint-review-{}-d-adoption-worker-g1.service",
            std::process::id()
        );
        world.database.transaction(|connection| {
            connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,created_at,created_by_uid,client,updated_at) VALUES('d-adoption',$1,$2,'service','checkout','recorded',$3,'stopped',1,'t',$4,'fixture','t')", (&world.registered.repository_id, &world.registered.worktree_id, specification.canonical("checkout").to_string(), world.caller.uid))?;
            connection.execute("INSERT INTO generations(deployment_id,number,commit_hash,path,fingerprint,created_at,state) VALUES('d-adoption',1,$1,$2,'recorded','t','current')", (&expected_head, generation.to_string_lossy().into_owned()))?;
            connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES('d-adoption','worker','process',0,$1,'stopped','stopped','none',1,'unit',$2,'t')", (&fingerprint,&unit))?;
            Ok(())
        }).unwrap();
        let result = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        let registered = world
            .database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_path=$1)",
                        [generation.to_string_lossy().into_owned()],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(DatabaseError::from)
            })
            .unwrap();
        if mismatch {
            assert!(
                !registered,
                "a different commit must not acquire the retained generation's registration"
            );
            assert!(result.unwrap_err().message.contains("commit"));
        } else {
            assert!(
                registered,
                "the exact stopped retained generation can be adopted"
            );
            let prepared = result.unwrap();
            world
                .registry
                .relocate_cancel(World::reference(&prepared), &world.caller)
                .unwrap();
        }
    }
}

fn linked_request(world: &World, old: &Path, new: &Path) -> api::Prepare {
    let linked = world.add_linked(old);
    let mut request = world.request.clone();
    request.worktree_id = linked.worktree_id;
    request.old_path = old.to_string_lossy().into_owned();
    request.new_path = new.to_string_lossy().into_owned();
    request
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_idle_linked_move_keeps_busy_and_missing_siblings_available() {
    #[cfg(target_os = "linux")]
    verify_continuous_linked_source_move();
    let world = World::new();
    let old = world.old.with_file_name("idle");
    let new = world.old.with_file_name("idle-moved");
    let request = linked_request(&world, &old, &new);
    let missing = world.old.with_file_name("missing");
    git(
        &world.old,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "missing",
            missing.to_str().unwrap(),
        ],
    );
    let missing_registration = world
        .registry
        .register(&missing, world.caller.uid, world.caller.gid)
        .unwrap();
    std::fs::remove_dir_all(&missing).unwrap();
    let mut process = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args(["--init-groups", "--reset-env", "--", "/usr/bin/sleep", "60"])
        .current_dir(&world.old)
        .spawn()
        .unwrap();
    let result = world
        .registry
        .relocate_prepare(request.clone(), &world.caller);
    process.kill().unwrap();
    process.wait().unwrap();
    let prepared =
        result.expect("a busy primary and missing sibling do not use the idle linked source");
    assert_eq!(
        world.observe(&world.old).unwrap(),
        (
            world.registered.repository_id.clone(),
            world.registered.worktree_id.clone()
        )
    );
    git(&world.old, &["branch", "sibling-progress"]);
    write_owned(
        world.old.join(".git/hooks/fixture-sibling-hook"),
        "sibling hook churn\n",
    );
    write_owned(
        world.old.join("sibling-object.txt"),
        "sibling object churn\n",
    );
    git(&world.old, &["hash-object", "-w", "sibling-object.txt"]);
    git(
        &world.old,
        &[
            "worktree",
            "move",
            old.to_str().unwrap(),
            new.to_str().unwrap(),
        ],
    );
    let committed = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert!(!old.exists());
    assert_eq!(
        world.observe(&new).unwrap(),
        (request.repository_id, request.worktree_id)
    );
    world
        .database
        .read(|connection| {
            let path: String = connection.query_row(
                "SELECT worktree_path FROM worktrees WHERE worktree_id=$1",
                [&missing_registration.worktree_id],
                |row| row.get(0),
            )?;
            assert_eq!(path, missing.to_str().unwrap());
            Ok(())
        })
        .unwrap();
}

#[cfg(target_os = "linux")]
fn verify_continuous_linked_source_move() {
    let world = World::new();
    let old = world.old.with_file_name("client-linked");
    let new = world.old.with_file_name("client-moved");
    let mut request = linked_request(&world, &old, &new);
    let administration = PathBuf::from(git(&old, &["rev-parse", "--absolute-git-dir"]));
    let (process, reader) = reader_in(&world, &old, Vec::new());
    request.additional_cwd_readers = vec![reader];
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    let original = old.metadata().unwrap().ino();
    std::os::unix::fs::symlink(&new, &new).unwrap();
    std::os::unix::fs::lchown(&new, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &old,
        rustix::fs::CWD,
        &new,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .unwrap();
    write_owned(
        administration.join("gitdir"),
        format!("{}/.git\n", new.display()),
    );
    let reference = World::reference(&prepared);
    world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    let client = std::fs::read_link(format!("/proc/{}/cwd", process.0.id())).unwrap();
    assert_eq!(client, new);
    assert_eq!(old.canonicalize().unwrap(), new);
    assert_eq!(new.metadata().unwrap().ino(), original);
    assert_eq!(
        world.observe(&new).unwrap(),
        (request.repository_id, request.worktree_id)
    );
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_linked_move_does_not_fence_or_change_a_sibling_deployment() {
    let world = World::new();
    let old = world.old.with_file_name("idle");
    let new = world.old.with_file_name("idle-moved");
    let request = linked_request(&world, &old, &new);
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,created_at,created_by_uid,client,updated_at) VALUES('d-scoped-sibling',$1,$2,'fixture','worktree','f','{}','running',1,'t',1,'fixture','t')", (&world.registered.repository_id, &world.registered.worktree_id))?;
        Ok(())
    }).unwrap();
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    world
        .registry
        .ensure_checkout_execution_available(
            &world.registered.repository_id,
            &world.registered.worktree_id,
        )
        .unwrap();
    world
        .registry
        .registered_execution_source(&world.old)
        .unwrap();
    assert!(
        world
            .registry
            .ensure_checkout_execution_available(&request.repository_id, &request.worktree_id)
            .is_err()
    );
    assert!(world.preview(&old).is_err());
    git(
        &world.old,
        &[
            "worktree",
            "move",
            old.to_str().unwrap(),
            new.to_str().unwrap(),
        ],
    );
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    world.database.read(|connection| {
        let state: (String, u32, String) = connection.query_row("SELECT state,current_generation,worktree_id FROM deployments WHERE deployment_id='d-scoped-sibling'", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(state, ("running".into(),1,world.registered.worktree_id.clone()));
        Ok(())
    }).unwrap();
}

fn protect_path(world: &World, path: &Path) {
    let metadata =
        std::fs::metadata(path).unwrap_or_else(|_| std::fs::metadata(&world.old).unwrap());
    let record = serde_json::json!({
        "artifact":{
            "artifact_id":"a-scoped", "revision":1,
            "repository_id":world.registered.repository_id,
            "name":"Protected fixture checkout", "kind":"worktree",
            "effect":"source_worktree", "ownership":"fixture",
            "observed_since_ms":0, "safety":"in_use", "reasons":[],
            "protected":true, "deletable":false, "automatic_eligible":false,
            "dependencies":[], "aliases":[]
        },
        "resource_key":"scoped-resource", "ancestor_keys":[],
        "locator":{"type":"directory","path":path,"root":world._temporary.path(),"device":metadata.dev(),"inode":metadata.ino()},
        "fingerprint":"fixture", "last_activity_signature":"fixture",
        "discovered_effect":"source_worktree", "disposal_approved":false,
        "blockers":[], "recovery_verified":false, "private_aliases":[]
    });
    serde_json::from_value::<crate::storage::model::Record>(record.clone()).unwrap();
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES('a-scoped',$1,'worktree',1,$2,0)", (&world.registered.repository_id, record.to_string()))?;
        connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) VALUES('l-scoped','fixture','{\"artifact_ids\":[\"a-scoped\"]}',9223372036854775807)", [])?;
        Ok(())
    }).unwrap();
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_linked_leases_cover_only_the_source_destination_and_private_git_metadata() {
    for protection in ["sibling", "source", "destination", "git"] {
        let world = World::new();
        let old = world.old.with_file_name("idle");
        let new = world.old.with_file_name("idle-moved");
        let request = linked_request(&world, &old, &new);
        let git_dir = world.old.join(".git/worktrees/idle");
        let path = match protection {
            "sibling" => &world.old,
            "source" => &old,
            "destination" => &new,
            _ => &git_dir,
        };
        protect_path(&world, path);
        let result = world.registry.relocate_prepare(request, &world.caller);
        if protection == "sibling" {
            let prepared = result.expect("a sibling-only lease must not block the move");
            git(
                &world.old,
                &[
                    "worktree",
                    "move",
                    old.to_str().unwrap(),
                    new.to_str().unwrap(),
                ],
            );
            world
                .registry
                .relocate_commit(World::reference(&prepared), &world.caller)
                .unwrap();
            world.database.read(|connection| {
                let protected: (u64,bool) = connection.query_row("SELECT revision,EXISTS(SELECT 1 FROM storage_leases WHERE lease_id='l-scoped') FROM storage_artifacts WHERE artifact_id='a-scoped'", [], |row| Ok((row.get(0)?,row.get(1)?)))?;
                assert_eq!(protected,(1,true));
                Ok(())
            }).unwrap();
        } else {
            assert!(
                result.unwrap_err().message.contains("resource lease"),
                "{protection} must remain protected"
            );
        }
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_registered_legacy_source_moves_to_declared_destination_without_widening_roots() {
    let mut world = World::new();
    let destination = world.old.with_file_name("destination-root");
    std::fs::create_dir(&destination).unwrap();
    own(&destination);
    world.new = destination.join("moved");
    world.request.new_path = world.new.to_string_lossy().into_owned();
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE project_roots SET absolute_path=$1 WHERE project_id='p-relocation'",
                [destination.to_string_lossy().into_owned()],
            )?;
            Ok(())
        })
        .unwrap();
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        world.observe(&world.new).unwrap(),
        (
            world.registered.repository_id.clone(),
            world.registered.worktree_id.clone()
        )
    );
    assert!(!world.old.exists());
    previous_external_reads();
    stopped_owned_source_environment();
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_unowned_source_cannot_borrow_a_project_checkout_binding() {
    let world = World::new();
    let unrelated = world.old.with_file_name("unowned");
    std::fs::create_dir(&unrelated).unwrap();
    own(&unrelated);
    git(&unrelated, &["init", "-q", "-b", "main"]);
    write_owned(unrelated.join("valuable.txt"), "unowned source\n");
    let mut request = world.request.clone();
    request.old_path = unrelated.to_string_lossy().into_owned();
    let refused = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap_err();
    assert!(
        refused
            .message
            .contains("project checkout, physical repository and source path do not match")
    );
    assert!(unrelated.join("valuable.txt").exists());
    world
        .database
        .read(|connection| {
            let count: u32 =
                connection.query_row("SELECT count(*) FROM repository_relocations", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(count, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_linked_verification_still_rejects_target_content_head_and_index_changes() {
    verify_manifest_bound_git_payload();
    for mutation in ["content", "head", "index"] {
        let world = World::new();
        let old = world.old.with_file_name("idle");
        let new = world.old.with_file_name("idle-moved");
        let request = linked_request(&world, &old, &new);
        let prepared = world
            .registry
            .relocate_prepare(request, &world.caller)
            .unwrap();
        git(
            &world.old,
            &[
                "worktree",
                "move",
                old.to_str().unwrap(),
                new.to_str().unwrap(),
            ],
        );
        match mutation {
            "content" => write_owned(new.join("tracked.txt"), "changed after prepare\n"),
            "head" => {
                git(&new, &["checkout", "-q", "--detach"]);
            }
            _ => {
                git(&new, &["update-index", "--assume-unchanged", "tracked.txt"]);
            }
        }
        let refused = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(
            refused.message.contains("do not match the prepared source"),
            "{mutation}: {}",
            refused.message
        );
        assert!(new.exists());
        world
            .database
            .read(|connection| {
                let state: String = connection.query_row(
                    "SELECT state FROM repository_relocations WHERE relocation_id=$1",
                    [&prepared.relocation_id],
                    |row| row.get(0),
                )?;
                assert_eq!(state, "prepared");
                Ok(())
            })
            .unwrap();
    }
}

fn verify_manifest_bound_git_payload() {
    let world = World::new();
    let old = world.old.with_file_name("manifest-worktree");
    let new = world.old.with_file_name("manifest-moved");
    let mut request = linked_request(&world, &old, &new);
    let run = "t20261123T223631Z-b79348";
    let at = |delta| {
        (time::OffsetDateTime::now_utc() + time::Duration::seconds(delta))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    };
    let started = at(-1);
    let input = PathBuf::from(".runtime").join(run).join("input");
    let admin = input.join(".git");
    let manifest = input.parent().unwrap().join("input-manifest.json");
    for relative in [
        PathBuf::from(".runtime"),
        input.parent().unwrap().to_path_buf(),
        input.clone(),
        admin.clone(),
        PathBuf::from(".devcoordinator"),
        PathBuf::from(".devcoordinator/test"),
    ] {
        std::fs::create_dir(old.join(&relative)).unwrap();
        own(&old.join(relative));
    }
    let head = b"ref: refs/heads/main\n";
    let config = b"[core]\n repositoryformatversion = 0\n bare = false\n";
    let mut files = std::collections::BTreeMap::new();
    for (name, contents) in [("HEAD", head.as_slice()), ("config", config.as_slice())] {
        let path = old.join(&admin).join(name);
        write_owned(&path, contents);
        files.insert(name,serde_json::json!({"path":path,"bytes":contents.len(),"sha256":lower_hex(&Sha256::digest(contents))}));
    }
    let manifest_bytes =
        serde_json::to_vec(&serde_json::json!({"schema_version":1,"component_files":files}))
            .unwrap();
    write_owned(old.join(&manifest), &manifest_bytes);
    let history = serde_json::json!({"schema":2,"runs":[{"run_id":run,"test":"read-inputs","status":"passed","started_at":started,"finished_at":at(0),"duration_seconds":1.0,"exit_code":0}]});
    write_owned(
        old.join(".devcoordinator/test/history.json"),
        serde_json::to_vec(&history).unwrap(),
    );
    assert_eq!(
        crate::test_state::TestRunStore
            .read_history(&old)
            .unwrap()
            .len(),
        1
    );
    let error = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap_err();
    assert!(error.message.contains("nested Git"), "{error:?}");
    request.retained_git_input_manifest = Some(api::RetainedGitInputManifest {
        run_id: run.into(),
        manifest: manifest.clone(),
        manifest_sha256: lower_hex(&Sha256::digest(&manifest_bytes)),
        inputs: vec![input],
    });
    let error = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap_err();
    assert!(error.message.contains("terminal-run payload"), "{error:?}");
    let evidence = serde_json::json!({"schema":2,"runs":[{"run_id":run,"test":"read-inputs","proof":"complete","status":"passed","source_digest":"0".repeat(64),"config_digest":"1".repeat(64),"requested_tier":"development","readiness_eligible":false,"selection":["collect-inputs"],"checks":[{"name":"collect-inputs","status":"passed","duration_seconds":0.1,"exit":{"code":0,"signal":null},"artifacts":[],"streams":[]}]}]});
    write_owned(
        old.join(".devcoordinator/test/evidence.json"),
        serde_json::to_vec(&evidence).unwrap(),
    );
    let config_path = old.join(&admin).join("config");
    let modified = config
        .iter()
        .map(|b| if *b == b'0' { b'1' } else { *b })
        .collect::<Vec<_>>();
    write_owned(&config_path, &modified);
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err()
    );
    write_owned(&config_path, config);
    let extra = old.join(&admin).join("unreviewed");
    write_owned(&extra, "additional data");
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err()
    );
    std::fs::remove_file(extra).unwrap();
    let prepared = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    let reference = World::reference(&prepared);
    git(
        &world.old,
        &[
            "worktree",
            "move",
            old.to_str().unwrap(),
            new.to_str().unwrap(),
        ],
    );
    world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(std::fs::read(new.join(manifest)).unwrap(), manifest_bytes);
    assert_eq!(std::fs::read(new.join(&admin).join("HEAD")).unwrap(), head);
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_primary_move_preserves_missing_prunable_checkout_history() {
    let world = World::new();
    let missing = world.old.with_file_name("missing");
    let registered = world.add_linked(&missing);
    std::fs::remove_dir_all(&missing).unwrap();
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .database
        .read(|connection| {
            let path: String = connection.query_row(
                "SELECT worktree_path FROM worktrees WHERE worktree_id=$1",
                [&registered.worktree_id],
                |row| row.get(0),
            )?;
            assert_eq!(path, missing.to_str().unwrap());
            Ok(())
        })
        .unwrap();
    assert!(!missing.exists());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_linked_move_refuses_a_process_in_its_private_git_directory() {
    let world = World::new();
    let old = world.old.with_file_name("idle");
    let new = world.old.with_file_name("idle-moved");
    let request = linked_request(&world, &old, &new);
    let mut process = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args(["--init-groups", "--reset-env", "--", "/usr/bin/sleep", "60"])
        .current_dir(world.old.join(".git/worktrees/idle"))
        .spawn()
        .unwrap();
    let refused = world
        .registry
        .relocate_prepare(request.clone(), &world.caller);
    process.kill().unwrap();
    process.wait().unwrap();
    assert!(refused.unwrap_err().message.contains("active_process"));
    let prepared = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_git_rechecks_native_use_after_prepare_and_commit_fingerprints() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for committing in [false, true] {
        let mut world = World::new();
        let prepared = if committing {
            let receipt = world.prepare();
            std::fs::rename(&world.old, &world.new).unwrap();
            Some(receipt)
        } else {
            None
        };
        let path = if committing { &world.new } else { &world.old }.clone();
        let checks = AtomicUsize::new(0);
        let child = Arc::new(std::sync::Mutex::new(None::<std::process::Child>));
        let observed_child = child.clone();
        let owner = world.caller.clone();
        // The existing external-blocker boundary is invoked before and after
        // hashing. Introduce a real process at the second invocation without
        // a timing assumption or an expensive artificial source tree.
        world.registry.additional_archive_blockers = Arc::new(move |_: &str, current: &Path| {
            if current == path && checks.fetch_add(1, Ordering::SeqCst) == 1 {
                let process = Command::new("/usr/bin/setpriv")
                    .args([
                        format!("--reuid={}", owner.uid),
                        format!("--regid={}", owner.gid),
                    ])
                    .args(["--init-groups", "--reset-env", "--", "/usr/bin/sleep", "60"])
                    .current_dir(&path)
                    .spawn()
                    .unwrap();
                *observed_child.lock().unwrap() = Some(process);
            }
            Ok(None)
        });
        let refused = if let Some(receipt) = &prepared {
            world
                .registry
                .relocate_commit(World::reference(receipt), &world.caller)
        } else {
            world
                .registry
                .relocate_prepare(world.request.clone(), &world.caller)
        };
        let mut process = child
            .lock()
            .unwrap()
            .take()
            .expect("late process must have been introduced");
        process.kill().unwrap();
        process.wait().unwrap();
        assert!(refused.unwrap_err().message.contains("active_process"));
        world.registry.additional_archive_blockers = Arc::new(NoAdditionalArchiveBlockers);
        if let Some(receipt) = &prepared {
            world
                .registry
                .relocate_commit(World::reference(receipt), &world.caller)
                .unwrap();
        } else {
            let receipt = world.prepare();
            world
                .registry
                .relocate_cancel(World::reference(&receipt), &world.caller)
                .unwrap();
        }
    }
}

fn stopped_owned_source_environment() {
    let mut world = World::new();
    let config = format!(
        "schema=2\n[deployment.downloads]\nsource='worktree'\ncomponents=['center']\n[deployment.downloads.component.center]\ntype='process'\ncommand=['/usr/bin/true']\n[deployment.downloads.component.center.env]\nSHARED_PROJECT_ROOT='{}'\n",
        world.old.display()
    );
    write_owned(world.old.join(".devcoordinator.toml"), &config);
    let inbox = world.old.join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    own(&inbox);
    write_owned(inbox.join("catalog"), "catalog rows\n");
    git(&world.old, &["add", ".devcoordinator.toml"]);
    git(
        &world.old,
        &["commit", "-qm", "declare stopped owner environment"],
    );
    let head = git(&world.old, &["rev-parse", "HEAD"]);
    let generation = world.old.with_file_name("stopped-deployment-generation");
    git(
        &world.old,
        &[
            "worktree",
            "add",
            "--detach",
            generation.to_str().unwrap(),
            &head,
        ],
    );
    let generated = world
        .registry
        .register(&generation, world.caller.uid, world.caller.gid)
        .unwrap();
    assert_ne!(generated.worktree_id, world.registered.worktree_id);
    let spec = crate::repository_config::load_deployment_spec(&world.old, "downloads").unwrap();
    let saved = spec.canonical("worktree").to_string();
    let fp = crate::deployment_state::DeploymentStore::component_fingerprint(&spec.components[0]);
    let old = world.old.to_string_lossy().into_owned();
    world.database.transaction(|connection| {
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,created_at,created_by_uid,client,updated_at) VALUES('d-owner-environment',$1,$2,'downloads','worktree','f',$3,'stopped',1,'t',$4,'fixture','t')",(&world.registered.repository_id,&world.registered.worktree_id,&saved,world.caller.uid))?;
        connection.execute("INSERT INTO generations(deployment_id,number,commit_hash,path,fingerprint,created_at,state) VALUES('d-owner-environment',1,$1,$2,'f','t','current')",(&head,generation.to_string_lossy().into_owned()))?;
        connection.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('d-owner-environment',1,$1,$2)",(&world.registered.worktree_id,&old))?;
        connection.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES('d-owner-environment','center','process',0,$1,'stopped','stopped','unknown',1,'unit','dc2-fixture-d-owner-environment-center-g1.service','t')",[fp])?;
        Ok(())
    }).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    world.request.preserve_external_environment_reads = true;
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    world.request.preserve_external_environment_reads = false;
    world.request.preserve_stopped_source_environment = true;
    let mut unexpected: serde_json::Value = serde_json::from_str(&saved).unwrap();
    unexpected["components"][0]["env"]["UNREVIEWED_INBOX"] =
        serde_json::Value::String(inbox.to_string_lossy().into_owned());
    let set_spec = |value: &str| {
        world
            .database
            .transaction(|c| {
                c.execute(
                    "UPDATE deployments SET spec_json=$1 WHERE deployment_id='d-owner-environment'",
                    [value],
                )?;
                Ok(())
            })
            .unwrap()
    };
    set_spec(&unexpected.to_string());
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    set_spec(&saved);
    let saved_database: String = world
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT spec_json FROM deployments WHERE deployment_id='d-owner-environment'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let prepared = world.prepare();
    let reference = World::reference(&prepared);
    let sibling_marker = std::fs::read(generation.join(".git")).unwrap();
    let marker_inode = std::fs::symlink_metadata(generation.join(".git"))
        .unwrap()
        .ino();
    std::fs::rename(&world.old, &world.new).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    std::os::unix::fs::symlink(&world.new, &world.old).unwrap();
    std::os::unix::fs::lchown(&world.old, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    assert_eq!(
        std::fs::read(inbox.join("catalog")).unwrap(),
        b"catalog rows\n"
    );
    world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(
        std::fs::read(generation.join(".git")).unwrap(),
        sibling_marker
    );
    assert_eq!(
        std::fs::symlink_metadata(generation.join(".git"))
            .unwrap()
            .ino(),
        marker_inode
    );
    assert_eq!(git(&generation, &["rev-parse", "HEAD"]), head);
    world.database.read(|c|{
        let row: (String,String,String,String)=c.query_row("SELECT d.state,d.spec_json,o.path,g.path FROM deployments d JOIN generation_source_origins o USING(deployment_id) JOIN generations g ON g.deployment_id=d.deployment_id AND g.number=o.number WHERE d.deployment_id='d-owner-environment'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        assert_eq!(row,("stopped".into(),saved_database,world.new.to_string_lossy().into_owned(),generation.to_string_lossy().into_owned())); Ok(())
    }).unwrap();
    let result = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args(["--init-groups", "--reset-env", "--", "/usr/bin/touch"])
        .arg(inbox.join("new-item"))
        .status()
        .unwrap();
    assert!(
        result.success(),
        "the original inbox remains writable for the deployment owner"
    );
    assert_eq!(
        std::fs::metadata(world.new.join("inbox/new-item"))
            .unwrap()
            .uid(),
        world.caller.uid
    );
}

fn previous_external_reads() {
    let mut world = World::new();
    let app = world.old.with_file_name("app");
    let media = world.old.with_file_name("media");
    let sub = media.join("objects");
    for directory in [&app, &media, &sub] {
        std::fs::create_dir(directory).unwrap();
        own(directory);
    }
    write_owned(sub.join("fixture"), "durable original\n");
    std::os::unix::fs::symlink(&media, world.old.join("media")).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    let config = format!(
        "schema=2\n[deployment.service]\nsource='worktree'\ncomponents=['web']\n[deployment.service.component.web]\ntype='docker'\nimage='fixture:local'\n[deployment.service.component.web.env]\nMEDIA='{}'\n",
        world.old.join("media/objects").display()
    );
    let deployment_config = super::deployment_journey::config(&world);
    world.registry = world
        .registry
        .clone()
        .with_deployment_inputs(&deployment_config);
    let config = format!(
        "{config}\n[deployment.reader]\nsource='worktree'\ncomponents=['web']\n[deployment.reader.component.web]\ntype='process'\ncommand=['/usr/bin/sleep','30']\n[deployment.reader.component.web.env]\nMEDIA='{}'\n",
        world.old.join("media/objects").display()
    );
    write_owned(app.join(".devcoordinator.toml"), &config);
    git(&app, &["add", ".devcoordinator.toml"]);
    git(&app, &["commit", "-qm", "foreign stopped application"]);
    let registered = world
        .registry
        .register(&app, world.caller.uid, world.caller.gid)
        .unwrap();
    assert_ne!(registered.repository_id, world.registered.repository_id);
    assert_ne!(registered.worktree_id, world.registered.worktree_id);
    let spec = crate::repository_config::load_deployment_spec(&app, "service").unwrap();
    let saved = spec.canonical("worktree").to_string();
    let fp = crate::deployment_state::DeploymentStore::component_fingerprint(&spec.components[0]);
    world.database.transaction(|c|{
        c.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES('d-external-reads',$1,$2,'service','worktree','f',$3,'stopped','t',$4,'fixture','t')",(&registered.repository_id,&registered.worktree_id,&saved,world.caller.uid))?;
        c.execute("INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,updated_at) VALUES('d-external-reads','web','docker',0,$1,'stopped','stopped','unknown','t')",[fp])?;
        Ok(())
    }).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    let deployments = crate::deployments::Deployments::new(
        deployment_config.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let reader = crate::deployment_state::DeploymentStore::deployment_id(
        &registered.worktree_id,
        "reader",
        "worktree",
    );
    let _stop = deployment_journey::StopDeployments {
        deployments: &deployments,
        caller: &world.caller,
        ids: std::slice::from_ref(&reader),
    };
    let applied = deployments
        .apply(app.to_str(), Some("reader"), None, &world.caller)
        .unwrap();
    deployments
        .control("stop", None, None, Some(&reader), None, &world.caller)
        .unwrap();
    let generation = applied.current_generation.unwrap();
    let layout = crate::deployment_files::DeploymentFiles::new(
        deployment_config.deployments_dir(),
        deployment_config.secrets_dir(),
    );
    let environment = layout.environment_path(&reader, "web", generation).unwrap();
    let original = std::fs::read(&environment).unwrap();
    write_owned(
        app.join(".devcoordinator.toml"),
        config.replace("'30'", "'31'"),
    );

    world.request.preserve_external_environment_reads = true;
    for extra in [
        format!(
            "UNDECLARED=\"{}\"\n",
            world.old.join("media/objects").display()
        ),
        format!("MEDIA=\"{}\"\n", world.old.join("media/other").display()),
        format!("MEDIA=\"{}\"\n", world.old.join("media/objects").display()),
    ] {
        let mut changed = original.clone();
        changed.extend_from_slice(extra.as_bytes());
        std::fs::write(&environment, changed).unwrap();
        let err = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .unwrap_err();
        assert!(
            err.message.contains("saved applied process environment"),
            "{}",
            err.message
        );
    }
    std::fs::write(&environment, &original).unwrap();
    let prepared = world.prepare();
    let reference = World::reference(&prepared);
    std::fs::rename(&world.old, &world.new).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    let wrong = world.old.with_file_name("wrong");
    std::fs::create_dir(&wrong).unwrap();
    let alias = |target: &Path| {
        std::os::unix::fs::symlink(target, &world.old).unwrap();
        std::os::unix::fs::lchown(&world.old, Some(world.caller.uid), Some(world.caller.gid))
            .unwrap();
    };
    alias(&wrong);
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    std::fs::remove_file(&world.old).unwrap();
    alias(&world.new);
    std::fs::rename(&sub, media.join("retained-original")).unwrap();
    std::fs::create_dir(&sub).unwrap();
    own(&sub);
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    std::fs::remove_dir(&sub).unwrap();
    std::fs::rename(media.join("retained-original"), &sub).unwrap();
    world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    let result = world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(result.state, "committed");
    assert_eq!(std::fs::read(&environment).unwrap(), original);
    let store = crate::deployment_state::DeploymentStore::new(world.database.clone());
    assert_eq!(store.get(&reader).unwrap().unwrap().state, "stopped");

    assert_eq!(
        std::fs::read_to_string(world.old.join("media/objects/fixture")).unwrap(),
        "durable original\n"
    );
    let after=world.database.read(|c|c.query_row("SELECT state,spec_json::text FROM deployments WHERE deployment_id='d-external-reads'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).map_err(DatabaseError::from)).unwrap();
    assert_eq!(after.0, "stopped");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&after.1).unwrap(),
        serde_json::from_str::<serde_json::Value>(&saved).unwrap()
    );
}
