//! Native installer-only capability checks share the ordinary relocation fixture.
use super::*;

#[test]
#[ignore = "requires root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn offline_handoff_requires_daemon_quiescence_and_online_canonical_move_stays_blocked() {
    let mut world = World::new();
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
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    offline
        .verify(World::reference(&prepared), &world.caller)
        .unwrap();
    let committed = offline
        .commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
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
    returning.new_path = world.old.to_string_lossy().into_owned();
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
