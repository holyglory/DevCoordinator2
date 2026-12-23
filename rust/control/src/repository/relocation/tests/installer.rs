//! Native installer-only capability checks share the ordinary relocation fixture.
use super::*;

fn private_pin(path: &Path) {
    std::os::unix::fs::chown(path, Some(0), Some(0)).unwrap();
    std::os::unix::fs::chown(path.join(".git"), Some(0), Some(0)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o750)).unwrap();
    std::fs::set_permissions(path.join(".git"), std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn installer_pin_preserves_unregistered_role_and_refuses_same_path_same_commit_recreation() {
    let world = World::new();
    let pin = world._temporary.path().join("installer-pin");
    git(
        &world.old,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            pin.to_str().unwrap(),
            "HEAD",
        ],
    );
    let commit = git(&pin, &["rev-parse", "HEAD"]);
    private_pin(&pin);
    let socket = world._temporary.path().join("pin-fixture.sock");
    let mut offline = super::super::installer::OfflineSourceRelocation::acquire(
        world.database.clone(),
        &socket,
        &world.old,
    )
    .unwrap();
    offline.include_installer_snapshot(&pin).unwrap();
    assert!(
        !world
            .database
            .read(|connection| connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_path=$1)",
                    [pin.to_string_lossy().into_owned()],
                    |row| row.get::<_, bool>(0)
                )
                .map_err(DatabaseError::from))
            .unwrap(),
        "sealing an unregistered installer pin must not grant repository execution or create an identity row"
    );
    drop(offline);
    let registered = world.registry.register(&pin, 0, 0).unwrap();
    let original = directory_identity(&pin).unwrap();
    let held = world._temporary.path().join("original-installer-pin");
    std::fs::rename(&pin, &held).unwrap();
    let repair = Command::new("/usr/bin/git")
        .args([
            "-c",
            "safe.directory=*",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
        ])
        .arg(&world.old)
        .args(["worktree", "repair"])
        .arg(&held)
        .output()
        .unwrap();
    assert!(repair.status.success());
    git(
        &world.old,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            pin.to_str().unwrap(),
            &commit,
        ],
    );
    assert_eq!(git(&pin, &["rev-parse", "HEAD"]), commit);
    private_pin(&pin);
    assert_ne!(directory_identity(&pin).unwrap(), original);
    let mut offline = super::super::installer::OfflineSourceRelocation::acquire(
        world.database.clone(),
        &socket,
        &world.old,
    )
    .unwrap();
    let error = offline.include_installer_snapshot(&pin).unwrap_err();
    assert!(
        error.message.contains("registered checkout was replaced"),
        "{}",
        error.message
    );
    assert!(held.is_dir() && pin.is_dir());
    assert_eq!(
        world
            .database
            .read(|connection| connection
                .query_row(
                    "SELECT worktree_id FROM worktrees WHERE worktree_path=$1",
                    [pin.to_string_lossy().into_owned()],
                    |row| row.get::<_, String>(0)
                )
                .map_err(DatabaseError::from))
            .unwrap(),
        registered.worktree_id
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn offline_handoff_requires_daemon_quiescence_and_online_canonical_move_stays_blocked() {
    let mut world = World::new();
    let linked = world.old.with_file_name("stationary-agent-checkout");
    world.add_linked(&linked);
    let linked_head = git(&linked, &["rev-parse", "HEAD"]);
    let (client, reader) = reader_in(&world, &linked, Vec::new());
    world.request.additional_cwd_readers = vec![reader];
    let ordinary = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert_eq!(ordinary.code, ErrorCode::ConfigurationConflict);
    assert!(ordinary.message.contains("selected live reader"));
    world.registry.canonical_source_root = world.old.clone();
    let error = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(error.message.contains("separate reviewed installer"));
    let socket = world._temporary.path().join("daemon.sock");
    let endpoint = crate::socket_endpoint::EndpointLease::acquire(&socket).unwrap();
    assert!(
        super::super::installer::OfflineSourceRelocation::acquire(
            world.database.clone(),
            &socket,
            &world.old
        )
        .is_err()
    );
    drop(endpoint);
    let offline = super::super::installer::OfflineSourceRelocation::acquire(
        world.database.clone(),
        &socket,
        &world.old,
    )
    .unwrap();
    let prepared = offline
        .prepare(world.request.clone(), &world.caller)
        .unwrap();
    let proof = offline
        .prepared_source_proof(&World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(
        proof.execution_principal().unwrap(),
        (world.caller.uid, world.caller.gid)
    );
    proof.verify_original(&world.old).unwrap();
    std::os::unix::fs::symlink(&world.new, &world.new).unwrap();
    std::os::unix::fs::lchown(&world.new, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &world.old,
        rustix::fs::CWD,
        &world.new,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .unwrap();
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), linked_head);
    git(&world.new, &["worktree", "repair"]);
    offline
        .verify(World::reference(&prepared), &world.caller)
        .unwrap();
    let committed = offline
        .commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert_eq!(
        std::fs::read_link(format!("/proc/{}/cwd", client.0.id())).unwrap(),
        linked
    );
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), linked_head);
    assert_eq!(
        world
            .registry
            .register(&world.new, world.caller.uid, world.caller.gid)
            .unwrap()
            .repository_id,
        world.registered.repository_id
    );
    assert_eq!(
        world
            .registry
            .register(&world.new, world.caller.uid, world.caller.gid)
            .unwrap()
            .worktree_id,
        world.registered.worktree_id
    );
    world.registry.canonical_source_root = world.new.clone();
    let mut returning = world.request.clone();
    returning.old_path = world.new.to_string_lossy().into_owned();
    returning.new_path = world
        .old
        .with_file_name("forbidden-second-move")
        .to_string_lossy()
        .into_owned();
    returning.expected_checkout_revision = committed.checkout_revision;
    returning.idempotency_key = "online-canonical-return".into();
    assert!(
        world
            .registry
            .relocate_prepare(returning, &world.caller)
            .unwrap_err()
            .message
            .contains("separate reviewed installer")
    );
}
