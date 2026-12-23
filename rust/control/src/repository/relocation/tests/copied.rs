//! Actual two-device acceptance through prepare/verify/commit and recovery.
use super::super::copy_transfer::test_fault;
use super::*;

const PHASE_INTERRUPTION: &str = "injected copy interruption after durable phase";
#[cfg(target_os = "linux")]
const UNLINK_INTERRUPTION: &str = "injected copy interruption after synchronized unlink";
const ACTION_INTERRUPTION: &str = "injected copy interruption after synchronized native action";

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

    // A real refusal before the selected fault is a different failure. Report
    // it at the call site and never use it as evidence of interrupted recovery.
    #[track_caller]
    fn expect_interruption(&self, prepared: &api::Receipt, stage: &str, expected: &str) {
        let error = self
            .world
            .registry
            .relocate_commit(World::reference(prepared), &self.world.caller)
            .unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (
                devcoordinator2_api::ErrorCode::ConfigurationConflict,
                expected
            ),
            "copy interruption at {stage}"
        );
    }
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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
            fixture.expect_interruption(&prepared, "first unlink", UNLINK_INTERRUPTION);
        } else {
            test_fault::phase(&world.registry, &prepared, "TargetHeld");
            fixture.expect_interruption(&prepared, "TargetHeld", PHASE_INTERRUPTION);
        }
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

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_rehashes_a_protected_target_before_resuming_any_source_unlink() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    test_fault::unlinks(&world.registry, &prepared, 1);
    fixture.expect_interruption(&prepared, "first unlink", UNLINK_INTERRUPTION);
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
    for mutation in [
        "content",
        "replacement",
        "file_identity",
        "index_identity",
        "old",
    ] {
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
        } else if matches!(mutation, "file_identity" | "index_identity") {
            let path = if mutation == "file_identity" {
                world.new.join("tracked.txt")
            } else {
                world.new.join(".git/index")
            };
            let parent = path.parent().unwrap();
            let modified = std::fs::metadata(parent).unwrap().modified().unwrap();
            let displaced = fixture.destination.path().join("verified-entry-original");
            std::fs::rename(&path, &displaced).unwrap();
            assert!(
                Command::new("/usr/bin/cp")
                    .args(["-a", "--"])
                    .arg(&displaced)
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            std::fs::File::open(parent)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        } else {
            test_fault::phase(&world.registry, &prepared, "SourceRemoved");
            fixture.expect_interruption(&prepared, "SourceRemoved", PHASE_INTERRUPTION);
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
    std::fs::remove_file(&outside).unwrap();
    let scratch = world.old.join(".devcoordinator/test/current/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let fifo = scratch.join("clr-debug-pipe-123-456-in");
    let encoded = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(encoded.as_ptr(), 0o700) }, 0);
    let error = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("socket, FIFO, device or unsupported file kind")
    );
    assert!(fifo.exists() && !world.new.exists());
    std::fs::remove_file(&fifo).unwrap();
    let socket = scratch.join("dotnet-diagnostic-123-456-so");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    drop(listener);
    let error = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("socket, FIFO, device or unsupported file kind")
    );
    assert!(socket.exists() && !world.new.exists());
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
        fixture.expect_interruption(&prepared, action, ACTION_INTERRUPTION);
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

#[cfg(target_os = "linux")]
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
                // A private test root can already produce 0600 under umask 077.
                let before = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                let changed = before ^ 0o200;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(changed)).unwrap();
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    changed
                );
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

fn evidence_directories(world: &World) -> Vec<PathBuf> {
    std::fs::read_dir(world.old.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".dc2-relocation-")
        })
        .collect()
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_primary_preserves_an_external_linked_sibling_and_legacy_source_binding() {
    let fixture = CopyWorld::new();
    let world = &fixture.world;
    let sibling = world.old.with_file_name("external-linked");
    let linked = world.add_linked(&sibling);
    write_owned(sibling.join("tracked.txt"), "sibling valuable dirty work\n");
    // Only the destination is declared. The exact current project/native source
    // binding authorizes leaving legacy storage without widening project roots.
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM project_roots WHERE project_id='p-relocation' AND root_id='root'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let unowned = world.old.with_file_name("unowned");
    std::fs::create_dir(&unowned).unwrap();
    own(&unowned);
    git(&unowned, &["init", "-q", "-b", "main"]);
    write_owned(unowned.join("valuable.txt"), "unowned source\n");
    let mut invalid = world.request.clone();
    invalid.old_path = unowned.to_string_lossy().into_owned();
    assert!(
        world
            .registry
            .relocate_prepare(invalid, &world.caller)
            .unwrap_err()
            .message
            .contains("project checkout, physical repository and source path do not match")
    );
    assert!(unowned.join("valuable.txt").exists() && evidence_directories(world).is_empty());
    let original = native_identity(
        &resolve_worktree(&sibling, Some((world.caller.uid, world.caller.gid))).unwrap(),
    )
    .unwrap();
    let prepared = fixture.prepared();
    fixture.copy();
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    assert!(world.old.exists());
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    let current = resolve_worktree(&sibling, Some((world.caller.uid, world.caller.gid))).unwrap();
    assert_eq!(current.repository_root, world.new);
    assert_eq!(
        native_identity(&current).unwrap().worktree_root,
        original.worktree_root
    );
    assert_eq!(
        world.observe(&sibling).unwrap(),
        (linked.repository_id, linked.worktree_id)
    );
    assert_eq!(
        world.observe(&world.new).unwrap(),
        (
            world.registered.repository_id.clone(),
            world.registered.worktree_id.clone()
        )
    );
    assert_eq!(
        std::fs::read_to_string(sibling.join("tracked.txt")).unwrap(),
        "sibling valuable dirty work\n"
    );
    assert_eq!(
        std::fs::read_to_string(world.new.join("tracked.txt")).unwrap(),
        "valuable dirty work\n"
    );
    assert!(!world.old.exists());
    assert!(evidence_directories(world).is_empty());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_preserves_shared_and_private_git_lock_fences_without_orphan_evidence() {
    for linked in [false, true] {
        let mut fixture = CopyWorld::new();
        let lock = if linked {
            let old = fixture.world.old.with_file_name("linked");
            let registered = fixture.world.add_linked(&old);
            fixture.world.request.worktree_id = registered.worktree_id;
            fixture.world.request.old_path = old.to_string_lossy().into_owned();
            fixture.world.old = old;
            let info = resolve_worktree(
                &fixture.world.old,
                Some((fixture.world.caller.uid, fixture.world.caller.gid)),
            )
            .unwrap();
            let native = native_identity(&info).unwrap();
            info.repository_root
                .join(".git")
                .join(native.git_relative)
                .join("index.lock")
        } else {
            fixture.world.old.join(".git/index.lock")
        };
        write_owned(&lock, "unresolved Git lock\n");
        let error = fixture
            .world
            .registry
            .relocate_prepare(fixture.world.request.clone(), &fixture.world.caller)
            .unwrap_err();
        assert!(error.message.contains("Git lock"), "{}", error.message);
        assert!(evidence_directories(&fixture.world).is_empty());
        assert!(lock.exists() && fixture.world.old.exists() && !fixture.world.new.exists());
        std::fs::remove_file(lock).unwrap();
        write_owned(
            fixture.world.old.join("ordinary.lock"),
            "source data, not Git metadata\n",
        );
        let sibling_lock = if linked {
            let info = resolve_worktree(
                &fixture.world.old,
                Some((fixture.world.caller.uid, fixture.world.caller.gid)),
            )
            .unwrap();
            let lock = info.repository_root.join(".git/index.lock");
            write_owned(&lock, "unrelated primary checkout lock\n");
            Some(lock)
        } else {
            None
        };
        let prepared = fixture.prepared();
        fixture
            .world
            .registry
            .relocate_cancel(World::reference(&prepared), &fixture.world.caller)
            .unwrap();
        if let Some(lock) = sibling_lock {
            assert!(lock.exists());
            std::fs::remove_file(lock).unwrap();
        }
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_rejected_prepare_and_idempotent_winner_retire_only_unused_evidence() {
    for fault in [
        test_fault::PrepareFault::Revision,
        test_fault::PrepareFault::Winner,
        test_fault::PrepareFault::Ambiguous,
    ] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        test_fault::prepare(&world.old, fault);
        let result = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        if matches!(fault, test_fault::PrepareFault::Revision) {
            assert!(result.unwrap_err().message.contains("checkout changed"));
            assert!(evidence_directories(world).is_empty());
            world
                .database
                .read(|connection| {
                    let count: u32 = connection.query_row(
                        "SELECT count(*) FROM repository_relocations",
                        [],
                        |row| row.get(0),
                    )?;
                    assert_eq!(count, 0);
                    Ok(())
                })
                .unwrap();
        } else {
            let prepared = if matches!(fault, test_fault::PrepareFault::Ambiguous) {
                assert!(result.unwrap_err().message.contains("ambiguous"));
                world
                    .registry
                    .relocate_prepare(world.request.clone(), &world.caller)
                    .unwrap()
            } else {
                result.unwrap()
            };
            let evidence = evidence_directories(world);
            assert_eq!(evidence.len(), 1);
            assert!(
                evidence[0]
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(&prepared.relocation_id)
            );
            world
                .registry
                .relocate_cancel(World::reference(&prepared), &world.caller)
                .unwrap();
            assert!(evidence_directories(world).is_empty());
        }
        assert!(world.old.join("tracked.txt").exists() && !world.new.exists());
    }
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_late_source_use_retires_only_its_unregistered_prepare_evidence() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut fixture = CopyWorld::new();
    let world = &mut fixture.world;
    let checks = AtomicUsize::new(0);
    let child = Arc::new(std::sync::Mutex::new(None::<std::process::Child>));
    let holder = child.clone();
    let path = world.old.clone();
    let owner = world.caller.clone();
    world.registry.additional_archive_blockers = Arc::new(move |_: &str, current: &Path| {
        if current == path && checks.fetch_add(1, Ordering::SeqCst) == 1 {
            *holder.lock().unwrap() = Some(
                Command::new("/usr/bin/setpriv")
                    .args([
                        format!("--reuid={}", owner.uid),
                        format!("--regid={}", owner.gid),
                    ])
                    .args(["--init-groups", "--reset-env", "--", "/usr/bin/sleep", "60"])
                    .current_dir(&path)
                    .spawn()
                    .unwrap(),
            );
        }
        Ok(None)
    });
    let refused = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    let mut process = child.lock().unwrap().take().unwrap();
    process.kill().unwrap();
    process.wait().unwrap();
    assert!(refused.unwrap_err().message.contains("active_process"));
    assert!(evidence_directories(world).is_empty());
    assert!(world.old.join("tracked.txt").exists() && !world.new.exists());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_changed_destination_authority_preserves_complete_original_before_retirement() {
    for (phase, changed_revision) in [
        ("BothHeld", false),
        ("BothHeld", true),
        ("SourceRemoved", false),
    ] {
        let fixture = CopyWorld::new();
        let world = &fixture.world;
        let prepared = fixture.prepared();
        fixture.copy();
        test_fault::phase(&world.registry, &prepared, phase);
        fixture.expect_interruption(&prepared, phase, PHASE_INTERRUPTION);
        world.database.transaction(|connection| {
            if changed_revision {connection.execute("UPDATE project_checkouts SET revision=revision+1,record_json=jsonb_set(record_json,'{revision}',to_jsonb(revision+1)) WHERE project_id='p-relocation' AND worktree_id=$1",[&world.registered.worktree_id])?;}
            else {connection.execute("DELETE FROM project_roots WHERE project_id='p-relocation' AND root_id='copy-destination'",[])?;}
            Ok(())
        }).unwrap();
        let error = world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap_err();
        assert!(
            error.message.contains("destination is outside"),
            "{}",
            error.message
        );
        let (original, target) = test_fault::paths(&world.registry, &prepared);
        if phase == "BothHeld" {
            assert_eq!(
                std::fs::read_to_string(original.join("tracked.txt")).unwrap(),
                "valuable dirty work\n"
            );
            assert!(
                original.join("untracked.txt").exists()
                    && original.join("ignored/cache.bin").exists()
            );
        }
        assert_eq!(
            std::fs::read_to_string(target.join("tracked.txt")).unwrap(),
            "valuable dirty work\n"
        );
        assert!(!world.new.exists());
        world.database.transaction(|connection| {
            if changed_revision {connection.execute("UPDATE project_checkouts SET revision=$1,record_json=jsonb_set(record_json,'{revision}',to_jsonb($1::bigint)) WHERE project_id='p-relocation' AND worktree_id=$2",(prepared.checkout_revision,&world.registered.worktree_id))?;}
            else {connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','copy-destination','source','Destination',$1)",[fixture.destination.path().to_string_lossy().into_owned()])?;}
            Ok(())
        }).unwrap();
        world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap();
        assert!(!world.old.exists());
    }
}

pub(super) fn attach_artifact(
    world: &mut World,
    path: &Path,
    id: &str,
) -> devcoordinator2_api::project::artifacts::Association {
    let metadata = std::fs::metadata(path).unwrap();
    let measured = crate::storage::fs::measure(path).unwrap();
    let record = serde_json::json!({
        "artifact":{"artifact_id":id,"revision":1,"repository_id":world.registered.repository_id,"name":id,"kind":"build_output","effect":"rebuildable","ownership":"recognized","accounting_id":crate::storage::hash(id.as_bytes()),"filesystem_id":format!("fs-{}",metadata.dev()),"allocated_bytes":measured.bytes,"observed_since_ms":0,"safety":"needs_review","reasons":[],"protected":false,"deletable":false,"automatic_eligible":false,"dependencies":[],"aliases":[]},
        "resource_key":format!("fs:{}:{}",metadata.dev(),metadata.ino()),"ancestor_keys":[],
        "locator":{"type":"directory","path":path,"root":world._temporary.path(),"git_root":world.old,"device":metadata.dev(),"inode":metadata.ino()},
        "fingerprint":"fixture","last_activity_signature":"fixture","discovered_effect":"rebuildable","disposal_approved":false,"blockers":[],"recovery_verified":false,
        "private_aliases":[path,world.old.with_file_name(format!("historical-{id}"))]
    });
    serde_json::from_value::<crate::storage::model::Record>(record.clone()).unwrap();
    world.database.transaction(|connection| {connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES($1,$2,'build_output',1,$3,0)",(id,&world.registered.repository_id,record.to_string()))?;Ok(())}).unwrap();
    let projects =
        crate::project::ProjectService::new(world.database.clone(), world.registry.clone());
    let association = projects
        .adopt_artifact(
            devcoordinator2_api::project::artifacts::Adopt {
                project_id: "p-relocation".into(),
                worktree_id: world.registered.worktree_id.clone(),
                artifact_id: id.into(),
                expected_checkout_revision: world.request.expected_checkout_revision as u32,
                expected_artifact_revision: 1,
                expected_revision: 0,
                ownership: "shared".into(),
                idempotency_key: format!("adopt-{id}"),
            },
            &world.caller,
        )
        .unwrap();
    assert!(association.identity_valid && association.active);
    world.request.expected_checkout_revision=world.database.read(|connection| connection.query_row("SELECT revision FROM project_checkouts WHERE project_id='p-relocation' AND worktree_id=$1",[&world.registered.worktree_id],|row| row.get::<_,u64>(0)).map_err(DatabaseError::from)).unwrap();
    association
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_rebinds_attached_artifacts_and_preserves_external_accounting_aliases_and_leases() {
    let mut fixture = CopyWorld::new();
    let internal = fixture.world.old.join("build-output");
    std::fs::create_dir(&internal).unwrap();
    own(&internal);
    write_owned(internal.join("valuable.bin"), "built internal data\n");
    let external = fixture.world.old.with_file_name("external-output");
    std::fs::create_dir(&external).unwrap();
    own(&external);
    write_owned(external.join("valuable.bin"), "external build data\n");
    let internal_association = attach_artifact(&mut fixture.world, &internal, "sa-copy-internal");
    let external_association = attach_artifact(&mut fixture.world, &external, "sa-copy-external");
    let before_internal = std::fs::metadata(&internal).unwrap();
    let before_external = std::fs::metadata(&external).unwrap();
    let world = &fixture.world;
    world.database.transaction(|connection| {connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) VALUES('copy-artifact-lease','fixture','{\"artifact_ids\":[\"sa-copy-internal\"]}',9223372036854775807)",[])?;Ok(())}).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .unwrap_err()
            .message
            .contains("resource lease")
    );
    assert!(internal.join("valuable.bin").exists() && evidence_directories(world).is_empty());
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM storage_leases WHERE lease_id='copy-artifact-lease'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let prepared = fixture.prepared();
    fixture.copy();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    let after_internal = std::fs::metadata(world.new.join("build-output")).unwrap();
    assert_ne!(before_internal.dev(), after_internal.dev());
    let projects =
        crate::project::ProjectService::new(world.database.clone(), world.registry.clone());
    let associations = projects
        .artifact_associations(
            devcoordinator2_api::project::artifacts::List {
                project_id: "p-relocation".into(),
                worktree_id: world.registered.worktree_id.clone(),
                cursor: None,
                limit: 20,
            },
            &world.caller,
        )
        .unwrap();
    assert_eq!(associations.associations.len(), 2);
    for prior in [&internal_association, &external_association] {
        let current = associations
            .associations
            .iter()
            .find(|association| association.association_id == prior.association_id)
            .unwrap();
        assert!(current.identity_valid && current.active);
        assert_eq!(current.ownership, "shared");
        assert_eq!(current.artifact_id, prior.artifact_id);
    }
    world
        .database
        .read(|connection| {
            let records = crate::project::artifacts::active_records(
                connection,
                "p-relocation",
                &world.registered.worktree_id,
            )?;
            assert_eq!(records.len(), 2);
            for record in records {
                assert_eq!(
                    record.artifact.accounting_id,
                    crate::storage::hash(record.artifact.artifact_id.as_bytes())
                );
                let crate::storage::model::Locator::Directory {
                    path,
                    device,
                    inode,
                    root,
                    git_root,
                } = &record.locator
                else {
                    panic!("directory artifact required")
                };
                let expected = if record.artifact.artifact_id == "sa-copy-internal" {
                    assert_eq!(record.artifact.allocated_bytes, None);
                    (after_internal.dev(), after_internal.ino())
                } else {
                    assert!(record.artifact.allocated_bytes.is_some());
                    (before_external.dev(), before_external.ino())
                };
                assert_eq!((*device, *inode), expected);
                assert_eq!(
                    record.resource_key,
                    format!("fs:{}:{}", expected.0, expected.1)
                );
                assert_eq!(
                    record.artifact.filesystem_id,
                    Some(format!("fs-{}", expected.0))
                );
                assert!(path.starts_with(root));
                assert_eq!(git_root.as_ref(), Some(&world.new));
                assert!(
                    record.private_aliases.contains(
                        &world
                            .old
                            .with_file_name(format!("historical-{}", record.artifact.artifact_id))
                    )
                );
                let projection: String = connection.query_row(
                    "SELECT projection_resource_key FROM storage_artifacts WHERE artifact_id=$1",
                    [&record.artifact.artifact_id],
                    |row| row.get(0),
                )?;
                assert_eq!(projection, record.resource_key);
                assert!(
                    !record.artifact.deletable
                        && record
                            .blockers
                            .contains(&"source_relocated_revalidation_required".into())
                );
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(world.new.join("build-output/valuable.bin")).unwrap(),
        "built internal data\n"
    );
    assert_eq!(
        std::fs::read_to_string(external.join("valuable.bin")).unwrap(),
        "external build data\n"
    );
    assert!(!world.old.exists());
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_copy_replaced_attached_artifact_is_preserved_and_never_rebound_from_a_path() {
    let mut fixture = CopyWorld::new();
    let artifact = fixture.world.old.join("build-output");
    std::fs::create_dir(&artifact).unwrap();
    own(&artifact);
    write_owned(artifact.join("valuable"), "original artifact\n");
    let association = attach_artifact(&mut fixture.world, &artifact, "sa-copy-replaced");
    let retired = fixture.world.old.with_file_name("original-artifact");
    std::fs::rename(&artifact, &retired).unwrap();
    std::fs::create_dir(&artifact).unwrap();
    own(&artifact);
    write_owned(
        artifact.join("replacement"),
        "unreviewed replacement data\n",
    );
    let world = &fixture.world;
    let prepared = fixture.prepared();
    fixture.copy();
    let error = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("associated_artifact_identity_changed_before_copy"),
        "{}",
        error.message
    );
    assert_eq!(
        std::fs::read_to_string(retired.join("valuable")).unwrap(),
        "original artifact\n"
    );
    assert_eq!(
        std::fs::read_to_string(artifact.join("replacement")).unwrap(),
        "unreviewed replacement data\n"
    );
    assert!(world.old.join("tracked.txt").exists());
    let projects =
        crate::project::ProjectService::new(world.database.clone(), world.registry.clone());
    let page = projects
        .artifact_associations(
            devcoordinator2_api::project::artifacts::List {
                project_id: "p-relocation".into(),
                worktree_id: world.registered.worktree_id.clone(),
                cursor: None,
                limit: 20,
            },
            &world.caller,
        )
        .unwrap();
    let current = page
        .associations
        .iter()
        .find(|candidate| candidate.association_id == association.association_id)
        .unwrap();
    assert!(!current.identity_valid && current.active);
    assert_eq!(current.revision, association.revision);
}
