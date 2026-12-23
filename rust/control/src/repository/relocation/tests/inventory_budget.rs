//! Complete native membership with a slow, same-principal Git observation.
//! The delay is a disposable subprocess prelude; the Git binary and its actual
//! complete output are unchanged. No mount, live process or host tool changes.
use super::*;
use std::process::Stdio;

fn inventory(world: &World, delay: bool) -> Command {
    let mut command = Command::new("/usr/bin/setpriv");
    command
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args(["--init-groups", "--"]);
    if delay {
        command
            .args([
                "/bin/sh",
                "-c",
                "/usr/bin/sleep 11; exec /usr/bin/git -C \"$1\" worktree list --porcelain -z",
                "delayed-inventory",
            ])
            .arg(&world.old);
    } else {
        command.arg("/usr/bin/git").arg("-C").arg(&world.old).args([
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ]);
    }
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "HOME",
            super::super::super::passwd_home(world.caller.uid).unwrap(),
        )
        .current_dir(world._temporary.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
#[ignore = "root native Git/PostgreSQL principal fixture; deliberately waits past the generic ten-second Git deadline"]
fn real_complete_relocation_inventory_can_wait_past_generic_git_timeout_without_truncation() {
    let world = World::new();
    let directory = (0..19).fold(world.old.with_file_name("deep-inventory"), |path, index| {
        path.join(format!("{index:02}-{}", "w".repeat(180)))
    });
    let result = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.caller.uid),
            format!("--regid={}", world.caller.gid),
        ])
        .args(["--init-groups", "--", "/usr/bin/mkdir", "-p"])
        .arg(&directory)
        .status()
        .unwrap();
    assert!(result.success());
    let mut expected = vec![world.old.clone()];
    for index in 0..21 {
        let path = directory.join(format!("member-{index:02}"));
        git(
            &world.old,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ],
        );
        world
            .registry
            .register(&path, world.caller.uid, world.caller.gid)
            .unwrap();
        expected.push(path);
    }
    let complete = super::super::super::run_command_with_limit(
        inventory(&world, false),
        GIT_TIMEOUT,
        Some(WORKTREE_LIST_OUTPUT_LIMIT),
    )
    .unwrap();
    assert!(complete.status.success() && complete.stderr.is_empty());
    assert!(
        complete.stdout.len() > PROCESS_OUTPUT_CAP
            && complete.stdout.len() < WORKTREE_LIST_OUTPUT_LIMIT
    );
    let tail = expected.last().unwrap().as_os_str().as_encoded_bytes();
    assert!(
        complete
            .stdout
            .windows(tail.len())
            .position(|part| part == tail)
            .unwrap()
            > PROCESS_OUTPUT_CAP
    );
    let started = Instant::now();
    let slow = super::super::super::run_command_with_limit(
        inventory(&world, true),
        RELOCATION_GIT_INVENTORY_TIMEOUT,
        Some(WORKTREE_LIST_OUTPUT_LIMIT),
    );
    eprintln!(
        "delayed relocation inventory: elapsed_ms={}, accepted={}, bytes={}",
        started.elapsed().as_millis(),
        slow.is_ok(),
        complete.stdout.len()
    );
    let slow = slow.unwrap();
    assert!(slow.status.success());
    assert_eq!(slow.stdout, complete.stdout);
    assert!(slow.stderr.is_empty());
    let too_short = super::super::super::run_command_with_limit(
        inventory(&world, true),
        GIT_TIMEOUT,
        Some(WORKTREE_LIST_OUTPUT_LIMIT),
    )
    .err()
    .unwrap();
    assert_eq!(too_short.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(
        git_worktree_paths(&world.old, world.caller.uid, world.caller.gid, false)
            .unwrap()
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        expected.iter().cloned().collect()
    );
    verify_git_worktrees(&world.old, world.caller.uid, world.caller.gid, &expected).unwrap();
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    for path in expected.iter().skip(1) {
        assert!(path.join("tracked.txt").is_file());
        assert_eq!(
            resolve_worktree(path, Some((world.caller.uid, world.caller.gid)))
                .unwrap()
                .repository_root,
            world.new
        );
    }
}

#[test]
#[ignore = "root native Git/PostgreSQL principal fixture; complete inventory limits and locked/missing metadata"]
fn real_inventory_deadline_keeps_caps_and_locked_absence_guards() {
    let world = World::new();
    let mut command = Command::new("/usr/bin/head");
    command
        .args([
            "-c",
            &(WORKTREE_LIST_OUTPUT_LIMIT + 1).to_string(),
            "/dev/zero",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let error = super::super::super::run_command_with_limit(
        command,
        RELOCATION_GIT_INVENTORY_TIMEOUT,
        Some(WORKTREE_LIST_OUTPUT_LIMIT),
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    let too_many = (0..4097)
        .map(|index| world.old.with_file_name(format!("unknown-{index}")))
        .collect::<Vec<_>>();
    assert!(
        verify_git_worktrees(&world.old, world.caller.uid, world.caller.gid, &too_many)
            .unwrap_err()
            .message
            .contains("inventory")
    );
    assert!(
        git_worktree_paths(
            &world.old.with_file_name("missing-source"),
            world.caller.uid,
            world.caller.gid,
            false
        )
        .is_err()
    );
    let linked = world.old.with_file_name("locked-missing");
    world.add_linked(&linked);
    git(&world.old, &["worktree", "lock", linked.to_str().unwrap()]);
    std::fs::remove_dir_all(&linked).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller)
            .is_err(),
        "a locked missing checkout cannot be classified as safely prunable history"
    );
    git(
        &world.old,
        &["worktree", "unlock", linked.to_str().unwrap()],
    );
    let receipt = world.prepare();
    world
        .registry
        .relocate_cancel(World::reference(&receipt), &world.caller)
        .unwrap();
}
