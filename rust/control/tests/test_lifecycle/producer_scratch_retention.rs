// Included in the ordinary lifecycle integration suite to reuse the terminal report, authority and retention fixtures.
#[test]
#[ignore = "requires root process visibility and an explicit non-root PostgreSQL fixture identity"]
fn retire_reviewed_terminal_producer_directory_requires_complete_native_and_filesystem_proof() {
    use devcoordinator2_api::params::{
        RetireAgedCurrentScratch, ReviewedScratchDirectory, ScratchDirectoryIdentity,
    };
    use devcoordinator2_api::results::AgedCurrentScratchStatus as Status;
    use serde::Serialize;
    use std::os::unix::fs::MetadataExt;

    struct RetentionClock(AtomicU64);
    impl Clock for RetentionClock {
        fn now_utc(&self) -> OffsetDateTime {
            match self.0.load(Ordering::Acquire) {
                0 => datetime!(2026-09-03 23:59:58 UTC),
                1 => datetime!(2026-09-04 00:00:04 UTC),
                _ => datetime!(2026-12-04 00:00 UTC),
            }
        }
    }
    let uid: u32 = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
        .unwrap()
        .parse()
        .unwrap();
    let gid: u32 = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
        .unwrap()
        .parse()
        .unwrap();
    let clock = Arc::new(RetentionClock(AtomicU64::new(0)));
    let world =
        LifecycleWorld::with_docker_clock_as(Arc::new(FixtureDocker), clock.clone(), uid, gid);
    let registration = Registry::new(world.database.clone())
        .register(&world.worktree, uid, gid)
        .unwrap();
    let config = world.worktree.join(".devcoordinator.toml");
    let previous = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        previous.replace(
            r#"command=["true"]"#,
            r#"command=[".venv/bin/python","-m","pytest","tests/test_cases.py"]"#,
        ),
    )
    .unwrap();
    let source = world.worktree.join("tests");
    std::fs::create_dir(&source).unwrap();
    let producer = source.join("conftest.py");
    std::fs::write(
        &producer,
        b"import tempfile\n_TMP = tempfile.mkdtemp(prefix=\"airfoilfoam-tests-\")\n",
    )
    .unwrap();
    let first = world.start();
    clock.0.store(1, Ordering::Release);
    world.systemd.finish(&first.unit);
    world.wait_status(TestStatus::Passed);
    clock.0.store(2, Ordering::Release);
    let current = world.worktree.join(".devcoordinator/test/current");
    let scratch = current.join("scratch");
    let name = "airfoilfoam-tests-1abc2_xy";
    let tree = scratch.join(name);
    let jobs = tree.join("jobs");
    let written = jobs.join("generated-case");
    let peer = jobs.join("second-name");
    let link = jobs.join("latest-case");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(&written, b"temporary test output").unwrap();
    std::fs::hard_link(&written, &peer).unwrap();
    std::os::unix::fs::symlink(&written, &link).unwrap();
    let retained = scratch.join("unrelated-user-input");
    std::fs::write(&retained, b"keep me").unwrap();
    for p in [&source, &producer, &tree, &jobs, &written, &link] {
        assert!(
            std::process::Command::new("chown")
                .args(["-h", &format!("{uid}:{gid}")])
                .arg(p)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("touch")
                .args(["-h", "-d", "2026-09-04T00:00:00Z"])
                .arg(p)
                .status()
                .unwrap()
                .success()
        );
    }
    let hash = |p: &Path| lower_hex(&Sha256::digest(std::fs::read(p).unwrap()));
    let identity = |p: &Path| {
        let m = std::fs::metadata(p).unwrap();
        ScratchDirectoryIdentity {
            device: m.dev(),
            inode: m.ino(),
        }
    };
    let mut seq = 0_u64;
    let mut assessment = |root: &Path| {
        // Independent producer-side wire encoding, including every individual hardlink name.
        #[derive(Serialize)]
        struct Fields {
            dev: u64,
            ino: u64,
            mode: u32,
            uid: u32,
            gid: u32,
            nlink: u64,
            size: u64,
            mtime_ns: String,
            ctime_ns: String,
            content: String,
        }
        let mut paths = vec![root.to_owned()];
        let mut index = 0;
        while index < paths.len() {
            let path = &paths[index];
            if std::fs::symlink_metadata(path).unwrap().is_dir() {
                let children = std::fs::read_dir(path)
                    .unwrap()
                    .map(|p| p.unwrap().path())
                    .collect::<Vec<_>>();
                paths.extend(children)
            }
            index += 1;
        }
        paths.sort_by_key(|p| p.strip_prefix(root).unwrap().as_os_str().to_owned());
        let mut seal = Sha256::new();
        let mut size = 0;
        for path in paths {
            let m = std::fs::symlink_metadata(&path).unwrap();
            let rel = path.strip_prefix(root).unwrap().to_str().unwrap();
            let content = if m.is_file() {
                size += m.len();
                hash(&path)
            } else if m.is_symlink() {
                std::fs::read_link(&path)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string()
            } else {
                String::new()
            };
            let ns = |s: i64, n: i64| (i128::from(s) * 1_000_000_000 + i128::from(n)).to_string();
            let fields = Fields {
                dev: m.dev(),
                ino: m.ino(),
                mode: m.mode(),
                uid: m.uid(),
                gid: m.gid(),
                nlink: m.nlink(),
                size: m.len(),
                mtime_ns: ns(m.mtime(), m.mtime_nsec()),
                ctime_ns: if rel.is_empty() {
                    String::new()
                } else {
                    ns(m.ctime(), m.ctime_nsec())
                },
                content,
            };
            seal.update(serde_json::to_vec(&(rel, fields)).unwrap());
            seal.update(b"\n");
        }
        let m = identity(root);
        seq += 1;
        let id = format!("review-fixture-{seq}");
        let name = root.file_name().unwrap().to_str().unwrap();
        let sealed_plan: serde_json::Value =
            serde_json::from_slice(&std::fs::read(current.join("check-plan.json")).unwrap()).unwrap();
        let body = serde_json::json!({"kind":"terminal_pytest_scratch_tree_v1","worktree_id":registration.worktree_id,"run_id":first.run_id,"name":name,"origin":sealed_plan["worktree_root"],
            "plan_sha256":hash(&current.join("check-plan.json")),"report_sha256":hash(&current.join("check-report.json")),"summary_sha256":hash(&current.join("summary.json")),"conftest_sha256":hash(&producer),"manifest_sha256":lower_hex(&seal.finalize()),"user_consent_source":format!("fixture#user-message-sha256-{}","b".repeat(64)),"device":m.device,"inode":m.inode,"logical_bytes":size});
        let title = format!(
            "Verify terminal scratch directory {name} for {}",
            registration.worktree_id
        );
        world.database.transaction(|db| { db.execute("INSERT INTO decisions(repository_id,decision_id,seq,aspect,title,body,technical_note,created_at,created_by) VALUES($1,$2,$3,'data',$4,'Reviewed exact fixture producer output',$5,'t','fixture')",devcoordinator2_control::database::params![registration.repository_id,id,seq as i64,title,body.to_string()])?;Ok(()) }).unwrap();
        RetireAgedCurrentScratch {
            path: world.worktree.to_str().unwrap().into(),
            run_id: first.run_id.clone(),
            worktree: identity(&world.worktree),
            scratch: identity(&scratch),
            summary_sha256: hash(&current.join("summary.json")),
            finished_before_ms: u64::MAX,
            files: Vec::new(),
            directory: Some(ReviewedScratchDirectory {
                name: name.into(),
                decision_id: id,
            }),
        }
    };
    let run = |request| {
        let report = world
            .lifecycle
            .retire_aged_current_scratch(request)
            .unwrap();
        assert!(report.files.is_empty() && report.recovery_directory.is_none());
        report.directory.unwrap()
    };
    let mut request = assessment(&tree);
    request.directory.as_mut().unwrap().decision_id = "unknown".into();
    assert_eq!(run(request).status, Status::Unverified);
    // Even an exact digest of an impossible timeline cannot grant disposal.
    let report_path = current.join("check-report.json");
    let bytes = std::fs::read(&report_path).unwrap();
    let mut invalid: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    invalid["finished_at"] = "2026-09-04T00:00:05Z".into();
    std::fs::write(&report_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert_eq!(run(assessment(&tree)).status, Status::Unverified);
    assert!(written.is_file());
    std::fs::write(&report_path, bytes).unwrap();
    let old = assessment(&tree);
    std::fs::write(jobs.join("new-input"), b"new user file").unwrap();
    assert_eq!(run(old).status, Status::Unverified);
    assert!(written.is_file());
    std::fs::remove_file(jobs.join("new-input")).unwrap();
    let external = scratch.join("external-link");
    std::fs::hard_link(&written, &external).unwrap();
    assert_eq!(run(assessment(&tree)).status, Status::Unverified);
    std::fs::remove_file(external).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&retained, &link).unwrap();
    let reset_link = || {
        assert!(
            std::process::Command::new("chown")
                .args(["-h", &format!("{uid}:{gid}")])
                .arg(&link)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("touch")
                .args(["-h", "-d", "2026-09-04T00:00:00Z"])
                .arg(&link)
                .status()
                .unwrap()
                .success()
        );
    };
    reset_link();
    assert_eq!(run(assessment(&tree)).status, Status::Unverified);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&written, &link).unwrap();
    reset_link();
    let protected = serde_json::json!({"artifact":{"protected":true},"locator":{"type":"evidence","worktree":world.worktree,"run_id":first.run_id,"leaf":"run"}});
    world.database.transaction(|db| { db.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES('sa-pinned-tree-run',$1,'evidence',1,$2,1)",devcoordinator2_control::database::params![registration.repository_id,protected.to_string()])?; Ok(()) }).unwrap();
    let last = assessment(&tree);
    assert_eq!(run(last.clone()).status, Status::Protected);
    world
        .database
        .transaction(|db| {
            db.execute(
                "DELETE FROM storage_artifacts WHERE artifact_id='sa-pinned-tree-run'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let result = run(last.clone());
    assert_eq!(result.status, Status::Retired);
    assert_eq!(result.retired_bytes, 42);
    assert!(!tree.exists());
    assert_eq!(std::fs::read(&retained).unwrap(), b"keep me");
    assert_eq!(run(last).status, Status::Missing);
    let output = std::process::Command::new("id")
        .args(["-nu", &uid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let pytest = scratch.join(format!(
        "pytest-of-{}",
        std::str::from_utf8(&output.stdout).unwrap().trim()
    ));
    let pytest_run = pytest.join("pytest-0");
    let pytest_current = pytest.join("pytest-current");
    std::fs::create_dir_all(&pytest_run).unwrap();
    std::os::unix::fs::symlink(&pytest_run, &pytest_current).unwrap();
    for dir in [&pytest, &pytest_run] {
        std::os::unix::fs::chown(dir, Some(uid), Some(gid)).unwrap();
    }
    assert!(
        std::process::Command::new("chown")
            .args(["-h", &format!("{uid}:{gid}")])
            .arg(&pytest_current)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        run(assessment(&pytest)).status,
        Status::Unverified,
        "a link created after the run is retained even after review"
    );
    assert!(
        std::process::Command::new("touch")
            .args(["-h", "-d", "2026-09-04T00:00:00Z"])
            .arg(&pytest_current)
            .status()
            .unwrap()
            .success()
    );
    // A surviving run plan can name its original checkout after relocation. The alias
    // and the committed receipt must describe exactly the same physical move.
    let origin = world.worktree.with_file_name("historical-pytest-checkout");
    let other = world.worktree.with_file_name("foreign-pytest-checkout");
    let plan_path = current.join("check-plan.json");
    let mut sealed_plan: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&plan_path).unwrap()).unwrap();
    sealed_plan["worktree_root"] = serde_json::json!(origin);
    sealed_plan["current_dir"] = serde_json::json!(origin.join(".devcoordinator/test/current"));
    sealed_plan["log_dir"] = serde_json::json!(origin.join(".devcoordinator/test/logs/runs").join(&first.run_id));
    std::fs::write(&plan_path, serde_json::to_vec(&sealed_plan).unwrap()).unwrap();
    world.database.transaction(|db| {
        db.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by)
            VALUES('source-moves','Source moves','source-moves','t','t','fixture')", [])?;
        db.execute("INSERT INTO repository_relocations(relocation_id,project_id,repository_id,worktree_id,old_path,new_path,moves_repository_root,idempotency_key,request_json,fingerprint,native_json,state,checkout_revision,actor_uid,prepared_at,verified_at,committed_at)
            VALUES('scratch-source-move','source-moves',$1,$2,$3,$4,false,'scratch-source-move','{}',repeat('a',64),'{}','committed',2,1000,'t','t','t')",
            devcoordinator2_control::database::params![registration.repository_id,registration.worktree_id,other.to_str().unwrap(),world.worktree.to_str().unwrap()])?;
        db.execute("INSERT INTO registry_path_aliases(old_path,repository_id,worktree_id,new_path,relocation_id,created_at)
            VALUES($1,$2,$3,$4,'scratch-source-move','t')",
            devcoordinator2_control::database::params![origin.to_str().unwrap(),registration.repository_id,registration.worktree_id,world.worktree.to_str().unwrap()])?;
        Ok(())
    }).unwrap();
    assert_eq!(run(assessment(&pytest)).status, Status::Unverified, "a foreign relocation receipt must preserve scratch");
    assert!(pytest_current.is_symlink() && pytest_run.is_dir());
    world.database.transaction(|db| {
        db.execute("UPDATE repository_relocations SET old_path=$1 WHERE relocation_id='scratch-source-move'",
            [origin.to_str().unwrap()])?;
        Ok(())
    }).unwrap();
    let pytest_request = assessment(&pytest);
    let status = run(pytest_request);
    assert_eq!(status.status, Status::Retired);
    assert!(!pytest.exists());
    assert!(producer.is_file());
    assert!(current.join("check-plan.json").is_file());
}
