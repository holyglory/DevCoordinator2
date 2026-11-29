use super::*;

fn mount_bind(source: &Path, target: &Path) {
    assert!(
        Command::new("/usr/bin/mount")
            .arg("--bind")
            .arg(source)
            .arg(target)
            .status()
            .unwrap()
            .success()
    );
}

fn detach(target: &Path) {
    assert!(
        Command::new("/usr/bin/umount")
            .arg(target)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
#[ignore = "requires root with a private mount namespace and explicit fixture Git/PostgreSQL UID/GID"]
fn existing_fstab_bind_moves_to_the_project_without_copying_or_deleting_backing_data() {
    // Install the fixture fstab and mounts only in this disposable child namespace.
    const CASE: &str = "repository::relocation::tests::mounted::existing_fstab_bind_moves_to_the_project_without_copying_or_deleting_backing_data";
    let namespace = std::fs::read_link("/proc/self/ns/mnt").unwrap();
    let parent = unsafe { libc::getppid() };
    let inherited = std::env::var("DC2_TEST_BIND_RELOCATION_PRIVATE").ok();
    if inherited.is_none() {
        let result = Command::new("/usr/bin/unshare")
            .args(["--mount", "--propagation", "private"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--ignored", "--test-threads=1"])
            .env(
                "DC2_TEST_BIND_RELOCATION_PRIVATE",
                format!("{}:{}", std::process::id(), namespace.display()),
            )
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let parent_namespace = std::fs::read_link(format!("/proc/{parent}/ns/mnt")).unwrap();
    assert_eq!(
        inherited.unwrap(),
        format!("{parent}:{}", parent_namespace.display())
    );
    assert_ne!(namespace, parent_namespace);
    assert_ne!(namespace, std::fs::read_link("/proc/1/ns/mnt").unwrap());
    let propagation = Command::new("/usr/bin/findmnt")
        .args(["-n", "-o", "PROPAGATION", "-T", "/etc/fstab"])
        .output()
        .unwrap();
    assert!(propagation.status.success());
    assert_eq!(
        String::from_utf8(propagation.stdout).unwrap().trim(),
        "private"
    );
    let world = World::new();
    let backing = world.old.with_file_name("mounted-source-data");
    let fstab = world.old.with_file_name("test-fstab");
    let fstab_record = |target: &Path| {
        format!(
            "{} {} none bind,nofail 0 0\n",
            backing.display(),
            target.display()
        )
    };
    std::fs::rename(&world.old, &backing).unwrap();
    std::fs::create_dir(&world.old).unwrap();
    mount_bind(&backing, &world.old);
    // The daemon's mount namespace can carry an extra bind at the same
    // logical target. The acquired handle identifies the active top layer.
    mount_bind(&backing, &world.old);
    std::fs::write(&fstab, fstab_record(&world.old)).unwrap();
    mount_bind(&fstab, Path::new("/etc/fstab"));
    let original = std::fs::metadata(backing.join("tracked.txt"))
        .unwrap()
        .ino();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fstab, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    std::fs::set_permissions(&fstab, std::fs::Permissions::from_mode(0o644)).unwrap();
    let alias = world.old.with_file_name("unexpected-source-alias");
    std::fs::create_dir(&alias).unwrap();
    mount_bind(&backing, &alias);
    let busy = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(busy.message.contains("alias"), "{busy:?}");
    detach(&alias);
    let mut reader = Command::new("/usr/bin/sleep")
        .arg("60")
        .current_dir(&backing)
        .spawn()
        .unwrap();
    let in_use = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    reader.kill().unwrap();
    reader.wait().unwrap();
    assert_eq!(in_use.unwrap_err().message, "active_process");
    let receipt = world.prepare();
    assert_eq!(receipt.method, "retarget_bind_mount");
    let stored = world
        .database
        .read(|connection| load_relocation(connection, &receipt.relocation_id))
        .unwrap();
    assert_eq!(
        stored.native.fingerprint_version, 3,
        "a bind retarget must preserve the existing proof contract"
    );
    assert_eq!(
        world.prepare(),
        receipt,
        "a retry must return the same mount procedure"
    );
    std::fs::create_dir(&world.new).unwrap();
    mount_bind(&backing, &world.new);
    // The old public mount and the original fstab still exist.
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&receipt), &world.caller)
            .is_err()
    );
    detach(&world.old);
    detach(&world.old);
    std::fs::remove_dir(&world.old).unwrap();
    // A transient mount is not a persistent move, and a changed mount policy is not equivalent.
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&receipt), &world.caller)
            .is_err()
    );
    std::fs::write(
        &fstab,
        fstab_record(&world.new).replace("bind,nofail", "bind,ro,nofail"),
    )
    .unwrap();
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&receipt), &world.caller)
            .is_err()
    );
    std::fs::write(&fstab, fstab_record(&world.new)).unwrap();
    // A replacement at the backing name must never validate through the old mounted inode.
    let saved = backing.with_file_name("preserved-backing-during-replacement");
    std::fs::rename(&backing, &saved).unwrap();
    std::fs::create_dir(&backing).unwrap();
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&receipt), &world.caller)
            .is_err()
    );
    std::fs::remove_dir(&backing).unwrap();
    std::fs::rename(&saved, &backing).unwrap();
    let verified = world
        .registry
        .relocate_verify(World::reference(&receipt), &world.caller)
        .unwrap();
    assert_eq!(verified.method, receipt.method);
    let done = world
        .registry
        .relocate_commit(World::reference(&receipt), &world.caller)
        .unwrap();
    assert_eq!(done.state, "committed");
    assert_eq!(done.method, receipt.method);
    let moved = world
        .registry
        .register(&world.new, world.caller.uid, world.caller.gid)
        .unwrap();
    assert_eq!(moved.repository_id, world.registered.repository_id);
    assert_eq!(moved.worktree_id, world.registered.worktree_id);
    assert_eq!(
        std::fs::metadata(world.new.join("tracked.txt"))
            .unwrap()
            .ino(),
        original
    );
    assert_eq!(
        std::fs::read(backing.join("tracked.txt")).unwrap(),
        b"valuable dirty work\n"
    );
    assert!(!world.old.exists());
    detach(&world.new);
    detach(Path::new("/etc/fstab"));
}
