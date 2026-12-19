use super::super::copy_transfer::{safety::ensure_terminal_ipc_mounts, test_fault};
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

// Use only for an exact, private fixture bind. Detaching while the
// inspector holds the old FD exercises replacement at an identical path.
fn replace_bind(source: &Path, target: &Path) {
    let active = std::fs::metadata(target).unwrap();
    let original = std::fs::metadata(source).unwrap();
    assert_eq!(
        (active.dev(), active.ino()),
        (original.dev(), original.ino())
    );
    assert!(
        Command::new("/usr/bin/umount")
            .args(["--lazy", "--"])
            .arg(target)
            .status()
            .unwrap()
            .success()
    );
    mount_bind(source, target);
}

fn temporary_parent_alias(source: &Path, target: &Path, after_detach: impl FnOnce() + 'static) {
    mount_bind(source.parent().unwrap(), target);
    let bound = target.to_owned();
    test_fault::on_alias(target, move || {
        detach(&bound);
        after_detach();
    });
}

// Keep the real parent mount alive through the first full inspection and
// the second observation. Its removal is itself a mount table event.
fn slow_parent_alias(source: &Path, target: &Path, after_detach: impl FnOnce() + 'static) {
    mount_bind(source.parent().unwrap(), target);
    let next = target.to_owned();
    let bound = target.to_owned();
    test_fault::on_alias(target, move || {
        test_fault::on_alias(&next, move || {
            detach(&bound);
            after_detach();
        });
    });
}

fn check_namespace_exit(source: &Path, alias: &Path) {
    use std::io::Read;
    use std::process::Stdio;

    struct Owner(std::process::Child);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // Exiting the last process can leave the watched mount table intact
    // until the inspector closes its FD. No umount event is required.
    let child = Command::new("/usr/bin/unshare")
        .args([
            "--mount",
            "--propagation",
            "private",
            "--",
            "/bin/sh",
            "-ec",
        ])
        .arg(r#"/usr/bin/mount --bind "$1" "$2"; printf ready; read -r line || exit 0"#)
        .arg("fixture")
        .arg(source.parent().unwrap())
        .arg(alias)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut owner = Owner(child);
    let mut ready = [0; 5];
    owner
        .0
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"ready");
    let exited = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed_exit = exited.clone();
    let next = alias.to_owned();
    test_fault::on_alias(alias, move || {
        test_fault::on_alias(&next, move || {
            drop(owner.0.stdin.take());
            assert!(owner.0.wait().unwrap().success());
            observed_exit.set(true);
        });
    });
    ensure_terminal_ipc_mounts(source).unwrap();
    assert!(exited.get(), "the second scan missed the namespace owner");
}

fn check_mount_changes(source: &Path, alias: &Path) {
    let expired = super::super::copy_transfer::safety::ensure_terminal_ipc_mounts_until(
        source,
        std::time::Instant::now(),
    )
    .unwrap_err();
    assert!(expired.message.contains("deadline"), "{expired:?}");
    check_namespace_exit(source, alias);

    slow_parent_alias(source, alias, || {});
    let settled = ensure_terminal_ipc_mounts(source);
    assert!(!alias.join("old").exists());
    settled.expect("the additional parent mount was detached during the second observation");

    // An event does not establish that the namespace is clear. A different
    // ancestor mount still leads to the same checkout through another path.
    let other = tempfile::tempdir().unwrap();
    let (parent, dst) = (source.parent().unwrap().to_owned(), other.path().to_owned());
    slow_parent_alias(source, alias, move || mount_bind(&parent, &dst));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("alias"), "{held:?}");
    assert!(other.path().join("old/tracked.txt").is_file());
    detach(other.path());

    // Switching the scope from a parent to a part of the checkout on the
    // same event must still produce the more specific hard refusal.
    let (nested, dst) = (source.join(".git"), other.path().to_owned());
    slow_parent_alias(source, alias, move || mount_bind(&nested, &dst));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("part of this checkout"), "{held:?}");
    assert!(other.path().join("HEAD").is_file());
    detach(other.path());

    // The first binding must survive the event and the final full scan.
    mount_bind(source, source);
    let active = source.to_owned();
    slow_parent_alias(source, alias, move || replace_bind(&active, &active));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("source or mount changed"), "{held:?}");
    detach(source);
}

fn check_terminal_aliases(source: &Path, alias: &Path) {
    // Drop a genuine parent bind between namespace observations. A persistent
    // parent bind, or a new bind of a different extent, must still block.
    mount_bind(source.parent().unwrap(), alias);
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("alias"), "{held:?}");
    detach(alias);
    temporary_parent_alias(source, alias, || {});
    ensure_terminal_ipc_mounts(source).unwrap();
    assert!(!alias.join("old").exists());
    check_mount_changes(source, alias);
    let (src, dst) = (source.to_owned(), alias.to_owned());
    temporary_parent_alias(source, alias, move || mount_bind(&src, &dst));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("alias"), "{held:?}");
    assert!(alias.join("tracked.txt").exists());
    detach(alias);

    // Even a direct alias removed before the decision blocks this inspection.
    mount_bind(source, alias);
    let direct = alias.to_owned();
    test_fault::on_alias(alias, move || detach(&direct));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("alias"), "{held:?}");
    assert!(!alias.join("tracked.txt").exists());

    // Both mounts are in the same captured mount table. The first, wider
    // alias disappearing must not hide a second one inside the checkout.
    let nested = tempfile::tempdir().unwrap();
    let other = nested.path().to_owned();
    temporary_parent_alias(source, alias, move || detach(&other));
    mount_bind(&source.join(".git"), nested.path());
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("part of this checkout"), "{held:?}");
    assert!(!nested.path().join("HEAD").exists());
    assert!(!alias.join("old").exists());

    let original = source.with_file_name("original");
    let (src, saved) = (source.to_owned(), original.clone());
    temporary_parent_alias(source, alias, move || {
        std::fs::rename(&src, saved).unwrap();
        std::fs::create_dir(src).unwrap();
    });
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("source or mount changed"), "{held:?}");
    std::fs::remove_dir(source).unwrap();
    std::fs::rename(original, source).unwrap();

    let missing = source.with_file_name("hidden");
    let (src, saved) = (source.to_owned(), missing.clone());
    temporary_parent_alias(source, alias, move || std::fs::rename(src, saved).unwrap());
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("source unavailable"), "{held:?}");
    std::fs::rename(missing, source).unwrap();

    // Keep the terminal source at the same path and on the same inode while
    // switching the exact mount underneath the namespace inspection.
    mount_bind(source, source);
    let active = source.to_owned();
    temporary_parent_alias(source, alias, move || replace_bind(&active, &active));
    let held = ensure_terminal_ipc_mounts(source).unwrap_err();
    assert!(held.message.contains("source or mount changed"), "{held:?}");
    detach(source);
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
    let extra = tempfile::tempdir().unwrap();
    check_terminal_aliases(&world.old, extra.path());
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
    // Revalidate the actual fstab declaration too, not just the list of aliases.
    let changed = fstab.clone();
    temporary_parent_alias(&backing, extra.path(), move || {
        std::fs::write(changed, "").unwrap()
    });
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&fstab).unwrap(), "");
    std::fs::write(&fstab, fstab_record(&world.old)).unwrap();
    // Replacing the top bind with another of the same directory preserves
    // all path and inode checks, but changes the mount selected by the FD.
    let (active, src) = (world.old.clone(), backing.clone());
    temporary_parent_alias(&backing, extra.path(), move || replace_bind(&src, &active));
    let changed = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(changed.message.contains("bind was replaced"), "{changed:?}");
    slow_parent_alias(&backing, extra.path(), || {});
    let receipt = world.prepare();
    assert!(!extra.path().join("mounted-source-data").exists());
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
