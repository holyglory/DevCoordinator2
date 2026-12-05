//! Real contained gitlinks use ordinary private Git metadata under .git/modules.
use super::*;

pub(super) fn modules(world: &World, count: usize) -> Vec<PathBuf> {
    // Match the actual administrator cache producer. The basic relocation
    // fixture's redacted public DTO cannot drive a stored Project API refresh.
    world.database.transaction(|connection| {
        connection.execute("UPDATE project_checkouts SET record_json=jsonb_set(record_json,'{absolute_path}',to_jsonb(absolute_path)) WHERE project_id='p-relocation' AND worktree_id=$1",[&world.registered.worktree_id])?;
        Ok(())
    }).unwrap();
    let origin = world.old.with_file_name("fixture-module-origin");
    std::fs::create_dir(&origin).unwrap();
    own(&origin);
    git(&origin, &["init", "-q", "-b", "main"]);
    write_owned(origin.join("payload.txt"), "module tracked data\n");
    write_owned(origin.join(".gitignore"), "ignored/\n");
    git(&origin, &["add", "payload.txt", ".gitignore"]);
    git(&origin, &["commit", "-qm", "module fixture"]);
    let mut modules = Vec::new();
    for index in 0..count {
        let relative = format!("deps/module-{index}");
        // file:// uses the normal pack transfer instead of creating external
        // object hardlinks to the independent fixture origin.
        git(
            &world.old,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &format!("file://{}", origin.display()),
                &relative,
            ],
        );
        let path = world.old.join(relative);
        assert!(path.join(".git").is_file());
        write_owned(path.join("payload.txt"), "valuable dirty module content\n");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path.join("payload.txt"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        write_owned(
            path.join("untracked.txt"),
            "valuable unpublished module content\n",
        );
        std::fs::create_dir(path.join("ignored")).unwrap();
        own(&path.join("ignored"));
        write_owned(
            path.join("ignored/cache.bin"),
            b"preserved module cache\0\x01",
        );
        modules.push(path);
    }
    git(&world.old, &["add", ".gitmodules", "deps"]);
    git(
        &world.old,
        &["commit", "-qm", "seven real tracked submodules"],
    );
    modules
}

#[test]
#[ignore = "root native Git/PostgreSQL metadata only; no mounts, namespaces or services"]
fn real_group_metadata_names_actual_two_module_roots_and_six_dirty_members() {
    let world = World::new();
    let modules = modules(&world, 2);
    let mut external = Vec::new();
    for (module_index, module) in modules.iter().enumerate() {
        for index in 0..if module_index == 0 { 5 } else { 1 } {
            let path = world
                .old
                .with_file_name(format!("module-{module_index}-member-{index}"));
            git(
                module,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("member-{module_index}-{index}"),
                    path.to_str().unwrap(),
                ],
            );
            write_owned(path.join("payload.txt"), "valuable dirty module source\n");
            for name in ["untracked-a", "untracked-b", "untracked-c"] {
                write_owned(path.join(name), "valuable unpublished module data\n");
            }
            let metadata = std::fs::metadata(&path).unwrap();
            external.push((path, metadata.dev(), metadata.ino()));
        }
    }
    let discovered =
        fingerprint_v3::discover_module_group(&world.old, (world.caller.uid, world.caller.gid))
            .unwrap();
    assert_eq!(discovered.len(), 2);
    for (index, node) in discovered.iter().enumerate() {
        assert_eq!(world.old.join(&node.worktree_relative), modules[index]);
        assert!(node.common_relative.starts_with(".git/modules"));
        assert_ne!(node.worktree_relative, node.common_relative);
        assert_eq!(
            cohort::memberships(&node.membership_porcelain)
                .unwrap()
                .len(),
            if index == 0 { 6 } else { 2 }
        );
        assert_eq!(
            node.membership_porcelain
                .split(|byte| *byte == 0)
                .filter(|entry| entry.starts_with(b"worktree "))
                .count(),
            if index == 0 { 6 } else { 2 }
        );
    }
    let native = native_identity(
        &resolve_worktree(&world.old, Some((world.caller.uid, world.caller.gid))).unwrap(),
    )
    .unwrap();
    assert!(
        relocation_fingerprint(
            &world.old,
            &world.old,
            &native,
            5,
            (world.caller.uid, world.caller.gid)
        )
        .unwrap_err()
        .message
        .contains("another native worktree"),
        "v5 still refuses the unselected external graph"
    );
    let selected = external
        .iter()
        .map(|(path, _, _)| api::ModuleMemberMove {
            old_path: path.to_string_lossy().into_owned(),
            new_path: path
                .with_file_name(format!(
                    "moved-{}",
                    path.file_name().unwrap().to_string_lossy()
                ))
                .to_string_lossy()
                .into_owned(),
        })
        .collect::<Vec<_>>();
    let plan = cohort::Plan::capture(
        &world.old,
        &world.new,
        &selected,
        (world.caller.uid, world.caller.gid),
    )
    .unwrap();
    plan.require_bindings(cohort::Location::Original).unwrap();
    let first = &selected[0];
    std::fs::rename(&first.old_path, &first.new_path).unwrap();
    git(&modules[0], &["worktree", "repair", &first.new_path]);
    assert!(plan.require_location(cohort::Location::Original).is_err());
    assert!(plan.require_location(cohort::Location::Moved).is_err());
    std::fs::rename(&first.new_path, &first.old_path).unwrap();
    plan.require_location(cohort::Location::Original).unwrap();
    assert!(
        plan.require_bindings(cohort::Location::Original).is_err(),
        "an owner already at its old path does not excuse an unrepaired member backlink"
    );
    git(&modules[0], &["worktree", "repair", &first.old_path]);
    plan.require_bindings(cohort::Location::Original).unwrap();
    for (path, device, inode) in &external {
        assert!(
            resolve_worktree(path, Some((world.caller.uid, world.caller.gid)))
                .unwrap_err()
                .message
                .contains("unsupported repository layout")
        );
        let metadata = std::fs::metadata(path).unwrap();
        assert_eq!((metadata.dev(), metadata.ino()), (*device, *inode));
        assert_eq!(
            std::fs::read(path.join("payload.txt")).unwrap(),
            b"valuable dirty module source\n"
        );
        assert_eq!(
            std::fs::read(path.join("untracked-c")).unwrap(),
            b"valuable unpublished module data\n"
        );
    }
    // Continue the accepted user journey through the public lifecycle. Native
    // metadata discovery alone is never a group-move or accounting receipt.
    let mut request = world.request.clone();
    request.module_member_moves = Some(selected.clone());
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    assert_eq!(prepared.module_members.len(), 8);
    assert!(prepared.module_history.is_empty());
    let expected_ids = prepared
        .module_members
        .iter()
        .map(|member| {
            (
                member.old_path.clone(),
                member.repository_id.clone(),
                member.worktree_id.clone(),
            )
        })
        .collect::<Vec<_>>();
    let repeated = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    assert_eq!(
        repeated, prepared,
        "the first response and replay must expose identical member identities"
    );
    for member in &selected {
        std::fs::rename(&member.old_path, &member.new_path).unwrap();
    }
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    for module in &modules {
        let moved = world.new.join(module.strip_prefix(&world.old).unwrap());
        let mut repair = vec!["worktree", "repair"];
        repair.extend(
            selected
                .iter()
                .filter(|entry| {
                    entry.old_path.contains(if module == &modules[0] {
                        "module-0-member"
                    } else {
                        "module-1-member"
                    })
                })
                .map(|entry| entry.new_path.as_str()),
        );
        git(&moved, &repair);
    }
    let verified = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(verified.state, "verified");
    let committed = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.state, "committed");
    assert_eq!(committed.module_members, prepared.module_members);
    assert!(!world.old.exists());
    super::module_cohort::refresh_project(&world);
    let projects =
        crate::project::ProjectService::new(world.database.clone(), world.registry.clone());
    let page = projects
        .checkouts(
            devcoordinator2_api::project::Page {
                project_id: "p-relocation".into(),
                limit: 50,
                cursor: None,
                query: None,
                lifecycle: None,
            },
            &world.caller,
        )
        .unwrap();
    for (old, repository, worktree) in expected_ids {
        let member = committed
            .module_members
            .iter()
            .find(|member| member.old_path == old)
            .unwrap();
        let row = page
            .checkouts
            .iter()
            .find(|row| row.worktree_id == worktree)
            .expect("each actual module member remains visible under its stable ID");
        assert_eq!(row.absolute_path.as_deref(), Some(member.new_path.as_str()));
        world.database.read(|connection| {
            let path:String=connection.query_row("SELECT worktree_path FROM worktrees WHERE worktree_id=$1 AND repository_id=$2",(&worktree,&repository),|row|row.get(0))?;
            assert_eq!(path,member.new_path);
            let events:i64=connection.query_row("SELECT count(*) FROM project_events WHERE project_id='p-relocation' AND target_id=$1 AND kind IN('module.relocation_prepared','module.relocated')",[&worktree],|row|row.get(0))?;
            assert_eq!(events,2);
            Ok(())
        }).unwrap();
    }
    for ((_, device, inode), member) in external.iter().zip(&selected) {
        let path = Path::new(&member.new_path);
        let metadata = std::fs::metadata(path).unwrap();
        assert_eq!((metadata.dev(), metadata.ino()), (*device, *inode));
        assert_eq!(
            std::fs::read(path.join("payload.txt")).unwrap(),
            b"valuable dirty module source\n"
        );
        assert_eq!(
            std::fs::read(path.join("untracked-c")).unwrap(),
            b"valuable unpublished module data\n"
        );
        assert_eq!(
            git(path, &["rev-parse", "--git-common-dir"]),
            world
                .new
                .join(if member.old_path.contains("module-0-member") {
                    ".git/modules/deps/module-0"
                } else {
                    ".git/modules/deps/module-1"
                })
                .to_string_lossy()
        );
    }
}

#[test]
#[ignore = "root native Git/PostgreSQL metadata only; retained absent module membership"]
fn real_group_metadata_retains_one_clean_external_and_three_absent_historical_members() {
    let world = World::new();
    let module = modules(&world, 1).remove(0);
    let enclosing = world.old.with_file_name("registered-enclosing-source");
    let enclosing_id = world.add_linked(&enclosing).worktree_id;
    world.database.transaction(|connection|{connection.execute("UPDATE project_checkouts SET record_json=jsonb_set(record_json,'{absolute_path}',to_jsonb(absolute_path)) WHERE worktree_id=$1",[&enclosing_id])?;Ok(())}).unwrap();
    let mut missing = Vec::new();
    for index in 0..4 {
        let path = if index == 0 {
            enclosing.join("deps/module-0")
        } else {
            world
                .old
                .with_file_name(format!("historical-module-member-{index}"))
        };
        git(
            &module,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("history-{index}"),
                path.to_str().unwrap(),
            ],
        );
        if index > 0 {
            // Preserve the disposable checkout elsewhere without repairing its
            // old backlink: the original path is now genuinely absent, while
            // every local bit and native admin/history entry still exists.
            let retained = path.with_file_name(format!("retained-fixture-history-{index}"));
            std::fs::rename(&path, &retained).unwrap();
            missing.push((path, retained));
        }
    }
    let discovered =
        fingerprint_v3::discover_module_group(&world.old, (world.caller.uid, world.caller.gid))
            .unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(world.old.join(&discovered[0].worktree_relative), module);
    let records = discovered[0]
        .membership_porcelain
        .split(|byte| *byte == 0)
        .collect::<Vec<_>>();
    let parsed = cohort::memberships(&discovered[0].membership_porcelain).unwrap();
    assert_eq!(parsed.iter().filter(|member| member.prunable).count(), 3);
    let external = enclosing.join("deps/module-0");
    let selected = vec![api::ModuleMemberMove {
        old_path: external.to_string_lossy().into_owned(),
        new_path: external
            .with_file_name("moved-clean-module-member")
            .to_string_lossy()
            .into_owned(),
    }];
    let plan = cohort::Plan::capture(
        &world.old,
        &world.new,
        &selected,
        (world.caller.uid, world.caller.gid),
    )
    .unwrap();
    plan.require_bindings(cohort::Location::Original).unwrap();
    assert_eq!(
        records
            .iter()
            .filter(|entry| entry.starts_with(b"worktree "))
            .count(),
        5
    );
    assert_eq!(
        records
            .iter()
            .filter(|entry| entry.starts_with(b"prunable "))
            .count(),
        3
    );
    for (path, retained) in &missing {
        assert!(!path.exists() && retained.is_dir());
        assert!(
            std::fs::read(retained.join("payload.txt"))
                .unwrap()
                .starts_with(b"module tracked data")
        );
    }
    let mut request = world.request.clone();
    request.module_member_moves = Some(selected.clone());
    let prepared = world
        .registry
        .relocate_prepare(request, &world.caller)
        .unwrap();
    assert_eq!(prepared.module_members.len(), 2);
    assert_eq!(prepared.module_history.len(), 3);
    let history = prepared.module_history.clone();
    let before_admins = history
        .iter()
        .map(|entry| {
            let dir = world.old.join(&entry.private_git_relative_path);
            (
                entry.checkout_id.clone(),
                directory_identity(&dir).unwrap(),
                std::fs::read(dir.join("gitdir")).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    std::fs::rename(&selected[0].old_path, &selected[0].new_path).unwrap();
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    git(
        &world.new.join("deps/module-0"),
        &["worktree", "repair", &selected[0].new_path],
    );
    let reused = Path::new(&history[0].last_path);
    std::fs::create_dir(reused).unwrap();
    own(reused);
    write_owned(
        reused.join("valuable-replacement"),
        "unrelated path reuse must survive\n",
    );
    let refusal = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap_err();
    assert!(
        refusal
            .message
            .contains("historical module path was reused")
    );
    assert_eq!(
        std::fs::read(reused.join("valuable-replacement")).unwrap(),
        b"unrelated path reuse must survive\n"
    );
    std::fs::rename(
        reused,
        reused.with_file_name("separately-retained-replacement"),
    )
    .unwrap();
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    let committed = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.module_history, history);
    super::module_cohort::refresh_project(&world);
    assert_eq!(
        world
            .registry
            .register(&enclosing, world.caller.uid, world.caller.gid)
            .unwrap()
            .worktree_id,
        enclosing_id,
        "the real enclosing application source remains independently registered after its module is decoupled"
    );
    assert_eq!(
        git(
            &enclosing,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"]
        ),
        world.new.join(".git").to_string_lossy()
    );
    for (entry, (id, identity, pointer)) in history.iter().zip(&before_admins) {
        assert_eq!(&entry.checkout_id, id);
        let dir = world.new.join(&entry.private_git_relative_path);
        assert_eq!(directory_identity(&dir).unwrap(), *identity);
        assert_eq!(std::fs::read(dir.join("gitdir")).unwrap(), *pointer);
        assert!(!Path::new(&entry.last_path).exists());
        world.database.read(|connection|{
            let row:(String,String,bool)=connection.query_row("SELECT absolute_path,registration_state,exists_on_disk FROM project_checkouts WHERE project_id='p-relocation' AND worktree_id=$1",[&entry.checkout_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
            assert_eq!(row,(entry.last_path.clone(),"unregistered".into(),false));
            let made_up:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_id=$1)",[&entry.checkout_id],|row|row.get(0))?;
            assert!(!made_up,"absent history never creates a native source binding");
            Ok(())
        }).unwrap();
    }
    assert_eq!(
        git(
            &world.new.join("deps/module-0"),
            &["worktree", "list", "--porcelain"]
        )
        .lines()
        .filter(|line| line.starts_with("prunable"))
        .count(),
        3
    );
}

#[test]
#[ignore = "root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_seven_contained_gitlinks_move_with_private_metadata_and_dirty_contents() {
    let world = World::new();
    let modules = modules(&world, 7);
    let identities = modules
        .iter()
        .map(|path| {
            let relative = path.strip_prefix(&world.old).unwrap().to_owned();
            let tracked = std::fs::metadata(path.join("payload.txt")).unwrap();
            let admin = git(path, &["rev-parse", "--absolute-git-dir"]);
            assert!(Path::new(&admin).starts_with(world.old.join(".git/modules")));
            (
                relative,
                tracked.dev(),
                tracked.ino(),
                git(path, &["rev-parse", "HEAD"]),
            )
        })
        .collect::<Vec<_>>();
    let administrative = modules
        .iter()
        .flat_map(|path| {
            let admin = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"]));
            [
                path.join(".git"),
                admin.join("config"),
                admin.join("index"),
                admin.join("HEAD"),
            ]
            .into_iter()
            .map(|file| {
                let metadata = std::fs::metadata(&file).unwrap();
                (
                    file.strip_prefix(&world.old).unwrap().to_owned(),
                    metadata.dev(),
                    metadata.ino(),
                    metadata.mode(),
                    metadata.uid(),
                    metadata.gid(),
                    std::fs::read(file).unwrap(),
                )
            })
            .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let native = native_identity(
        &resolve_worktree(&world.old, Some((world.caller.uid, world.caller.gid))).unwrap(),
    )
    .unwrap();
    assert!(
        relocation_fingerprint(
            &world.old,
            &world.old,
            &native,
            3,
            (world.caller.uid, world.caller.gid)
        )
        .unwrap_err()
        .message
        .contains("nested Git"),
        "existing v3 receipts retain their original nested-Git refusal"
    );
    let prepared = world.prepare();
    assert_eq!(prepared.method, "rename");
    let version=world.database.read(|connection|connection.query_row("SELECT (native_json->>'fingerprint_version')::int FROM repository_relocations WHERE relocation_id=$1",[&prepared.relocation_id],|row|row.get::<_,i32>(0)).map_err(DatabaseError::from)).unwrap();
    assert_eq!(version, 5);
    std::fs::rename(&world.old, &world.new).unwrap();
    git(&world.new, &["worktree", "repair"]);
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    let committed = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    assert_eq!(committed.method, "rename");
    for (relative, dev, ino, mode, uid, gid, bytes) in administrative {
        let file = world.new.join(relative);
        let current = std::fs::metadata(&file).unwrap();
        assert_eq!(
            (
                current.dev(),
                current.ino(),
                current.mode(),
                current.uid(),
                current.gid()
            ),
            (dev, ino, mode, uid, gid)
        );
        assert_eq!(std::fs::read(file).unwrap(), bytes);
    }
    for (relative, device, inode, head) in identities {
        let path = world.new.join(relative);
        let tracked = std::fs::metadata(path.join("payload.txt")).unwrap();
        assert_eq!((tracked.dev(), tracked.ino()), (device, inode));
        assert_eq!(tracked.mode() & 0o777, 0o755);
        assert_eq!(git(&path, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            std::fs::read(path.join("payload.txt")).unwrap(),
            b"valuable dirty module content\n"
        );
        assert_eq!(
            std::fs::read(path.join("untracked.txt")).unwrap(),
            b"valuable unpublished module content\n"
        );
        assert_eq!(
            std::fs::read(path.join("ignored/cache.bin")).unwrap(),
            b"preserved module cache\0\x01"
        );
        assert!(
            Path::new(&git(&path, &["rev-parse", "--absolute-git-dir"]))
                .starts_with(world.new.join(".git/modules"))
        );
    }
    assert_eq!(
        world
            .registry
            .register(&world.new, world.caller.uid, world.caller.gid)
            .unwrap()
            .worktree_id,
        world.registered.worktree_id
    );
}

#[test]
#[ignore = "root native Git/PostgreSQL; closed external-module graph reproduction only"]
fn real_external_module_members_reproduce_registration_and_parent_refusals_without_losing_work() {
    let world = World::new();
    let contained = modules(&world, 2);
    let mut external = Vec::new();
    for (index, module) in [0, 0, 0, 0, 0, 1].into_iter().enumerate() {
        let path = world
            .old
            .with_file_name(format!("external-module-member-{index}"));
        git(
            &contained[module],
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ],
        );
        write_owned(
            path.join("payload.txt"),
            format!("valuable external dirty module data {index}\n"),
        );
        write_owned(
            path.join("untracked.txt"),
            format!("unpublished external module data {index}\n"),
        );
        let before = std::fs::metadata(path.join("payload.txt")).unwrap();
        let result = world
            .registry
            .register(&path, world.caller.uid, world.caller.gid)
            .unwrap_err();
        assert!(
            result.message.contains("unsupported repository layout"),
            "{result:?}"
        );
        assert!(result.message.contains(".git/modules/"), "{result:?}");
        external.push((path, before.dev(), before.ino(), index));
    }
    let parent = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller)
        .unwrap_err();
    assert!(
        parent.message.contains("another native worktree"),
        "{parent:?}"
    );
    assert!(world.old.exists() && !world.new.exists());
    for (path, dev, ino, index) in external {
        let after = std::fs::metadata(path.join("payload.txt")).unwrap();
        assert_eq!((after.dev(), after.ino()), (dev, ino));
        assert_eq!(
            std::fs::read_to_string(path.join("payload.txt")).unwrap(),
            format!("valuable external dirty module data {index}\n")
        );
        assert_eq!(
            std::fs::read_to_string(path.join("untracked.txt")).unwrap(),
            format!("unpublished external module data {index}\n")
        );
    }
}

#[test]
#[ignore = "root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_contained_recursive_gitlinks_preserve_their_private_graph() {
    let world = World::new();
    let parent = modules(&world, 1).remove(0);
    let origin = world.old.with_file_name("fixture-module-origin");
    git(
        &parent,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &format!("file://{}", origin.display()),
            "nested/module",
        ],
    );
    git(&parent, &["commit", "-qam", "nested module graph"]);
    git(&world.old, &["add", "deps/module-0"]);
    git(&world.old, &["commit", "-qm", "record nested graph"]);
    let nested = parent.join("nested/module");
    write_owned(nested.join("untracked.txt"), b"nested unpublished data");
    let admin = PathBuf::from(git(&nested, &["rev-parse", "--absolute-git-dir"]));
    let before = std::fs::metadata(&admin).unwrap();
    let prepared = world.prepare();
    std::fs::rename(&world.old, &world.new).unwrap();
    world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller)
        .unwrap();
    world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller)
        .unwrap();
    let target = world.new.join(nested.strip_prefix(&world.old).unwrap());
    let after = std::fs::metadata(PathBuf::from(git(
        &target,
        &["rev-parse", "--absolute-git-dir"],
    )))
    .unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert_eq!(
        std::fs::read(target.join("untracked.txt")).unwrap(),
        b"nested unpublished data"
    );
}

#[test]
#[ignore = "root private mount namespace; explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_contained_gitlink_mount_is_never_exempted() {
    const CASE: &str =
        "repository::relocation::tests::submodules::real_contained_gitlink_mount_is_never_exempted";
    let namespace = std::fs::read_link("/proc/self/ns/mnt").unwrap();
    if std::env::var_os("DC2_TEST_SUBMODULE_PRIVATE_MOUNT").is_none() {
        let status = Command::new("/usr/bin/unshare")
            .args(["--mount", "--propagation", "private"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--ignored", "--test-threads=1"])
            .env("DC2_TEST_SUBMODULE_PRIVATE_MOUNT", namespace.as_os_str())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_ne!(
        namespace,
        PathBuf::from(std::env::var_os("DC2_TEST_SUBMODULE_PRIVATE_MOUNT").unwrap())
    );
    assert_ne!(namespace, std::fs::read_link("/proc/1/ns/mnt").unwrap());
    let world = World::new();
    let path = modules(&world, 1).remove(0);
    assert!(
        Command::new("/usr/bin/mount")
            .arg("--bind")
            .arg(&path)
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let result = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    assert!(
        Command::new("/usr/bin/umount")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    assert!(result.is_err());
    assert!(world.old.exists() && !world.new.exists());

    // A whole-checkout bind retarget also retains its original v3 contract.
    // Its source data never physically moves, so v5 must not admit this graph.
    let mounted = World::new();
    modules(&mounted, 1);
    let backing = mounted.old.with_file_name("submodule-bind-backing");
    let fstab = mounted.old.with_file_name("submodule-bind-fstab");
    std::fs::rename(&mounted.old, &backing).unwrap();
    std::fs::create_dir(&mounted.old).unwrap();
    std::fs::write(
        &fstab,
        format!(
            "{} {} none bind,nofail 0 0\n",
            backing.display(),
            mounted.old.display()
        ),
    )
    .unwrap();
    for (source, target) in [
        (&backing, mounted.old.as_path()),
        (&fstab, Path::new("/etc/fstab")),
    ] {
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
    let refused = mounted
        .registry
        .relocate_prepare(mounted.request.clone(), &mounted.caller);
    for target in [&mounted.old, &PathBuf::from("/etc/fstab")] {
        assert!(
            Command::new("/usr/bin/umount")
                .arg(target)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::remove_dir(&mounted.old).unwrap();
    std::fs::rename(&backing, &mounted.old).unwrap();
    let refused = refused.unwrap_err();
    assert!(refused.message.contains("nested Git"), "{refused:?}");
    assert!(mounted.old.exists() && !mounted.new.exists());
}

#[test]
#[ignore = "root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_contained_gitlinks_refuse_untracked_external_ambiguous_and_live_interests() {
    for case in [
        "independent",
        "untracked",
        "external-marker",
        "symlink-marker",
        "admin-symlink",
        "external-worktree",
        "alternates",
        "other-worktree",
        "registered-nested",
        "live-reader",
        "live-admin",
        "git-lock",
        "unresolved-link",
    ] {
        let world = World::new();
        let paths = modules(&world, 1);
        let module = &paths[0];
        let admin = PathBuf::from(git(module, &["rev-parse", "--absolute-git-dir"]));
        let mut child = None;
        match case {
            "independent" => {
                let nested = world.old.join("independent");
                std::fs::create_dir(&nested).unwrap();
                own(&nested);
                git(&nested, &["init", "-q", "-b", "main"]);
                git(
                    &nested,
                    &["commit", "--allow-empty", "-qm", "separate repository"],
                );
            }
            "untracked" => {
                git(&world.old, &["rm", "--cached", "deps/module-0"]);
            }
            "external-marker" => {
                write_owned(
                    module.join(".git"),
                    format!(
                        "gitdir: {}\n",
                        world
                            .old
                            .with_file_name("fixture-module-origin/.git")
                            .display()
                    ),
                );
            }
            "symlink-marker" => {
                let bytes = std::fs::read(module.join(".git")).unwrap();
                let saved = world.old.with_file_name("saved-marker");
                write_owned(&saved, bytes);
                std::fs::remove_file(module.join(".git")).unwrap();
                std::os::unix::fs::symlink(saved, module.join(".git")).unwrap();
            }
            "admin-symlink" => {
                let outside = world.old.with_file_name("external-private-admin");
                std::fs::rename(&admin, &outside).unwrap();
                std::os::unix::fs::symlink(&outside, &admin).unwrap();
            }
            "external-worktree" => {
                git(
                    module,
                    &[
                        "config",
                        "core.worktree",
                        world
                            .old
                            .with_file_name("fixture-module-origin")
                            .to_str()
                            .unwrap(),
                    ],
                );
            }
            "alternates" => {
                write_owned(
                    admin.join("objects/info/alternates"),
                    format!(
                        "{}\n",
                        world
                            .old
                            .with_file_name("fixture-module-origin/.git/objects")
                            .display()
                    ),
                );
            }
            "other-worktree" => {
                let other = world.old.with_file_name("outside-module-checkout");
                git(
                    module,
                    &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
                );
            }
            "registered-nested" => {
                let nested = world.old.join("registered-independent");
                std::fs::create_dir(&nested).unwrap();
                own(&nested);
                git(&nested, &["init", "-q", "-b", "main"]);
                git(
                    &nested,
                    &["commit", "--allow-empty", "-qm", "registered repository"],
                );
                world
                    .registry
                    .register(&nested, world.caller.uid, world.caller.gid)
                    .unwrap();
            }
            "live-reader" | "live-admin" => {
                child = Some(
                    Command::new("/usr/bin/sleep")
                        .arg("60")
                        .current_dir(if case == "live-admin" { &admin } else { module })
                        .spawn()
                        .unwrap(),
                );
            }
            "git-lock" => {
                write_owned(admin.join("index.lock"), b"in-use\n");
            }
            "unresolved-link" => {
                let head = git(module, &["rev-parse", "HEAD"]);
                git(
                    &world.old,
                    &["update-index", "--force-remove", "deps/module-0"],
                );
                let input =
                    format!("160000 {head} 1\tdeps/module-0\n160000 {head} 2\tdeps/module-0\n");
                let owner = caller();
                let mut process = Command::new("/usr/bin/setpriv")
                    .args([
                        format!("--reuid={}", owner.uid),
                        format!("--regid={}", owner.gid),
                    ])
                    .args(["--init-groups", "--reset-env", "--", "/usr/bin/git", "-C"])
                    .arg(&world.old)
                    .args(["update-index", "--index-info"])
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                use std::io::Write;
                process
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.as_bytes())
                    .unwrap();
                assert!(process.wait().unwrap().success());
            }
            _ => unreachable!(),
        }
        let result = world
            .registry
            .relocate_prepare(world.request.clone(), &world.caller);
        if let Some(mut child) = child {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(
            result.is_err(),
            "unsafe contained-submodule case was accepted: {case}"
        );
        assert!(
            world.old.exists() && !world.new.exists(),
            "a refusal must preserve both paths: {case}"
        );
        let count = world
            .database
            .read(|connection| {
                connection
                    .query_row("SELECT count(*) FROM repository_relocations", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .map_err(DatabaseError::from)
            })
            .unwrap();
        assert_eq!(count, 0, "a refusal must not reserve a move: {case}");
    }
}

#[test]
#[ignore = "root driver with explicit non-root Git/PostgreSQL fixture UID/GID"]
fn real_contained_gitlink_verify_rejects_payload_admin_mode_and_native_drift() {
    for case in [
        "dirty",
        "ignored",
        "mode",
        "head",
        "admin",
        "pointer",
        "registered-late",
        "reader-late",
    ] {
        let world = World::new();
        let paths = modules(&world, 1);
        let module = &paths[0];
        let prepared = world.prepare();
        std::fs::rename(&world.old, &world.new).unwrap();
        let target = world.new.join(module.strip_prefix(&world.old).unwrap());
        let mut child = None;
        match case {
            "dirty" => write_owned(target.join("payload.txt"), b"changed after prepare"),
            "ignored" => write_owned(target.join("ignored/cache.bin"), b"changed ignored bytes"),
            "mode" => {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    target.join("payload.txt"),
                    std::fs::Permissions::from_mode(0o644),
                )
                .unwrap();
            }
            "head" => {
                git(
                    &target,
                    &["commit", "--allow-empty", "-qm", "unexpected module HEAD"],
                );
            }
            "admin" => {
                let admin = PathBuf::from(git(&target, &["rev-parse", "--absolute-git-dir"]));
                write_owned(admin.join("config"),b"[core]\nrepositoryformatversion=0\nworktree=../../../../deps/module-0\n[alias]\nchanged=true\n");
            }
            "pointer" => write_owned(
                target.join(".git"),
                b"gitdir: ../../.git/modules/unrelated\n",
            ),
            "registered-late" => {
                let nested = world.new.join("registered-after-prepare");
                std::fs::create_dir(&nested).unwrap();
                own(&nested);
                git(&nested, &["init", "-q", "-b", "main"]);
                git(
                    &nested,
                    &["commit", "--allow-empty", "-qm", "new independent interest"],
                );
                let refused = world
                    .registry
                    .register(&nested, world.caller.uid, world.caller.gid)
                    .unwrap_err();
                assert!(
                    refused.message.contains("reserved"),
                    "pending parent relocation retains its registration fence"
                );
            }
            "reader-late" => {
                child = Some(
                    Command::new("/usr/bin/sleep")
                        .arg("60")
                        .current_dir(&target)
                        .spawn()
                        .unwrap(),
                );
            }
            _ => unreachable!(),
        }
        let result = world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller);
        if let Some(mut child) = child {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(result.is_err(), "changed submodule was accepted: {case}");
        assert!(world.new.exists() && !world.old.exists());
    }
}

#[test]
#[ignore = "root driver with explicit non-root Git/PostgreSQL fixture UID/GID; /dev/shm on a separate device"]
fn real_contained_gitlinks_do_not_acquire_cross_device_retirement_support() {
    let mut world = World::new();
    modules(&world, 1);
    let destination = tempfile::tempdir_in("/dev/shm").unwrap();
    own(destination.path());
    assert_ne!(
        std::fs::metadata(&world.old).unwrap().dev(),
        std::fs::metadata(destination.path()).unwrap().dev()
    );
    world.new = destination.path().join("not-copied");
    world.request.new_path = world.new.to_string_lossy().into_owned();
    world.database.transaction(|connection|{connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','copy-destination','source','Destination',$1)",[destination.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    let result = world
        .registry
        .relocate_prepare(world.request.clone(), &world.caller);
    assert!(result.is_err());
    assert!(world.old.exists() && !world.new.exists());
    assert_eq!(
        std::fs::read_dir(destination.path()).unwrap().count(),
        0,
        "a refused submodule copy must not leave transfer custody"
    );
}

pub(super) fn move_private_in_linked(world: &World, old: &Path, registered: &RegisteredRepository) {
    let source = world.old.with_file_name("linked-module-origin");
    std::fs::create_dir(&source).unwrap();
    own(&source);
    git(&source, &["init", "-q", "-b", "main"]);
    write_owned(source.join("input.txt"), "saved module input\n");
    git(&source, &["add", "input.txt"]);
    git(&source, &["commit", "-qm", "module input"]);
    git(
        old,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &format!("file://{}", source.display()),
            "engine",
        ],
    );
    write_owned(old.join("engine/input.txt"), "unique dirty module input\n");
    write_owned(
        old.join("engine/notes.txt"),
        "unique untracked module input\n",
    );
    let new = old
        .with_file_name("another-nesting")
        .join("linked-plus-module");
    std::fs::create_dir(new.parent().unwrap()).unwrap();
    own(new.parent().unwrap());
    let module = old.join("engine");
    let admin = PathBuf::from(git(&module, &["rev-parse", "--absolute-git-dir"]));
    let marker_identity = std::fs::metadata(module.join(".git")).unwrap().ino();
    let config_identity = std::fs::metadata(admin.join("config")).unwrap().ino();
    let marker = std::fs::read_to_string(module.join(".git")).unwrap();
    let cfg = std::fs::read_to_string(admin.join("config")).unwrap();
    let before = git(&module, &["status", "--short"]);
    let head = git(&module, &["rev-parse", "HEAD"]);
    let prior = git(&module, &["config", "--local", "--get", "core.worktree"]);
    let key = "private-module-move";
    let mut request = world.request.clone();
    request.old_path = old.to_string_lossy().into();
    request.new_path = new.to_string_lossy().into();
    request.worktree_id = registered.worktree_id.clone();
    request.idempotency_key = key.into();
    request.expected_checkout_revision=world.database.read(|c|c.query_row("SELECT revision FROM project_checkouts WHERE project_id='p-relocation' AND worktree_id=$1", [&registered.worktree_id],|r|r.get(0)).map_err(DatabaseError::from)).unwrap();
    assert!(
        world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .is_err()
    );
    request.linked_private_submodule = Some("engine".into());
    let prepared = world
        .registry
        .relocate_prepare(request.clone(), &world.caller)
        .unwrap();
    let reference = World::reference(&prepared);
    std::fs::rename(old, &new).unwrap();
    git(&world.old, &["worktree", "repair", new.to_str().unwrap()]);
    let moved = new.join("engine");
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    let updated = cfg.replace(
        &format!("\tworktree = {prior}\n"),
        &format!("\tworktree = {}\n", moved.display()),
    );
    assert_ne!(updated, cfg);
    write_owned(moved.join(".git"), format!("gitdir: {}\n", admin.display()));
    write_owned(
        admin.join("config"),
        format!("{updated}\n[alias]\nchanged = true\n"),
    );
    assert!(
        world
            .registry
            .relocate_verify(reference.clone(), &world.caller)
            .is_err()
    );
    write_owned(admin.join("config"), updated);
    let valid = world
        .registry
        .relocate_verify(reference.clone(), &world.caller)
        .unwrap();
    assert_eq!(valid.state, "verified");
    let done = world
        .registry
        .relocate_commit(reference, &world.caller)
        .unwrap();
    assert_eq!(done.state, "committed");
    assert_eq!(git(&moved, &["status", "--short"]), before);
    assert_eq!(git(&moved, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::metadata(moved.join(".git")).unwrap().ino(),
        marker_identity
    );
    assert_eq!(
        std::fs::metadata(admin.join("config")).unwrap().ino(),
        config_identity
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("input.txt")).unwrap(),
        "unique dirty module input\n"
    );
    assert!(marker.starts_with("gitdir: "));
    assert!(!old.exists());
}
