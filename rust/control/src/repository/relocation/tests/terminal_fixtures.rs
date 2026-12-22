use super::*;

#[test]
#[ignore = "requires root, private PostgreSQL, capacity, executor and executor-test-fixture"]
fn real_terminal_run_relocates_twice_and_returns() {
    let world = World::new();
    let producer = crate::test_lifecycle::default_executor_path()
        .with_file_name("devcoordinator2-executor-test-fixture");
    assert!(producer.is_file());
    write_owned(
        world.old.join(".devcoordinator.toml"),
        format!(
            "schema=2\n[[test.quick.check]]\nname='runtime'\ntier='development'\ncommand=['{}','terminal-dotnet-ipc','passed']\n",
            producer.display()
        ),
    );
    super::retained_history::run_fixture_test(&world, &world.old);
    let current = Path::new(".devcoordinator/test/current");
    let plan = current.join(crate::test_state::PLAN_FILE);
    let original_plan = std::fs::read(world.old.join(&plan)).unwrap();
    let endpoints = std::fs::read_dir(world.old.join(current).join("scratch"))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let m = entry.metadata().unwrap();
            (entry.file_name(), m.dev(), m.ino(), m.mode())
        })
        .collect::<Vec<_>>();
    assert!(endpoints.len() >= 4);
    let mut request = world.request.clone();
    let third = world.old.with_file_name("third");
    for (index, destination) in [&world.new, &third, &world.old].into_iter().enumerate() {
        request.new_path = destination.to_str().unwrap().into();
        request.idempotency_key = format!("terminal-rename-{index}");
        let source = Path::new(&request.old_path);
        if index == 1 {
            // Reproduce a committed v6 record predating the separate origin
            // field. Its full original fingerprint still proves this move.
            let original = world.database.transaction(|connection| {
                let native: String = connection.query_row(
                    "SELECT native_json::text FROM repository_relocations WHERE state='committed'",
                    [], |row| row.get(0),
                )?;
                connection.execute(
                    "UPDATE repository_relocations SET native_json=native_json-'terminal_origin' WHERE state='committed'",
                    [],
                )?;
                Ok(native)
            }).unwrap();
            let mut legacy = request.clone();
            legacy.idempotency_key = "legacy-terminal-rename".into();
            let reserved = world
                .registry
                .relocate_prepare(legacy, &world.caller)
                .unwrap();
            let cancelled = world
                .registry
                .relocate_cancel(World::reference(&reserved), &world.caller)
                .unwrap();
            assert_eq!(cancelled.state, "cancelled");
            request.expected_checkout_revision = cancelled.checkout_revision;
            world.database.transaction(|connection| {
                connection.execute(
                    "UPDATE repository_relocations SET native_json=$1::jsonb WHERE state='committed'",
                    [original],
                )?;
                Ok(())
            }).unwrap();
            let refuse = || {
                world
                    .registry
                    .relocate_prepare(request.clone(), &world.caller)
                    .unwrap_err()
            };
            // Same parsed plan and same run, but no longer the bytes moved by the first receipt.
            let mut changed_plan = original_plan.clone();
            changed_plan.push(b' ');
            write_owned(source.join(&plan), changed_plan);
            assert!(refuse().message.contains("terminal"));
            write_owned(source.join(&plan), &original_plan);
            world.database.transaction(|connection| {
                let rows = connection.execute(
                    "INSERT INTO registry_path_aliases SELECT old_path||'-ambiguous',repository_id,worktree_id,new_path,relocation_id,created_at FROM registry_path_aliases",
                    [],
                )?;
                assert_eq!(rows, 1);
                Ok(())
            }).unwrap();
            assert!(refuse().message.contains("terminal"));
            world
                .database
                .transaction(|connection| {
                    let rows = connection.execute(
                        "DELETE FROM registry_path_aliases WHERE old_path=$1",
                        [format!("{}-ambiguous", world.old.to_str().unwrap())],
                    )?;
                    assert_eq!(rows, 1);
                    Ok(())
                })
                .unwrap();
            let saved = source.with_file_name("saved");
            std::fs::rename(source, &saved).unwrap();
            std::fs::create_dir(source).unwrap();
            own(source);
            git(source, &["init", "-q", "-b", "main"]);
            let _ = refuse();
            std::fs::rename(source, source.with_file_name("replaced")).unwrap();
            std::fs::rename(&saved, source).unwrap();
            // Work unrelated to the run may change between distinct authorizations.
            write_owned(source.join("unrelated.txt"), b"between moves");
        }
        let receipt = world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .unwrap();
        let reference = World::reference(&receipt);
        std::fs::rename(source, destination).unwrap();
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .unwrap();
        let committed = world
            .registry
            .relocate_commit(reference.clone(), &world.caller)
            .unwrap();
        assert_eq!(committed.state, "committed");
        assert_eq!(
            world
                .registry
                .relocate_commit(reference, &world.caller)
                .unwrap(),
            committed
        );
        assert_eq!(
            std::fs::read(destination.join(&plan)).unwrap(),
            original_plan
        );
        for (name, dev, ino, mode) in &endpoints {
            let metadata =
                std::fs::symlink_metadata(destination.join(current).join("scratch").join(name))
                    .unwrap();
            assert_eq!(
                (metadata.dev(), metadata.ino(), metadata.mode()),
                (*dev, *ino, *mode)
            );
        }
        let identity = world.observe(destination).unwrap();
        assert_eq!(identity.0, request.repository_id);
        assert_eq!(identity.1, request.worktree_id);
        request.expected_checkout_revision = committed.checkout_revision;
        request.old_path = request.new_path.clone();
    }
}

#[test]
#[ignore = "requires root and isolated PostgreSQL, capacity and executor"]
fn linked_rename_preserves_terminal_fixture_repositories_and_native_local_inputs() {
    let world = World::new();
    let old = world.old.with_file_name("terminal-old");
    let new = world.old.with_file_name("terminal-new");
    let registered = world.add_linked(&old);
    // The test runner creates these directories during the real run. No host project is executed.
    let script = old.join("create-fixtures.sh");
    write_owned(
        &script,
        r#"set -eu
scratch="$1/.devcoordinator/test/current/scratch/proof"
mkdir -p "$scratch/origin/shared"
git init --quiet -b main "$scratch/origin"
printf 'original fixture\n' > "$scratch/origin/file"
git -C "$scratch/origin" add file
git -C "$scratch/origin" -c user.email=fixture@example.invalid -c user.name=Fixture commit --quiet -m initial
git clone --quiet --no-hardlinks "$scratch/origin" "$scratch/origin/child"
ln -s "$scratch/origin/shared" "$scratch/origin/child/shared"
ln -s /usr/bin "$scratch/origin/child/external"
"#,
    );
    write_owned(
        old.join(".devcoordinator.toml"),
        format!(
            "schema=2\n[[test.quick.check]]\nname='proof'\ntier='development'\ncommand=['/bin/sh','{}','{}']\n",
            script.display(),
            old.display()
        ),
    );
    super::retained_history::run_fixture_test(&world, &old);
    let store = crate::test_state::TestRunStore;
    let run = store.read_current_summary(&old).unwrap().unwrap().run_id;
    let mut request = world.request.clone();
    request.worktree_id = registered.worktree_id.clone();
    request.old_path = old.to_string_lossy().into();
    request.new_path = new.to_string_lossy().into();
    let refuse = |request: api::Prepare| {
        world
            .registry
            .relocate_prepare(request, &world.caller)
            .unwrap_err()
    };
    assert!(refuse(request.clone()).message.contains("nested Git"));
    let source = "proof/origin";
    let clone = "proof/origin/child";
    let set = api::TerminalGitFixtures {
        run_id: run,
        repositories: vec![
            api::TerminalGitFixture {
                path: source.into(),
                origin: None,
            },
            api::TerminalGitFixture {
                path: clone.into(),
                origin: Some(source.into()),
            },
        ],
    };
    request.terminal_git_fixtures = Some(set.clone());
    let mut wrong = request.clone();
    wrong.terminal_git_fixtures.as_mut().unwrap().run_id = "another".into();
    assert!(refuse(wrong).message.contains("fixture"));
    let mut incomplete = request.clone();
    incomplete
        .terminal_git_fixtures
        .as_mut()
        .unwrap()
        .repositories
        .pop();
    let incomplete = refuse(incomplete);
    assert!(
        incomplete.message.contains("nested Git")
            || incomplete.message.contains("Git administration"),
        "undeclared fixture should be refused by the nested Git guard: {incomplete:?}"
    );
    let scratch = Path::new(".devcoordinator/test/current/scratch");
    let prev = old.join(scratch).join(clone);
    let now = new.join(scratch).join(clone);
    let cfg = prev.join(".git/config");
    let copies = std::fs::read_to_string(&cfg).unwrap();
    let orig_id = std::fs::metadata(&cfg).unwrap().ino();
    write_owned(&cfg, format!("{copies}\n[include]\n\tpath = /unrelated\n"));
    assert!(refuse(request.clone()).message.contains("fixture"));
    write_owned(&cfg, &copies);
    let object_store = prev.join(".git/objects/info/alternates");
    write_owned(&object_store, "/unrelated\n");
    assert!(refuse(request.clone()).message.contains("fixture"));
    std::fs::remove_file(object_store).unwrap();
    let unknown = prev.join("relative-alias");
    std::os::unix::fs::symlink("../shared", &unknown).unwrap();
    std::os::unix::fs::lchown(&unknown, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    assert!(refuse(request.clone()).message.contains("fixture"));
    std::fs::remove_file(unknown).unwrap();
    let head_path = prev.join(".git/HEAD");
    let head_bytes = std::fs::read(&head_path).unwrap();
    write_owned(&head_path, "not a Git reference\n");
    assert!(refuse(request.clone()).message.contains("fixture"));
    write_owned(&head_path, head_bytes);
    let default_head = git(&prev, &["rev-parse", "HEAD"]);
    let retained_file = prev.join("file");
    let inode = std::fs::metadata(&retained_file).unwrap().ino();
    let ext_inode = std::fs::symlink_metadata(prev.join("external"))
        .unwrap()
        .ino();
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
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err()
    );
    let target = new.join(scratch).join(source);
    let before_origin = old.join(scratch).join(source);
    let config = now.join(".git/config");
    write_owned(
        &config,
        copies.replacen(before_origin.to_str().unwrap(), target.to_str().unwrap(), 1),
    );
    assert!(
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .is_err()
    );
    let shared = now.join("shared");
    std::fs::remove_file(&shared).unwrap();
    std::os::unix::fs::symlink(target.join("shared"), &shared).unwrap();
    std::os::unix::fs::lchown(&shared, Some(world.caller.uid), Some(world.caller.gid)).unwrap();
    let verified = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(verified.state, "verified");
    write_owned(now.join("file"), "unexpected mutation\n");
    assert!(
        world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .is_err()
    );
    write_owned(now.join("file"), "original fixture\n");
    let done = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(done.state, "committed");
    assert_eq!(done.worktree_id, registered.worktree_id);
    assert_eq!(git(&now, &["rev-parse", "HEAD"]), default_head);
    assert_eq!(
        git(&now, &["remote", "get-url", "origin"]),
        target.to_str().unwrap()
    );
    assert_eq!(std::fs::metadata(now.join("file")).unwrap().ino(), inode);
    assert_eq!(std::fs::metadata(config).unwrap().ino(), orig_id);
    assert_eq!(
        std::fs::symlink_metadata(now.join("external"))
            .unwrap()
            .ino(),
        ext_inode
    );
    assert_eq!(
        std::fs::canonicalize(shared).unwrap(),
        target.join("shared")
    );
    assert!(!old.exists());
}
