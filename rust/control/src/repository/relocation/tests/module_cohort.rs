//! Public cohort lifecycle failures complement the two real source topologies
//! in submodules.rs. Fixtures use private Git and PostgreSQL, never live sources.
use super::*;

struct Group {
    world: World,
    module: PathBuf,
    old: PathBuf,
    new: PathBuf,
    request: api::Prepare,
}

#[test]
#[ignore = "root native Git/PostgreSQL; existing realistic 50,491-artifact fixture with unchanged database budgets"]
fn real_module_cohort_prepares_and_commits_beside_the_existing_large_storage_inventory() {
    let group = Group::new();
    super::storage_inventory::populate(&group.world);
    let started = Instant::now();
    let prepared = group.prepare();
    let prepare_ms = started.elapsed().as_millis();
    group.move_all();
    let started = Instant::now();
    let committed = group
        .world
        .registry
        .relocate_commit(Group::reference(&prepared), &group.world.caller)
        .unwrap();
    let commit_ms = started.elapsed().as_millis();
    assert_eq!(committed.state, "committed");
    eprintln!(
        "closed-module large-inventory prepare_ms={prepare_ms},commit_ms={commit_ms}; existing statement and lock budgets unchanged"
    );
    assert!(
        prepare_ms < 10_000 && commit_ms < 10_000,
        "the small native cohort stays inside the existing database-operation envelope"
    );
}

#[test]
#[ignore = "root native Git/PostgreSQL; cross-device profile stays refused before copy custody"]
fn real_module_cohort_never_acquires_cross_device_retirement_or_copy_custody() {
    let mut group = Group::new();
    let destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(destination.path());
    assert_ne!(
        destination.path().metadata().unwrap().dev(),
        group.world.old.metadata().unwrap().dev()
    );
    group.world.database.transaction(|connection|{connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','cohort-copy-target','source','Copy target',$1)",[destination.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    group.request.new_path = destination
        .path()
        .join("owner-target")
        .to_string_lossy()
        .into_owned();
    let error = group
        .world
        .registry
        .relocate_prepare(group.request.clone(), &group.world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("physical full-owner same-device rename")
    );
    assert!(
        !Path::new(&group.request.new_path).exists()
            && group.world.old.exists()
            && group.old.exists()
    );
    assert!(
        std::fs::read_dir(destination.path())
            .unwrap()
            .next()
            .is_none()
    );
    group
        .world
        .database
        .read(|connection| {
            let count: i64 =
                connection.query_row("SELECT count(*) FROM repository_relocations", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(count, 0);
            Ok(())
        })
        .unwrap();
}

pub(super) fn refresh_project(world: &World) {
    let projects =
        crate::project::ProjectService::new(world.database.clone(), world.registry.clone());
    let job = projects
        .refresh(
            devcoordinator2_api::project::Refresh {
                project_id: "p-relocation".into(),
                include_remote: false,
                idempotency_key: "cohort-post-move-refresh".into(),
            },
            &world.caller,
        )
        .unwrap();
    for _ in 0..128 {
        let mut budget =
            crate::maintenance::Budget::new(Duration::from_secs(10), 1000, 8 * 1024 * 1024);
        projects.refresh_step(&mut budget);
        let current = projects
            .job(
                devcoordinator2_api::project::JobReference {
                    project_id: "p-relocation".into(),
                    job_id: job.job_id.clone(),
                },
                &world.caller,
            )
            .unwrap();
        if matches!(current.state.as_str(), "succeeded" | "partial" | "failed") {
            if current.state != "succeeded" {
                world.database.read(|c|{
                    let rows=c.prepare("SELECT repository_id,refresh_state,error FROM project_sources WHERE project_id='p-relocation' ORDER BY repository_id")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
                    eprintln!("fixture refresh diagnostics: {rows:?}");Ok(())
                }).unwrap();
            }
            assert_eq!(current.state, "succeeded", "{:?}", current.error);
            return;
        }
    }
    panic!("bounded real post-move project inventory did not finish");
}
impl Group {
    fn new() -> Self {
        let world = World::new();
        let module = super::submodules::modules(&world, 1).remove(0);
        let old = world.old.with_file_name("external-working-tree");
        let new = world.old.with_file_name("moved-external-working-tree");
        git(
            &module,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "external",
                old.to_str().unwrap(),
            ],
        );
        write_owned(old.join("payload.txt"), "dirty external data\n");
        write_owned(old.join("unpublished"), "local-only preserved bytes\n");
        let mut request = world.request.clone();
        request.module_member_moves = Some(vec![api::ModuleMemberMove {
            old_path: old.to_string_lossy().into_owned(),
            new_path: new.to_string_lossy().into_owned(),
        }]);
        Self {
            world,
            module,
            old,
            new,
            request,
        }
    }
    fn prepare(&self) -> api::Receipt {
        self.world
            .registry
            .relocate_prepare(self.request.clone(), &self.world.caller)
            .unwrap()
    }
    fn move_all(&self) {
        std::fs::rename(&self.old, &self.new).unwrap();
        std::fs::rename(&self.world.old, &self.world.new).unwrap();
        git(&self.world.new, &["worktree", "repair"]);
        git(
            &self.world.new.join("deps/module-0"),
            &["worktree", "repair", self.new.to_str().unwrap()],
        );
    }
    fn reference(receipt: &api::Receipt) -> api::Reference {
        World::reference(receipt)
    }
}

#[test]
#[ignore = "root native Git/PostgreSQL; announces a separate native process observation window"]
fn real_module_cohort_refuses_a_late_process_after_both_long_fingerprints() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for committing in [false, true] {
        let mut group = Group::new();
        let prepared = if committing {
            let receipt = group.prepare();
            group.move_all();
            group
                .world
                .registry
                .relocate_verify(Group::reference(&receipt), &group.world.caller)
                .unwrap();
            Some(receipt)
        } else {
            None
        };
        let path = if committing {
            group.new.clone()
        } else {
            group.old.clone()
        };
        let checks = AtomicUsize::new(0);
        let child = Arc::new(std::sync::Mutex::new(None::<std::process::Child>));
        let observed = child.clone();
        let owner = group.world.caller.clone();
        group.world.registry.additional_archive_blockers =
            Arc::new(move |_: &str, current: &Path| {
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
                    *observed.lock().unwrap() = Some(process);
                }
                Ok(None)
            });
        let error = if let Some(receipt) = &prepared {
            group
                .world
                .registry
                .relocate_commit(Group::reference(receipt), &group.world.caller)
                .unwrap_err()
        } else {
            group
                .world
                .registry
                .relocate_prepare(group.request.clone(), &group.world.caller)
                .unwrap_err()
        };
        let mut process = child
            .lock()
            .unwrap()
            .take()
            .expect("late external working-tree consumer must have appeared after hashing");
        process.kill().unwrap();
        process.wait().unwrap();
        assert!(
            error.message.contains("active_process"),
            "{}",
            error.message
        );
        group.world.registry.additional_archive_blockers = Arc::new(NoAdditionalArchiveBlockers);
        if let Some(receipt) = &prepared {
            assert_eq!(
                group
                    .world
                    .registry
                    .relocate_commit(Group::reference(receipt), &group.world.caller)
                    .unwrap()
                    .state,
                "committed"
            );
        } else {
            let receipt = group.prepare();
            group
                .world
                .registry
                .relocate_cancel(Group::reference(&receipt), &group.world.caller)
                .unwrap();
        }
    }
}

#[test]
#[ignore = "root native Git/PostgreSQL; real artifact adoption and relocation projections"]
fn real_module_cohort_preserves_attached_output_accounting_and_refuses_replaced_artifacts() {
    for replaced in [false, true] {
        let mut group = Group::new();
        let output = group.old.join("build-output");
        std::fs::create_dir(&output).unwrap();
        own(&output);
        write_owned(output.join("valuable"), "retained compiled output\n");
        let association =
            super::copied::attach_artifact(&mut group.world, &output, "module-output");
        group.request.expected_checkout_revision = group.world.request.expected_checkout_revision;
        if replaced {
            let retained = group.old.with_file_name("original-valuable-output");
            std::fs::rename(&output, &retained).unwrap();
            std::fs::create_dir(&output).unwrap();
            own(&output);
            write_owned(output.join("replacement"), "unrelated replacement\n");
            let error = group
                .world
                .registry
                .relocate_prepare(group.request.clone(), &group.world.caller)
                .unwrap_err();
            assert!(
                error
                    .message
                    .contains("artifact native identity was replaced")
            );
            assert_eq!(
                std::fs::read(retained.join("valuable")).unwrap(),
                b"retained compiled output\n"
            );
            assert!(output.join("replacement").is_file());
            continue;
        }
        let native = std::fs::metadata(&output).unwrap();
        let prepared = group.prepare();
        group.move_all();
        group
            .world
            .registry
            .relocate_commit(Group::reference(&prepared), &group.world.caller)
            .unwrap();
        let projects = crate::project::ProjectService::new(
            group.world.database.clone(),
            group.world.registry.clone(),
        );
        let current = projects
            .artifact_associations(
                devcoordinator2_api::project::artifacts::List {
                    project_id: "p-relocation".into(),
                    worktree_id: group.world.registered.worktree_id.clone(),
                    cursor: None,
                    limit: 20,
                },
                &group.world.caller,
            )
            .unwrap();
        let active = current
            .associations
            .iter()
            .find(|entry| entry.association_id == association.association_id)
            .unwrap();
        assert!(active.active && active.identity_valid);
        assert_eq!(active.ownership, association.ownership);
        assert_eq!(active.artifact_id, association.artifact_id);
        group.world.database.read(|connection|{
            let (raw,key):(String,String)=connection.query_row("SELECT record_json::text,projection_resource_key FROM storage_artifacts WHERE artifact_id='module-output'",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
            let record:crate::storage::model::Record=serde_json::from_str(&raw).unwrap();
            let crate::storage::model::Locator::Directory{path,device,inode,..}=record.locator else{panic!("real output directory required")};
            assert_eq!(path,group.new.join("build-output"));assert_eq!((device,inode),(native.dev(),native.ino()));assert_eq!(key,format!("fs:{}:{}",native.dev(),native.ino()));
            assert_eq!(record.artifact.accounting_id,crate::storage::hash(b"module-output"));
            assert!(record.private_aliases.contains(&group.world.old.with_file_name("historical-module-output")),"external aliases remain outside the exact move remap");
            Ok(())
        }).unwrap();
        assert_eq!(
            std::fs::read(group.new.join("build-output/valuable")).unwrap(),
            b"retained compiled output\n"
        );
    }
}

#[test]
#[ignore = "root native Git/PostgreSQL; interrupted physical rename replay and exact rollback"]
fn real_module_cohort_partial_return_requires_every_backlink_then_cancels_and_retries() {
    let mut group = Group::new();
    let prepared = group.prepare();
    let ids = prepared.module_members.clone();
    let before = std::fs::metadata(&group.old).unwrap();
    std::fs::rename(&group.old, &group.new).unwrap();
    git(
        &group.module,
        &["worktree", "repair", group.new.to_str().unwrap()],
    );
    let replay = group
        .world
        .registry
        .relocate_prepare(group.request.clone(), &group.world.caller)
        .unwrap();
    assert_eq!(replay, prepared);
    let reconnected = Registry::new(
        Database::connect_existing(group.world.database.persistence().config()).unwrap(),
    );
    assert_eq!(
        reconnected
            .relocate_prepare(group.request.clone(), &group.world.caller)
            .unwrap(),
        prepared,
        "the exact group plan and identities survive a new authority connection"
    );
    assert!(
        group
            .world
            .registry
            .relocate_verify(Group::reference(&prepared), &group.world.caller)
            .is_err()
    );
    assert!(
        group
            .world
            .registry
            .relocate_cancel(Group::reference(&prepared), &group.world.caller)
            .is_err()
    );
    std::fs::rename(&group.new, &group.old).unwrap();
    assert!(
        group
            .world
            .registry
            .relocate_cancel(Group::reference(&prepared), &group.world.caller)
            .is_err(),
        "owner is already at its original path but the member backlink is still moved"
    );
    git(
        &group.module,
        &["worktree", "repair", group.old.to_str().unwrap()],
    );
    let cancelled = group
        .world
        .registry
        .relocate_cancel(Group::reference(&prepared), &group.world.caller)
        .unwrap();
    assert_eq!(cancelled.state, "cancelled");
    let after = std::fs::metadata(&group.old).unwrap();
    assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
    assert_eq!(
        std::fs::read(group.old.join("unpublished")).unwrap(),
        b"local-only preserved bytes\n"
    );
    group.request.idempotency_key = "retry-closed-group".into();
    group.request.expected_checkout_revision = cancelled.checkout_revision;
    let next = group.prepare();
    assert_eq!(next.module_members, ids);
    group.move_all();
    let committed = group
        .world
        .registry
        .relocate_commit(Group::reference(&next), &group.world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert_eq!(
        group
            .world
            .registry
            .relocate_commit(Group::reference(&next), &group.world.caller)
            .unwrap(),
        committed
    );
    assert!(
        group
            .world
            .registry
            .relocate_cancel(Group::reference(&next), &group.world.caller)
            .is_err()
    );
}

#[test]
#[ignore = "root native Git/PostgreSQL; exact cohort graph and destination admission"]
fn real_module_cohort_prepare_refuses_incomplete_foreign_locked_and_overlapping_groups() {
    for case in [
        "omitted",
        "unknown",
        "duplicate",
        "outside-project",
        "existing-target",
        "locked",
        "foreign-nested",
    ] {
        let mut group = Group::new();
        match case {
            "omitted" => group.request.module_member_moves = Some(vec![]),
            "unknown" => {
                group.request.module_member_moves.as_mut().unwrap()[0].old_path = group
                    .old
                    .with_file_name("unknown")
                    .to_string_lossy()
                    .into_owned()
            }
            "duplicate" => {
                let entry = group.request.module_member_moves.as_ref().unwrap()[0].clone();
                group
                    .request
                    .module_member_moves
                    .as_mut()
                    .unwrap()
                    .push(entry);
            }
            "outside-project" => {
                group.request.module_member_moves.as_mut().unwrap()[0].new_path =
                    "/tmp/module-outside-project-must-never-be-created".into()
            }
            "existing-target" => std::fs::create_dir(&group.new).unwrap(),
            "locked" => {
                git(
                    &group.module,
                    &["worktree", "lock", group.old.to_str().unwrap()],
                );
            }
            "foreign-nested" => {
                let nested = group.world.old.join("independent");
                std::fs::create_dir(&nested).unwrap();
                own(&nested);
                git(&nested, &["init", "-q", "-b", "main"]);
                git(&nested, &["commit", "--allow-empty", "-qm", "foreign"]);
                group
                    .world
                    .registry
                    .register(&nested, group.world.caller.uid, group.world.caller.gid)
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let error = group
            .world
            .registry
            .relocate_prepare(group.request.clone(), &group.world.caller)
            .unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::ConfigurationConflict,
            "{case}: {}",
            error.message
        );
        assert!(group.old.is_dir() && group.world.old.is_dir() && !group.world.new.exists());
        group
            .world
            .database
            .read(|connection| {
                let pending: i64 = connection.query_row(
                    "SELECT count(*) FROM repository_relocations",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(pending, 0);
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "root native Git/PostgreSQL; post-verification content, identity and ownership fencing"]
fn real_module_cohort_commit_rechecks_payload_index_mode_acl_native_and_project_metadata() {
    for case in [
        "payload",
        "index",
        "mode",
        "xattr",
        "named-acl",
        "root-replacement",
        "pointer",
        "project-owner",
        "lease",
        "new-nested",
    ] {
        let mut group = Group::new();
        if case == "lease" {
            let output = group.old.join("leased-output");
            std::fs::create_dir(&output).unwrap();
            own(&output);
            write_owned(output.join("valuable"), "leased preserved bytes\n");
            super::copied::attach_artifact(&mut group.world, &output, "module-late-lease");
            group.request.expected_checkout_revision =
                group.world.request.expected_checkout_revision;
        }
        let prepared = group.prepare();
        group.move_all();
        group
            .world
            .registry
            .relocate_verify(Group::reference(&prepared), &group.world.caller)
            .unwrap();
        match case {
            "payload" => write_owned(
                group.new.join("unpublished"),
                "changed after verification\n",
            ),
            "index" => {
                git(&group.new, &["add", "payload.txt"]);
            }
            "mode" => {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    group.new.join("payload.txt"),
                    std::fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
            "xattr" => {
                use std::os::unix::ffi::OsStrExt;
                let path =
                    std::ffi::CString::new(group.new.join("payload.txt").as_os_str().as_bytes())
                        .unwrap();
                assert_eq!(
                    unsafe {
                        libc::setxattr(
                            path.as_ptr(),
                            c"user.cohort".as_ptr(),
                            b"late".as_ptr().cast(),
                            4,
                            0,
                        )
                    },
                    0
                );
            }
            "named-acl" => {
                let file = group.new.join("payload.txt");
                let before = std::fs::metadata(&file).unwrap().mode();
                assert!(
                    std::process::Command::new("/usr/bin/setfacl")
                        .args(["-m", "u:65534:---"])
                        .arg(&file)
                        .status()
                        .unwrap()
                        .success()
                );
                assert_eq!(
                    std::fs::metadata(&file).unwrap().mode(),
                    before,
                    "named ACL changed access without changing owner/group/other mode bits"
                );
            }
            "root-replacement" => {
                let displaced = group.new.with_file_name("captured-original");
                std::fs::rename(&group.new, &displaced).unwrap();
                std::fs::create_dir(&group.new).unwrap();
                own(&group.new);
                write_owned(group.new.join("unpublished"), "replacement must remain\n");
            }
            "pointer" => write_owned(
                group.new.join(".git"),
                "gitdir: /unverified-foreign-admin\n",
            ),
            "project-owner" => {
                let id = &prepared
                    .module_members
                    .iter()
                    .find(|m| m.old_path == group.old.to_string_lossy())
                    .unwrap()
                    .worktree_id;
                group.world.database.transaction(|c|{c.execute("UPDATE project_checkouts SET owner='another-owner',record_json=record_json||'{\"owner\":\"another-owner\"}'::jsonb WHERE worktree_id=$1",[id])?;Ok(())}).unwrap();
            }
            "lease" => {
                group.world.database.transaction(|connection|{connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) VALUES('module-live-lease','fixture','{\"artifact_ids\":[\"module-late-lease\"]}',9223372036854775807)",[])?;Ok(())}).unwrap();
            }
            "new-nested" => {
                let nested = group.world.new.join("foreign");
                std::fs::create_dir(&nested).unwrap();
                own(&nested);
                git(&nested, &["init", "-q", "-b", "main"]);
                git(&nested, &["commit", "--allow-empty", "-qm", "lateforeign"]);
                group
                    .world
                    .registry
                    .register(&nested, group.world.caller.uid, group.world.caller.gid)
                    .unwrap_err();
            }
            _ => unreachable!(),
        }
        assert!(
            group
                .world
                .registry
                .relocate_commit(Group::reference(&prepared), &group.world.caller)
                .is_err(),
            "{case}"
        );
        assert!(!group.world.old.exists());
        assert!(group.new.exists());
        group
            .world
            .database
            .read(|c| {
                let state: String = c.query_row(
                    "SELECT state FROM repository_relocations WHERE relocation_id=$1",
                    [&prepared.relocation_id],
                    |r| r.get(0),
                )?;
                assert_eq!(state, "verified");
                Ok(())
            })
            .unwrap();
    }
}
