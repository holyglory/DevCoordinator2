//! Optional real-host verification of a historical credential and two reviewed disk-cache pairs.
use super::*;
use devcoordinator2_api::results::TestStatus;
use devcoordinator2_control::test_state::{TestRunStore, initial_summary, terminal_status};
use devcoordinator2_executor_protocol::{ProofKind, ValidationTier};

fn own(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    let st = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    ensure!(!st.is_symlink(), "unexpected link in isolated fixture");
    if st.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            own(&entry.map_err(|e| e.to_string())?.path(), uid, gid)?;
        }
    }
    chown_path(path, uid, gid)
}

fn prepare(
    worktree: &Path,
    uid: u32,
    gid: u32,
    project: &str,
    repository: &str,
    wid: &str,
) -> Result<(Value, std::net::TcpListener), String> {
    let interrupted = false;
    let base = worktree.join(".devcoordinator/test/current");
    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    own(&worktree.join(".devcoordinator"), uid, gid)?;
    let run = "t20260901T000000Z-aabbcc";
    let producer = "ac7f337edb74250438e6926700c4578218f350ec";
    let filename = "database-shared-37a8eec1ce19687d.json";
    let setup = "postgres-setup-37a8eec1ce19687d";
    let cleanup = "postgres-cleanup-37a8eec1ce19687d";
    let mut summary = initial_summary(
        run,
        "all",
        "2026-09-01T00:00:00Z",
        uid,
        "test",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    terminal_status(
        &mut summary,
        if interrupted {
            TestStatus::Cancelled
        } else {
            TestStatus::Passed
        },
        "2026-09-01T00:00:02Z".into(),
        2.0,
        Some(0),
        None,
    );
    let store = TestRunStore;
    let opened = store.open_current(worktree).unwrap().unwrap();
    store.write_summary(&opened, &summary, uid, gid).unwrap();
    store.record_history(worktree, &summary, uid, gid).unwrap();
    let executor = format!("/fixture/releases/{producer}-1-1/release/devcoordinator2-executor");
    let checks = [(setup, "setup"), (cleanup, "cleanup")].map(|(name, phase)| {
        json!({
            "name":name, "tier":"release", "role":"work", "phase":phase, "after":[],
            "requires":[], "invalidates":[], "cwd":".", "env":{}, "completion":"process",
            "on_failure":"continue","produces":[], "command":[executor, "fixture", name]
        })
    });
    let plan = serde_json::from_value(json!({
        "schema":2, "run_id":run, "test":"all", "worktree_root":worktree,
        "current_dir":base, "log_dir":worktree.join(".devcoordinator/test/logs/runs").join(run),
        "fixture_program":executor, "requested_tier":"release", "readiness_eligible":true,
        "proof":"complete","selection":[],"source_digest":"a".repeat(64),"config_digest":"b".repeat(64),
        "reused":{}, "environment_files":{(setup):filename}, "checks":checks
    })).unwrap();
    store.write_plan(&opened, &plan, uid, gid).unwrap();
    let report_checks = [setup, cleanup].map(|name| {
        let running = interrupted && name == cleanup;
        json!({
            "name":name, "tier":"release", "role":"work", "fingerprint":"f".repeat(64),
            "cache_inputs":[], "status":if running {"running"}else{"passed"},
            "failed_diagnostics":0, "started_at":summary.started_at,
            "finished_at":if running {None}else{summary.finished_at.as_ref()},
            "duration_seconds":1.0, "exit":{"code":if running {None}else{Some(0)},"signal":null},
            "artifacts":[], "retained_artifacts":[], "streams":[], "case_count":0,
            "cases":[], "cases_truncated":false
        })
    });
    let count_running = u32::from(interrupted);
    let report = json!({
        "schema":2, "run_id":run, "test":"all", "proof":"complete", "requested_tier":"release",
        "readiness_eligible":true, "selection":[], "status":if interrupted {"running"}else{"passed"},
        "started_at":summary.started_at, "finished_at":if interrupted {None}else{summary.finished_at.as_ref()},
        "duration_seconds":2.0,"source_digest":plan.source_digest,"config_digest":plan.config_digest,
        "source_changed":false,"capacity":devcoordinator2_executor_protocol::CapacityReport::default(),
        "counts":{"pending":0, "running":count_running, "reused":0, "passed":2-count_running,
                  "failed":0, "timed_out":0, "invalidated":0, "not_meaningful":0, "unsafe":0, "cancelled":0},
        "failure_index":[], "failure_index_truncated":false, "checks":report_checks
    });
    fs::write(
        base.join("check-report.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    assert!(store.read_report(&opened).unwrap().is_some());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake = "S".repeat(32);
    let bytes = serde_json::to_vec(&json!({
        "PGHOST":"127.0.0.1", "PGPORT":port.to_string(),
        "PGUSER":"fixture", "PGDATABASE":"fixture", "PGPASSWORD":fake,
        "DATABASE_URL":format!("postgresql://fixture:{fake}@127.0.0.1:{port}/fixture")
    }))
    .unwrap();
    let descriptor = base.join(filename);
    fs::write(&descriptor, &bytes).unwrap();
    fs::set_permissions(&descriptor, fs::Permissions::from_mode(0o600)).unwrap();
    let ids = if interrupted {
        vec!["4".repeat(64)]
    } else {
        Vec::new()
    };
    store.write_containers(&opened, &ids, uid, gid).unwrap();
    own(&worktree.join(".devcoordinator"), uid, gid)?;
    let hash_file = |p: &str| sha256_hex(&fs::read(base.join(p)).unwrap());
    let nanos = |s: i64, n: i64| (i128::from(s) * 1_000_000_000 + i128::from(n)).to_string();
    let st = fs::metadata(&descriptor).unwrap();
    let witness = json!({
        "kind":"expired_postgresql_fixture_disposal", "project_id":project, "repository_id":repository,
        "worktree_id":wid, "run_id":run, "producer_source":producer, "native_scope":"default",
        "terminal_plan_sha256":hash_file("check-plan.json"), "terminal_summary_sha256":hash_file("summary.json"),
        "terminal_report_sha256":hash_file("check-report.json"), "owner_receipt_sha256":hash_file("containers.json"),
        "relative_path":format!(".devcoordinator/test/current/{filename}"), "sha256":hash_file(filename),
        "device":st.dev(), "inode":st.ino(), "size":st.len(), "uid":st.uid(), "gid":st.gid(), "mode":384,
        "mtime_ns":nanos(st.mtime(),st.mtime_nsec()), "ctime_ns":nanos(st.ctime(),st.ctime_nsec()),
        "custody_receipt_sha256":sha256_hex(b"isolated test: digest-only synthetic credential"), "user_consent_source":format!("test:owner#user-message-sha256-{}","b".repeat(64))
    });

    Ok((witness, listener))
}

fn staged_cache(worktree: &Path, fixture: &Path, uid: u32, gid: u32) -> Result<Value, String> {
    let source = fixture.join("real-generated-v8-cache");
    let proof = fs::read(fixture.join("real-v8-shape-v2.json")).map_err(|e| e.to_string())?;
    let result: Value = serde_json::from_slice(&proof).map_err(|e| e.to_string())?;
    ensure!(
        result["modules_executed"] == 0
            && result["files"] == 4
            && result["package_source_and_whole_blob_coverage"] == true
            && result["pairs"]
                .as_array()
                .is_some_and(|pairs| pairs.len() == 2
                    && pairs.iter().all(|p| p["accepted"] == p["segments"])),
        "cache fixture lacks verification for all four original files"
    );
    let scratch = worktree.join(".devcoordinator/test/current/scratch");
    fs::create_dir(&scratch).map_err(|e| e.to_string())?;
    chown_path(&scratch, uid, gid)?;
    let parent = PathBuf::from(format!("v8-compile-cache-{uid}"));
    let arch = parent.join("x64");
    let version = arch.join("11.3.244.8-node.38");
    let mut paths = vec![parent, arch, version.clone()];
    for relative in &paths {
        let p = scratch.join(relative);
        fs::create_dir(&p).map_err(|e| e.to_string())?;
        chown_path(&p, uid, gid)?;
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let mut names = fs::read_dir(source)
        .map_err(|e| e.to_string())?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    names.sort();
    ensure!(names.len() == 4, "expected four cache files");
    let mut expected = BTreeMap::new();
    for pair in result["pairs"].as_array().ok_or("missing pairs")? {
        let map = Path::new(pair["name"].as_str().ok_or("missing verified map name")?);
        ensure!(
            map.components().count() == 1 && map.extension().is_some_and(|s| s == "MAP"),
            "invalid fixture cache basename"
        );
        expected.insert(
            map.to_path_buf(),
            pair["map_sha256"].as_str().ok_or("missing map digest")?,
        );
        expected.insert(
            map.with_extension("BLOB"),
            pair["blob_sha256"]
                .as_str()
                .ok_or("missing bytecode digest")?,
        );
    }
    for src in names {
        let st = fs::symlink_metadata(&src).map_err(|e| e.to_string())?;
        ensure!(
            st.is_file() && st.len() > 0 && st.len() < 2 * 1024 * 1024,
            "unexpected cache fixture input"
        );
        let p = version.join(src.file_name().ok_or("missing cache file name")?);
        let copied = scratch.join(&p);
        fs::copy(&src, &copied).map_err(|e| e.to_string())?;
        let original = fs::read(&src).map_err(|e| e.to_string())?;
        ensure!(
            fs::read(&copied).map_err(|e| e.to_string())? == original,
            "cache copy changed bytes"
        );
        chown_path(&copied, uid, gid)?;
        fs::set_permissions(copied, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        let key = Path::new(src.file_name().unwrap());
        ensure!(
            expected
                .remove(key)
                .is_some_and(|h| h == sha256_hex(&original)),
            "cache content differs from independent verification"
        );
        paths.push(p);
    }
    ensure!(expected.is_empty(), "cache fixture incomplete");
    let mut digest = Sha256::new();
    digest.update(b"devcoordinator-reviewed-v8-cache-v1\0");
    for relative in paths {
        let path = scratch.join(&relative);
        let st = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let file_hash = if st.is_dir() {
            "-".to_owned()
        } else {
            sha256_hex(&fs::read(&path).map_err(|e| e.to_string())?)
        };
        let nanos = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        digest.update(
            format!(
                "{}\0{} {} {} {} {} {} {} {} {}\n",
                relative.display(),
                st.dev(),
                st.ino(),
                st.mode(),
                st.uid(),
                st.gid(),
                st.len(),
                nanos(st.mtime(), st.mtime_nsec()),
                nanos(st.ctime(), st.ctime_nsec()),
                file_hash
            )
            .as_bytes(),
        );
    }
    Ok(
        json!({"tree_sha256":digest.finalize().iter().map(|b|format!("{b:02x}")).collect::<String>(),"verification_sha256":sha256_hex(&proof)}),
    )
}

pub(super) fn run(world: &mut World) -> Result<(), String> {
    let supplied = std::env::var_os("DEVCOORDINATOR2_ACCEPTANCE_V8_CACHE_FIXTURE")
        .ok_or("cache fixture missing")?;
    let fixture = fs::canonicalize(supplied).map_err(|e| e.to_string())?;
    let uid = world.harness.caller_uid;
    let gid = world.harness.caller_gid;
    ensure!(uid != 0, "nonroot project identity required");
    storage_cases::start_fixture_engine(world)?;
    world.write_config("schema=2\n")?;
    world.write_owned(".gitignore", ".devcoordinator/\n")?;
    world.write_owned("source.txt", "immutable acceptance checkout source\n")?;
    world.git(&["add", "."])?;
    world.git(&[
        "-c",
        "user.name=Acceptance",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "fixture source",
    ])?;
    let origin = world.base.join("origin.git");
    fs::create_dir(&origin).map_err(|e| e.to_string())?;
    chown_path(&origin, uid, gid)?;
    run_as(
        uid,
        gid,
        &world.repo,
        "/usr/bin/git",
        &[
            "init",
            "--bare",
            "-q",
            origin.to_str().ok_or("invalid path")?,
        ],
        &world.base,
    )?;
    run_as(
        uid,
        gid,
        &origin,
        "/usr/bin/git",
        &["symbolic-ref", "HEAD", "refs/heads/main"],
        &world.base,
    )?;
    world.git(&[
        "remote",
        "add",
        "origin",
        origin.to_str().ok_or("invalid path")?,
    ])?;
    world.git(&["push", "-q", "origin", "HEAD:main"])?;
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repository = data(&registered)?["repository_id"]
        .as_str()
        .ok_or("repository id missing")?;
    let trees = world.base.join("worktrees");
    fs::create_dir(&trees).map_err(|e| e.to_string())?;
    chown_path(&trees, uid, gid)?;
    let checkout = trees.join("expired-fixture");
    world.git(&[
        "worktree",
        "add",
        "--detach",
        checkout.to_str().ok_or("checkout path missing")?,
        "refs/remotes/origin/main",
    ])?;
    let registered = world.call("repository.register", json!({"path":checkout}))?;
    let wid = data(&registered)?["worktree_id"]
        .as_str()
        .ok_or("worktree identity missing")?;
    let configured=world.call("project.configure",json!({"expected_revision":0,"name":"Expiry acceptance","slug":"expiry-acceptance","roots":[{"kind":"source","label":"Primary","path":world.repo},{"kind":"source","label":"Sources","path":trees}],"repositories":[{"name":"Fixture","repository_id":repository,"physical_repository_ids":[repository]}]}))?;
    let record = data(&configured)?;
    let project = record.get("project").unwrap_or(record)["project_id"]
        .as_str()
        .ok_or("project id missing")?;
    let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp() * 1000)
        .map_err(|e| e.to_string())?;
    storage_cases::set_clock(world, now + 90 * 86_400_000)?;
    let (mut witness, listener) = prepare(&checkout, uid, gid, project, repository, wid)?;
    let cache = staged_cache(&checkout, &fixture, uid, gid)?;
    let review = |key: &str| -> Result<Value, String> {
        let target = world.call(
            "project.checkout.get",
            json!({"project_id":project,"worktree_id":wid}),
        )?;
        let target = data(&target)?;
        ensure!(
            target["absolute_path"] == checkout.to_string_lossy().as_ref(),
            "registered checkout path changed"
        );
        let status = world.call("project.status", json!({"project_id":project}))?;
        let req=world.call("project.checkout.remove.plan",json!({"project_id":project,"expected_project_revision":data(&status)?["revision"],"targets":[{"worktree_id":wid,"expected_revision":target["revision"]}],"idempotency_key":format!("expired-review-{key}")}))?;
        let job = data(&req)?["job"]["job_id"]
            .as_str()
            .ok_or("missing review job")?;
        let terminal = storage_cases::wait_job(world, job)?;
        ensure!(
            terminal["state"] == "completed",
            "review failed: {}",
            terminal["error_code"]
        );
        let res = world.call(
            "project.checkout.remove.plan.status",
            json!({"project_id":project,"job_id":job}),
        )?;
        Ok(data(&res)?["plan"].clone())
    };
    let record = |witness: &Value| -> Result<(), String> {
        data(&world.call("decision.record",json!({"repository_id":repository,"aspect":"data","title":format!("Verify expired test database disposal for {wid}"),"body":"Fixture operator verified the historical local producer and digest-only custody.","technical_note":witness.to_string()}))?)?;
        Ok(())
    };
    let protected = |p: &Value| {
        p["targets"][0]["blockers"]
            .as_array()
            .is_some_and(|k| k.iter().any(|e| e == "protected_source_or_credentials"))
    };
    ensure!(
        protected(&review("unchecked")?),
        "unreviewed fixture became removable"
    );
    witness["reviewed_v8_cache"] = cache;
    record(&witness)?;
    ensure!(
        protected(&review("listener-live")?),
        "live endpoint became removable"
    );
    drop(listener);
    let plan = review("cleared")?;
    let t = &plan["targets"][0];
    ensure!(
        plan["blockers"].as_array().is_some_and(Vec::is_empty)
            && t["blockers"].as_array().is_some_and(Vec::is_empty),
        "closed fixture remained protected: {}",
        bounded_json(&t["blockers"])
    );
    ensure!(
        plan["requires_approval"] == true
            && plan["ready"] == false
            && t["possible_data_loss"].as_array().is_some_and(|v| v
                .iter()
                .any(|k| k == "expired_test_database_credentials")
                && v.iter().any(|k| k == "reviewed_package_manager_bytecode")),
        "the reviewed source did not receive its exact credential consent class"
    );
    ensure!(
        !plan.to_string().contains(&"S".repeat(32)),
        "dummy credential appeared in published plan"
    );
    let req = json!({"project_id":project,"plan_id":plan["plan_id"],"fingerprint":plan["fingerprint"],"idempotency_key":"unapproved-expired-removal"});
    let refused = world.call("project.checkout.remove.start", req.clone())?;
    ensure!(
        refused["ok"] == false && checkout.is_dir(),
        "checkout removed without explicit consent"
    );
    let consent = json!({"kind":"project_checkout_data_loss_consent","project_id":project,"plan_id":plan["plan_id"],"fingerprint":plan["fingerprint"],"effect":plan["effect"],"user_consent_source":"root-acceptance:expired-cache-and-descriptor"});
    let approved=world.call("decision.record",json!({"repository_id":repository,"aspect":"data","title":"Dispose of this reviewed fixture","body":"The owner authorizes disposal of the exact reviewed fixture and its disposable test credentials.","technical_note":consent.to_string()}))?;
    let mut approval = req.clone();
    approval["consent_decision_id"] = data(&approved)?["decision_id"].clone();
    approval["idempotency_key"] = json!("approved-expired-removal");
    let signed = world.call("project.checkout.remove.approve", approval)?;
    let mut req = req;
    req["approval_receipt_id"] = data(&signed)?["receipt_id"].clone();
    req["idempotency_key"] = json!("start-expired-removal");
    let r = world.call("project.checkout.remove.start", req)?;
    let j = data(&r)?["job"]["job_id"]
        .as_str()
        .ok_or("missing removal job")?;
    let done = storage_cases::wait_job(world, j)?;
    let result = world.call(
        "project.checkout.remove.job",
        json!({"project_id":project,"job_id":j}),
    )?;
    let actual = data(&result)?;
    ensure!(
        done["state"] == "completed"
            && actual["targets"][0]["fully_removed"] == true
            && actual["targets"][0]["receipt_id"].is_string()
            && !checkout.exists()
            && world.repo.join("source.txt").is_file(),
        "approved native disposal did not remove the exact whole checkout: {}",
        done["error_code"]
    );
    Ok(())
}
