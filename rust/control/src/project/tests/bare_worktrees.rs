use super::*;
use serde_json::json;
use std::os::unix::fs::symlink;

#[test]
fn accounting_preserves_bare_stores_without_native_execution_or_cleanup() {
    let mut f = Fixture::new();
    f.config.edge_uid = Some(caller().uid);
    initialize(&f.repository);
    f.database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let root = f._temporary.path();
    let registry = Registry::new(f.database.clone());
    let ordinary = registry
        .register(&f.repository, caller().uid, caller().gid)
        .unwrap();
    let service = ProjectService::new(f.database.clone(), registry.clone());
    let mut inputs = Vec::new();
    let mut retained = Vec::new();
    for name in ["north", "south"] {
        let store = root.join(format!("{name}.git"));
        let lookup = root.join(format!("old-{name}"));
        let checkout = root.join(name);
        git(
            root,
            &[
                "clone",
                "-q",
                "--bare",
                "--no-hardlinks",
                f.repository.to_str().unwrap(),
                store.to_str().unwrap(),
            ],
        );
        git(
            &store,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                lookup.to_str().unwrap(),
            ],
        );
        fs::rename(&lookup, &checkout).unwrap();
        symlink(&checkout, &lookup).unwrap();
        assert_eq!(git(&store, &["rev-parse", "--is-bare-repository"]), "true");
        assert!(
            registry
                .register(&checkout, caller().uid, caller().gid)
                .is_err()
        );
        fs::write(checkout.join("private-work.txt"), b"keep original bytes").unwrap();
        // Force several cursor turns without depending on filesystem speed.
        // The stores and the working copies have different allocations.
        let files = checkout.join("payload");
        fs::create_dir(&files).unwrap();
        for index in 0..2_000 {
            fs::write(files.join(format!("item-{index}")), b"local data").unwrap();
        }
        inputs.push(json!({"path":checkout, "original_path":lookup}));
        retained.push((
            fs::read(store.join("config")).unwrap(),
            fs::read(checkout.join(".git")).unwrap(),
            store,
        ));
    }
    let request = json!({
        "expected_revision":0, "name":"Custody", "slug":"custody",
        "roots":[{"kind":"source","label":"Managed","path":root}],
        "repositories":[source(&ordinary.repository_id,&[&ordinary.repository_id])],
        "bare_worktrees":inputs
    });
    let configuration: api::Configure = serde_json::from_value(request).unwrap();
    let mut invalid = configuration.clone();
    invalid.bare_worktrees[0].original_path = Some(f.repository.to_str().unwrap().to_owned());
    assert!(service.configure(invalid, &caller()).is_err());
    let configured = service.configure(configuration.clone(), &caller()).unwrap();
    let project = configured.project.project_id.clone();
    let bytes = |path: &Path| crate::storage::fs::measure(path).unwrap().bytes;
    assert_eq!(configured.bare_worktrees.len(), inputs.len());
    for row in &configured.bare_worktrees {
        assert_eq!(row.allocated_bytes, Some(bytes(Path::new(&row.path))));
        assert_eq!(
            row.git_store_bytes,
            Some(bytes(Path::new(&row.git_common_dir)))
        );
    }
    for turn in 0..2 {
        if turn == 1 {
            git(
                Path::new(inputs[0]["path"].as_str().unwrap()),
                &["commit", "--allow-empty", "-qm", "advance linked branch"],
            );
        }
        let service = ProjectService::new(f.database.clone(), registry.clone());
        drain(&service, &project, &format!("refresh-bare-{turn}"));
        let status = service
            .status(
                api::Reference {
                    project_id: project.clone(),
                },
                &caller(),
            )
            .unwrap();
        assert_eq!(status.repositories.len(), 1);
        assert_eq!(
            status.repositories[0].primary_checkout_id.as_deref(),
            Some(ordinary.worktree_id.as_str())
        );
        assert_eq!(status.checkouts.len(), 1);
        assert_eq!(status.project.bare_worktree_count, 2);
        let total = std::iter::once(f.repository.as_path())
            .chain(
                inputs
                    .iter()
                    .map(|v| Path::new(v["path"].as_str().unwrap())),
            )
            .chain(retained.iter().map(|(_, _, store)| store.as_path()))
            .map(|path| crate::storage::fs::measure(path).unwrap().bytes)
            .sum();
        assert_eq!(status.storage.allocated_bytes, Some(total));
        let snapshot = serde_json::to_value(&status).unwrap();
        let observations = snapshot["bare_worktrees"].as_array().unwrap();
        assert_eq!(observations.len(), 2);
        for (input, (config, pointer, store)) in inputs.iter().zip(&retained) {
            let path = Path::new(input["path"].as_str().unwrap());
            let lookup = Path::new(input["original_path"].as_str().unwrap());
            let row = observations
                .iter()
                .find(|row| row["path"] == input["path"])
                .unwrap();
            assert_eq!(row["original_path"], input["original_path"]);
            assert_eq!(row["git_common_dir"], json!(store));
            assert_eq!(row["head"], git(path, &["rev-parse", "HEAD"]));
            assert_eq!(row["branch"], git(path, &["branch", "--show-current"]));
            assert_eq!(row["allocated_bytes"].as_u64(), Some(bytes(path)));
            assert_eq!(row["git_store_bytes"].as_u64(), Some(bytes(store)));
            assert!(row.get("worktree_id").is_none() && row.get("repository_id").is_none());
            assert_eq!(fs::read(store.join("config")).unwrap(), *config);
            assert_eq!(fs::read(path.join(".git")).unwrap(), *pointer);
            assert_eq!(
                fs::read(lookup.join("private-work.txt")).unwrap(),
                b"keep original bytes"
            );
            assert!(registry.register(path, caller().uid, caller().gid).is_err());
            assert!(
                registry
                    .register(lookup, caller().uid, caller().gid)
                    .is_err()
            );
        }
    }
    // A special file stops just that scan. Replace its old byte count with
    // unknown while keeping the verified identity and the independent size.
    let path = Path::new(inputs[0]["path"].as_str().unwrap());
    let store = &retained[0].2;
    for (blocked, key) in [(path, "copy-size"), (store.as_path(), "store-size")] {
        let pipe = blocked.join("active.pipe");
        let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is NUL-terminated and lives through this call in the private fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        drain(&service, &project, key);
        let status = service.status(reference(&project), &caller()).unwrap();
        let row = &status.bare_worktrees[0];
        assert!(row.error.is_none());
        assert_eq!(row.head, git(path, &["rev-parse", "HEAD"]));
        assert_eq!(row.allocated_bytes, (blocked != path).then(|| bytes(path)));
        assert_eq!(
            row.git_store_bytes,
            (blocked != store).then(|| bytes(store))
        );
        assert!(status.storage.allocated_bytes.is_none());
        assert_eq!(status.storage.source_bytes.is_none(), blocked == path);
        assert_eq!(status.storage.shared_bytes.is_none(), blocked == store);
        assert_eq!(status.storage.unmeasured_count, 1);
        fs::remove_file(pipe).unwrap();
    }
    drain(&service, &project, "sizes-restored");
    let recovered = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(recovered.storage.unmeasured_count, 0);
    assert_eq!(
        recovered.bare_worktrees[0].allocated_bytes,
        Some(bytes(path))
    );
    assert_eq!(
        recovered.bare_worktrees[0].git_store_bytes,
        Some(bytes(store))
    );

    let mut omitted = configuration.clone();
    omitted.project_id = Some(project.clone());
    omitted.expected_revision = configured.revision;
    omitted.bare_worktrees.clear();
    let retained = service.configure(omitted, &caller()).unwrap();
    assert_eq!(retained.bare_worktrees.len(), 2);

    // A changed original lookup must keep the previous observation and a
    // visible hold. Never reassign it to the replacement at this pathname.
    let lookup = Path::new(inputs[0]["original_path"].as_str().unwrap());
    fs::remove_file(lookup).unwrap();
    symlink(&f.repository, lookup).unwrap();
    let partial = drain_refresh(&service, &project, "redirected-original");
    assert_eq!(partial.state, "partial");
    let unavailable = service.status(reference(&project), &caller()).unwrap();
    assert!(unavailable.bare_worktrees[0].error.is_some());
    assert!(unavailable.bare_worktrees[0].allocated_bytes.is_none());
    assert!(unavailable.bare_worktrees[0].git_store_bytes.is_none());
    assert_eq!(
        unavailable.bare_worktrees[0].head,
        retained.bare_worktrees[0].head
    );
    assert!(unavailable.storage.allocated_bytes.is_none());
    assert!(unavailable.bare_worktrees[1].error.is_none());
    fs::remove_file(lookup).unwrap();
    symlink(inputs[0]["path"].as_str().unwrap(), lookup).unwrap();
    drain(&service, &project, "restored-original");
    let restored = service.status(reference(&project), &caller()).unwrap();
    assert!(restored.bare_worktrees.iter().all(|w| w.error.is_none()));

    // Count two linked copies of the same store separately and their store
    // exactly once. A detached head remains a detached head.
    let extra = root.join("detached");
    git(
        Path::new(&restored.bare_worktrees[0].git_common_dir),
        &["worktree", "add", "-q", "--detach", extra.to_str().unwrap()],
    );
    let mut additional = configuration;
    additional.project_id = Some(project.clone());
    additional.expected_revision = restored.revision;
    additional.bare_worktrees = vec![api::BareWorktreeInput {
        path: extra.to_str().unwrap().into(),
        original_path: None,
    }];
    service.configure(additional, &caller()).unwrap();
    drain(&service, &project, "shared-store");
    let shared = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(shared.bare_worktrees.len(), 3);
    assert_eq!(shared.project.checkout_count, 1);
    assert!(shared.bare_worktrees[0].branch.is_none());
    assert_eq!(
        shared.bare_worktrees[0].git_common_dir,
        shared.bare_worktrees[1].git_common_dir
    );
    let expected = [
        f.repository.as_path(),
        Path::new(&shared.bare_worktrees[0].git_common_dir),
        Path::new(&shared.bare_worktrees[2].git_common_dir),
    ]
    .into_iter()
    .chain(shared.bare_worktrees.iter().map(|w| Path::new(&w.path)))
    .map(|path| crate::storage::fs::measure(path).unwrap().bytes)
    .sum();
    assert_eq!(shared.storage.allocated_bytes, Some(expected));

    f.database.transaction(|c|{
        c.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('viewer','viewer@example.invalid',0,'t','fixture')",[])?;
        c.execute("INSERT INTO observed_deployments(observed_deployment_id,repository_id,name,native_project,state,health,source,evidence_json,observed_at,imported_at) VALUES('published',$1,'Published','published','running','healthy','compose','{}','t','t')",[&ordinary.repository_id])?;
        c.execute("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('viewer','published','viewer','t','fixture')",[])?;
        Ok(())
    }).unwrap();
    let publisher: Arc<dyn crate::access::RoutePublisher> =
        Arc::new(|_: &crate::access::RouteAccessSection| Ok(()));
    let service =
        service.with_access(Access::new(&f.config, f.database.clone(), publisher).unwrap());
    let viewer = Caller {
        via_edge: true,
        client_kind: ClientKind::Edge,
        identity: Some("viewer@example.invalid".into()),
        ..caller()
    };
    let visible = service.status(reference(&project), &viewer).unwrap();
    assert_eq!(visible.project.bare_worktree_count, 0);
    assert!(visible.bare_worktrees.is_empty());
    assert_eq!(
        visible.storage.allocated_bytes,
        Some(crate::storage::fs::measure(&f.repository).unwrap().bytes)
    );
    let refresh = |key: &str| api::Refresh {
        project_id: project.clone(),
        idempotency_key: key.into(),
        include_remote: false,
    };
    let public = service
        .refresh(refresh("public-observation"), &viewer)
        .unwrap();
    let admin = service
        .refresh(refresh("owner-observation"), &caller())
        .unwrap();
    assert_ne!(public.job_id, admin.job_id);
    drain(&service, &project, "finish-observations");
    let read = |job_id| {
        service.job(
            api::JobReference {
                project_id: project.clone(),
                job_id,
            },
            &viewer,
        )
    };
    assert!(read(admin.job_id).is_err());
    assert_eq!(read(public.job_id).unwrap().state, "succeeded");
}
