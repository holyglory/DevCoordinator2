//! Actual two-device acceptance through prepare/verify/commit and recovery.
use super::super::copy_transfer::test_fault;
use super::*;

struct CopyWorld {
    world: World,
    destination: tempfile::TempDir,
}

impl CopyWorld {
    fn new() -> Self {
        let mut world = World::new();
        let destination = tempfile::tempdir_in("/dev/shm").unwrap();
        own(destination.path());
        assert_ne!(
            std::fs::metadata(&world.old).unwrap().dev(),
            std::fs::metadata(destination.path()).unwrap().dev()
        );
        world.new = destination.path().join("copied");
        world.request.new_path = world.new.to_string_lossy().into_owned();
        world.database.transaction(|connection| {
            connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','copy-destination','source','Destination',$1)",[destination.path().to_string_lossy().into_owned()])?;
            Ok(())
        }).unwrap();
        Self { world, destination }
    }

    fn copy(&self) {
        assert!(
            Command::new("/usr/bin/cp")
                .args(["-a", "--"])
                .arg(&self.world.old)
                .arg(&self.world.new)
                .status()
                .unwrap()
                .success()
        );
        git(&self.world.new, &["worktree", "repair"]);
    }

    fn prepared(&self) -> api::Receipt {
        self.world.prepare()
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_preserves_dirty_ignored_links_metadata_and_permanent_ids() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    write_owned(world.old.join("hard-one"), "internal shared data\n");
    std::fs::hard_link(world.old.join("hard-one"), world.old.join("hard-two")).unwrap();
    std::os::unix::fs::symlink("tracked.txt", world.old.join("symbolic")).unwrap();
    std::os::unix::fs::lchown(
        world.old.join("symbolic"),
        Some(world.caller.uid),
        Some(world.caller.gid),
    )
    .unwrap();
    let attribute = std::ffi::CString::new("user.dc2-transfer-fixture").unwrap();
    let path =
        std::ffi::CString::new(world.old.join("tracked.txt").as_os_str().as_bytes()).unwrap();
    let value = b"preserved metadata";
    assert_eq!(
        unsafe {
            libc::setxattr(
                path.as_ptr(),
                attribute.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        },
        0
    );
    assert!(
        Command::new("/usr/bin/setfacl")
            .args(["-m", "u:65534:r--"])
            .arg(world.old.join("tracked.txt"))
            .status()
            .unwrap()
            .success()
    );
    let original = native_identity(
        &resolve_worktree(&world.old, Some((world.caller.uid, world.caller.gid))).unwrap(),
    )
    .unwrap();
    let prepared = fixture.prepared();
    assert_eq!(prepared.method, "verified_copy");
    assert!(world.old.join("tracked.txt").exists());
    assert!(!world.new.exists());
    fixture.copy();
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(
        world.old.exists(),
        "verify must retain the complete original"
    );
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(!world.old.exists());
    let registration = world
        .registry
        .register(&world.new, world.caller.uid, world.caller.gid)
        .unwrap();
    assert_eq!(
        (registration.repository_id, registration.worktree_id),
        (
            world.registered.repository_id.clone(),
            world.registered.worktree_id.clone()
        )
    );
    let current = native_identity(
        &resolve_worktree(&world.new, Some((world.caller.uid, world.caller.gid))).unwrap(),
    )
    .unwrap();
    assert_ne!(current.worktree_root, original.worktree_root);
    assert_eq!(
        std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
    assert_eq!(
        std::fs::read(world.new.join("ignored/cache.bin")).unwrap(),
        b"ignored data\0\x01"
    );
    assert_eq!(
        std::fs::read_link(world.new.join("symbolic")).unwrap(),
        Path::new("tracked.txt")
    );
    let one = std::fs::metadata(world.new.join("hard-one")).unwrap();
    let two = std::fs::metadata(world.new.join("hard-two")).unwrap();
    assert_eq!(
        (one.dev(), one.ino(), one.nlink()),
        (two.dev(), two.ino(), 2)
    );
    assert!(fixture.destination.path().exists());
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    for parent in [world.old.parent().unwrap(), world.new.parent().unwrap()] {
        assert!(
            !std::fs::read_dir(parent).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".dc2-relocation-")),
            "terminal staging metadata must be retired"
        );
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_can_cancel_before_copying_and_retires_only_its_evidence() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
    for error in [
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .unwrap_err(),
        world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err(),
    ] {
        assert!(error.message.contains("cancelled"));
    }
    world
        .registry
        .relocate_cancel(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(world.old.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
    assert!(!world.new.exists());
    assert!(
        !std::fs::read_dir(world.old.parent().unwrap())
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".dc2-relocation-"))
    );
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_recovers_after_target_custody_and_partial_original_retirement() {
    for after_unlink in [false, true] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        let prepared = fixture.prepared();
        fixture.copy();
        if after_unlink {
            test_fault::unlinks(&world.registry, &prepared, 1);
        } else {
            test_fault::phase(&world.registry, &prepared, "TargetHeld");
        }
        let error = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(error.message.contains("injected copy interruption"));
        if after_unlink {
            let (original, target) = test_fault::paths(&world.registry, &prepared);
            assert!(original.join("tracked.txt").exists());
            assert!(target.join("tracked.txt").exists());
        } else {
            assert!(world.old.join("tracked.txt").exists());
        }
        let committed = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap();
        assert_eq!(committed.state, "committed");
        assert!(!world.old.exists());
        assert_eq!(
            std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
            "valuable dirty work\n"
        );
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_rehashes_a_protected_target_before_resuming_any_source_unlink() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    test_fault::unlinks(&world.registry, &prepared, 1);
    let injected = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        injected.message.contains("injected"),
        "{}",
        injected.message
    );
    let (original, target) = test_fault::paths(&world.registry, &prepared);
    write_owned(target.join("tracked.txt"), "changed surviving copy\n");
    let error = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(error.message.contains("surviving copy changed"));
    assert_eq!(
        std::fs::read_to_string(original.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
    assert!(
        !world.new.exists(),
        "unverified protected data must not be published"
    );
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_refuses_changed_content_replacement_and_reused_old_path() {
    for mutation in ["content", "replacement", "old"] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        let prepared = fixture.prepared();
        fixture.copy();
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .unwrap();
        if mutation == "content" {
            write_owned(world.new.join("tracked.txt"), "changed copy\n");
        } else if mutation == "replacement" {
            let replaced = fixture.destination.path().join("replaced");
            std::fs::rename(&world.new, &replaced).unwrap();
            fixture.copy();
        } else {
            test_fault::phase(&world.registry, &prepared, "SourceRemoved");
            assert!(
                world
                    .registry
                    .relocate_commit(World::reference(&prepared), &world.caller)
                    .unwrap_err()
                    .message
                    .contains("injected")
            );
            std::fs::create_dir(&world.old).unwrap();
            own(&world.old);
            write_owned(
                world.old.join("replacement.txt"),
                "new unrelated directory\n",
            );
        }
        assert!(
            world
                .registry
                .relocate_commit(World::reference(&prepared), &world.caller)
                .is_err()
        );
        if mutation == "old" {
            assert_eq!(
                std::fs::read_to_string(world.old.join("replacement.txt")).unwrap(),
                "new unrelated directory\n"
            );
        } else {
            assert_eq!(
                std::fs::read_to_string(world.old.join("tracked.txt")).unwrap(),
                "valuable dirty work\n"
            );
        }
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_refuses_external_hardlinks_before_accepting_a_plan() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let outside = world.old.with_file_name("external-alias");
    std::fs::hard_link(world.old.join("tracked.txt"), &outside).unwrap();
    let error = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(error.message.contains("external hardlink"));
    assert!(world.old.join("tracked.txt").exists() && outside.exists() && !world.new.exists());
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
fn real_copy_linked_move_preserves_primary_and_restores_private_git_metadata() {
    let mut fixture = CopyWorld::new();
    let primary = fixture.world.old.clone();
    let primary_id = fixture.world.registered.worktree_id.clone();
    let linked_path = primary.with_file_name("linked");
    let linked = fixture.world.add_linked(&linked_path);
    fixture.world.request.worktree_id = linked.worktree_id.clone();
    fixture.world.request.old_path = linked_path.to_string_lossy().into_owned();
    fixture.world.old = linked_path;
    fixture.world.registered = linked.clone();
    write_owned(
        fixture.world.old.join("tracked.txt"),
        "linked valuable dirty work\n",
    );
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    git(
        &primary,
        &["worktree", "repair", world.new.to_str().unwrap()],
    );
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(!world.old.exists());
    assert_eq!(
        world.observe(&world.new).unwrap(),
        (linked.repository_id, linked.worktree_id)
    );
    assert_eq!(
        world.observe(&primary).unwrap(),
        (world.registered.repository_id.clone(), primary_id)
    );
    assert_eq!(
        std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
        "linked valuable dirty work\n"
    );
    assert_eq!(
        std::fs::read_to_string(primary.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
}

struct FixtureProcess(std::process::Child);
impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ready(process: &mut FixtureProcess, marker: &Path) {
    for _ in 0..200 {
        if marker.exists() {
            return;
        }
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "isolated alias helper exited before ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("isolated alias helper did not become ready");
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_detects_an_open_writer_through_a_deleted_hardlink_name() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    let alias = fixture.destination.path().join("deleted-alias");
    let marker = fixture.destination.path().join("alias-ready");
    std::fs::hard_link(world.new.join("tracked.txt"), &alias).unwrap();
    let mut process = FixtureProcess(
        Command::new("/usr/bin/setpriv")
            .args([
                format!("--reuid={}", world.caller.uid),
                format!("--regid={}", world.caller.gid),
            ])
            .args([
                "--init-groups",
                "--reset-env",
                "--",
                "/bin/bash",
                "-c",
                "exec 3<> \"$1\"; rm -- \"$1\"; : > \"$2\"; exec /usr/bin/sleep 60",
                "copy-alias",
            ])
            .arg(&alias)
            .arg(&marker)
            .current_dir(fixture.destination.path())
            .spawn()
            .unwrap(),
    );
    ready(&mut process, &marker);
    assert!(!alias.exists());
    let error = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("open process handle or filesystem alias"),
        "{}",
        error.message
    );
    let (original, target) = test_fault::paths(&world.registry, &prepared);
    assert!(original.join("tracked.txt").exists() && target.join("tracked.txt").exists());
    drop(process);
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(!world.old.exists());
}

#[test]
#[ignore = "requires root driver, private mount namespace and explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_detects_a_bind_alias_in_another_live_mount_namespace() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    let alias = fixture.destination.path().join("mounted-alias");
    let marker = fixture.destination.path().join("mount-ready");
    std::fs::create_dir(&alias).unwrap();
    let mut process=FixtureProcess(Command::new("/usr/bin/unshare")
        .args(["--mount","--","/bin/bash","-c","mount --make-rprivate /; mount --bind \"$1\" \"$2\"; : > \"$3\"; exec /usr/bin/sleep 60","copy-mount"])
        .arg(&world.new).arg(&alias).arg(&marker).current_dir(fixture.destination.path()).spawn().unwrap());
    ready(&mut process, &marker);
    let error = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("mounted alias bypasses private copy custody"),
        "{}",
        error.message
    );
    let (original, target) = test_fault::paths(&world.registry, &prepared);
    assert!(original.join("tracked.txt").exists() && target.join("tracked.txt").exists());
    drop(process);
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(!world.old.exists());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_cancel_and_verify_cannot_race_a_locked_transfer() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    let reference = World::reference(&prepared);
    let (_stored, guard) =
        super::super::copy_transfer::acquire(&world.registry, &reference, &world.caller).unwrap();
    for error in [
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .unwrap_err(),
        world
            .registry
            .relocate_commit(reference.clone(), &world.caller)
            .unwrap_err(),
        world
            .registry
            .relocate_cancel(reference.clone(), &world.caller)
            .unwrap_err(),
    ] {
        assert!(
            error
                .message
                .contains("another exact copy commit or recovery")
        );
    }
    assert!(world.old.join("tracked.txt").exists() && world.new.join("tracked.txt").exists());
    drop(guard);
    world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert!(!world.old.exists());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_native_action_and_journal_gaps_are_idempotently_recovered() {
    for action in [
        "target_renamed",
        "source_renamed",
        "source_removed",
        "target_published",
    ] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        let prepared = fixture.prepared();
        fixture.copy();
        test_fault::phase(&world.registry, &prepared, &format!("action:{action}"));
        let error = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(
            error.message.contains("injected copy interruption"),
            "{action}: {}",
            error.message
        );
        let committed = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap();
        assert_eq!(committed.state, "committed");
        assert!(!world.old.exists());
        assert_eq!(
            std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
            "valuable dirty work\n"
        );
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_rejects_metadata_acl_or_attribute_drift_without_retiring_original() {
    for change in ["mode", "mtime", "acl", "attribute"] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        let prepared = fixture.prepared();
        fixture.copy();
        let path = world.new.join("tracked.txt");
        match change {
            "mode" => {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            "mtime" => {
                std::fs::File::open(&path)
                    .unwrap()
                    .set_modified(
                        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(123),
                    )
                    .unwrap();
            }
            "acl" => {
                assert!(
                    Command::new("/usr/bin/setfacl")
                        .args(["-m", "u:65534:r--"])
                        .arg(&path)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            _ => {
                let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                let name = c"user.changed";
                assert_eq!(
                    unsafe {
                        libc::setxattr(
                            path.as_ptr(),
                            name.as_ptr(),
                            b"changed".as_ptr().cast(),
                            7,
                            0,
                        )
                    },
                    0
                );
            }
        }
        let error = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(
            error
                .message
                .contains("permissions, ACLs, attributes, timestamps or hardlinks"),
            "{change}: {}",
            error.message
        );
        assert_eq!(
            std::fs::read_to_string(world.old.join("tracked.txt")).unwrap(),
            "valuable dirty work\n"
        );
        assert!(world.new.exists());
    }
}
