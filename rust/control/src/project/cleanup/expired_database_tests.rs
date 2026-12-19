//! Exercise digest-only disposal through the checkout review and normal removal job.
use super::*;
use crate::test_state::{TestRunStore, initial_summary, terminal_status};
use devcoordinator2_api::results::TestStatus;
use devcoordinator2_executor_protocol::{ProofKind, ValidationTier};
use serde_json::json;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[derive(Default)]
struct FixtureContainers(std::sync::Mutex<Option<String>>);

impl crate::docker::DockerControl for FixtureContainers {
    fn invoke(
        &self,
        input: crate::docker::DockerInvocation,
    ) -> Result<crate::docker::DockerOutput, crate::docker::DockerError> {
        let selected = self.0.lock().unwrap();
        let matched = selected.as_ref().is_some_and(|filter| {
            input
                .args()
                .windows(2)
                .any(|p| p[0] == "--filter" && p[1].to_str() == Some(filter.as_str()))
        });
        let mut output = crate::docker::DockerControl::invoke(&NoHostDocker, input)?;
        if matched {
            output.stdout = format!("{}\n", "1".repeat(64));
        }
        Ok(output)
    }

    fn spawn_follow_logs(
        &self,
        id: &crate::docker::ExactContainerId,
    ) -> Result<crate::docker::LogFollower, crate::docker::DockerError> {
        crate::docker::DockerControl::spawn_follow_logs(&NoHostDocker, id)
    }
}

// The exact historical Corepack and pnpm data can be supplied for a private host
// replay. The ordinary fixture generates distinct, bounded synthetic records.
struct BytecodeFixture {
    scratch: PathBuf,
    entries: Vec<PathBuf>,
    verification: String,
}

impl BytecodeFixture {
    fn new(base: &Path, uid: u32) -> Self {
        let scratch = base.join("scratch");
        let top = scratch.join(format!("v8-compile-cache-{uid}"));
        let arch = top.join("x64");
        let leaf = arch.join("11.3.244.8-node.38");
        fs::create_dir_all(&leaf).unwrap();
        let mut entries = vec![top, arch, leaf.clone()];
        for dir in &entries {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let home = crate::usage::user_record(uid).unwrap().home;
        let pnpm = Path::new(&home).join(".cache/node/corepack/pnpm/9.15.4/bin/pnpm.cjs");
        let real = std::env::var_os("DEVCOORDINATOR2_CHECKOUT_TEST_V8_FIXTURE").map(PathBuf::from);
        let external_receipt = if let Some(source) = &real {
            let receipt = fs::read(source.parent().unwrap().join("real-v8-shape-v2.json")).unwrap();
            let proof: serde_json::Value = serde_json::from_slice(&receipt).unwrap();
            assert_eq!(proof["modules_executed"], 0);
            assert!(
                proof["pairs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|p| p["segments"] == p["accepted"])
            );
            Some(crate::storage::hash(&receipt))
        } else {
            None
        };
        let mut files = Vec::new();
        for path in [
            "/usr/share/nodejs/corepack/dist/corepack.js",
            pnpm.to_str().unwrap(),
        ] {
            let stem = path.replace('z', "zZ").replace('/', "zS");
            for ext in ["MAP", "BLOB"] {
                let name = format!("{stem}.{ext}");
                let dest = leaf.join(&name);
                let bytes = if let Some(source) = &real {
                    fs::read(source.join(name)).unwrap()
                } else if ext == "BLOB" {
                    vec![0xcc, 0x05, 0xde, 0xc0, 0, 1, 2, 3]
                } else {
                    serde_json::to_vec(&json!({(path):["a".repeat(40),0,8]})).unwrap()
                };
                fs::write(&dest, bytes).unwrap();
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o600)).unwrap();
                files.push(dest);
            }
        }
        files.sort();
        let verification=external_receipt.unwrap_or_else(|| {
            let mut rows=Vec::new();
            for map in files.iter().filter(|f| f.extension().and_then(|v|v.to_str())==Some("MAP")) {
                let name=map.file_name().unwrap().to_str().unwrap();
                let blob=fs::read(map.with_extension("BLOB")).unwrap();
                rows.push(format!(r#"{{"name":{},"map_sha256":"{}","blob_sha256":"{}","cache":"{}","segments":1,"accepted":1,"bytes":{}}}"#,
                    serde_json::to_string(name).unwrap(),crate::storage::hash(&fs::read(map).unwrap()),crate::storage::hash(&blob),
                    if name.ends_with(".cjs.MAP"){"cjs"}else{"js"},blob.len()));
            }
            let raw=format!(r#"{{"v8":"11.3.244.8-node.38","files":4,"package_source_and_whole_blob_coverage":true,"pairs":[{}],"modules_executed":0}}"#,rows.join(","));
            crate::storage::hash(format!("{raw}\n").as_bytes())
        });
        entries.extend(files);
        Self {
            scratch,
            entries,
            verification,
        }
    }

    fn witness(&self) -> serde_json::Value {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"devcoordinator-reviewed-v8-cache-v1\0");
        for entry in &self.entries {
            let st = fs::symlink_metadata(entry).unwrap();
            let nanos = |seconds: i64, nanoseconds: i64| {
                i128::from(seconds) * 1_000_000_000 + i128::from(nanoseconds)
            };
            let checksum = if st.is_dir() {
                "-".into()
            } else {
                crate::storage::hash(&fs::read(entry).unwrap())
            };
            digest.update(
                entry
                    .strip_prefix(&self.scratch)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes(),
            );
            digest.update([0]);
            digest.update(format!(
                "{} {} {} {} {} {} {} {} {}\n",
                st.dev(),
                st.ino(),
                st.mode(),
                st.uid(),
                st.gid(),
                st.len(),
                nanos(st.mtime(), st.mtime_nsec()),
                nanos(st.ctime(), st.ctime_nsec()),
                checksum
            ));
        }
        json!({"tree_sha256":crate::storage::hex(&digest.finalize()),"verification_sha256":self.verification})
    }
}

#[test]
#[ignore = "requires a marked isolated root fixture with native PostgreSQL, Docker and a nonroot Git identity"]
fn verified_absent_tmpfs_database_needs_exact_signed_off_data_loss() {
    for interrupted in [false, true] {
        exercise_disposal(interrupted);
    }
}

fn exercise_disposal(interrupted: bool) {
    let containers = Arc::new(FixtureContainers::default());
    let fixture = CheckoutFixture::with_docker(containers.clone());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    fixture
        .now
        .store(now + 90 * 86400 * 1000, Ordering::Relaxed);
    let worktree = &fixture.checkout;
    let base = worktree.join(".devcoordinator/test/current");
    fs::create_dir_all(&base).unwrap();
    let actor = caller();
    let run = "t20260901T000000Z-aabbcc";
    let producer = "ac7f337edb74250438e6926700c4578218f350ec";
    let filename = "database-shared-37a8eec1ce19687d.json";
    let setup = "postgres-setup-37a8eec1ce19687d";
    let cleanup = "postgres-cleanup-37a8eec1ce19687d";
    let mut summary = initial_summary(
        run,
        "all",
        "2026-09-01T00:00:00Z",
        actor.uid,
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
        "2026-09-01T00:00:05Z".into(),
        5.0,
        Some(0),
        None,
    );
    let store = TestRunStore;
    let opened = store.open_current(worktree).unwrap().unwrap();
    store
        .write_summary(&opened, &summary, actor.uid, actor.gid)
        .unwrap();
    store
        .record_history(worktree, &summary, actor.uid, actor.gid)
        .unwrap();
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
    store
        .write_plan(&opened, &plan, actor.uid, actor.gid)
        .unwrap();
    let report_checks = [setup, cleanup].map(|name| {
        let running = interrupted && name == cleanup;
        json!({
            "name":name, "tier":"release", "role":"work", "fingerprint":"f".repeat(64),
            "cache_inputs":[], "status":if running {"running"}else{"passed"},
            "failed_diagnostics":0, "started_at":"2026-09-01T00:00:01Z",
            "finished_at":if running {None}else{Some("2026-09-01T00:00:03Z")},
            "duration_seconds":1.0, "exit":{"code":if running {None}else{Some(0)},"signal":null},
            "artifacts":[], "retained_artifacts":[], "streams":[], "case_count":0,
            "cases":[], "cases_truncated":false
        })
    });
    let count_running = u32::from(interrupted);
    let report = json!({
        "schema":2, "run_id":run, "test":"all", "proof":"complete", "requested_tier":"release",
        "readiness_eligible":true, "selection":[], "status":if interrupted {"running"}else{"passed"},
        "started_at":"2026-09-01T00:00:01Z", "finished_at":if interrupted {None}else{Some("2026-09-01T00:00:03Z")},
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
    let fake = "X".repeat(32);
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
    store
        .write_containers(&opened, &ids, actor.uid, actor.gid)
        .unwrap();
    let cache = (!interrupted).then(|| BytecodeFixture::new(&base, actor.uid));
    own_fixture_tree(fixture.fixture._temporary.path());
    fixture.fixture.database.call(|c| {
        c.execute(
            "UPDATE project_checkouts SET task_id=NULL, lifecycle='active'
             WHERE worktree_id='feature-checkout'", []
        )?;
        c.execute(
            "INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at)
             VALUES('feature-checkout','project-alpha',$1,'t','t')",
            [worktree.to_string_lossy().as_ref()]
        )?;
        Ok(())
    }).unwrap();
    let hash_file = |p: &str| crate::storage::hash(&fs::read(base.join(p)).unwrap());
    let nanos = |s: i64, n: i64| (i128::from(s) * 1_000_000_000 + i128::from(n)).to_string();
    let st = fs::metadata(&descriptor).unwrap();
    let mut witness = json!({
        "kind":"expired_postgresql_fixture_disposal", "project_id":"product", "repository_id":"project-alpha",
        "worktree_id":"feature-checkout", "run_id":run, "producer_source":producer, "native_scope":"default",
        "terminal_plan_sha256":hash_file("check-plan.json"), "terminal_summary_sha256":hash_file("summary.json"),
        "terminal_report_sha256":hash_file("check-report.json"), "owner_receipt_sha256":hash_file("containers.json"),
        "relative_path":format!(".devcoordinator/test/current/{filename}"), "sha256":hash_file(filename),
        "device":st.dev(), "inode":st.ino(), "size":st.len(), "uid":st.uid(), "gid":st.gid(), "mode":384,
        "mtime_ns":nanos(st.mtime(),st.mtime_nsec()), "ctime_ns":nanos(st.ctime(),st.ctime_nsec()),
        "custody_receipt_sha256":"a".repeat(64), "user_consent_source":format!("test:owner#user-message-sha256-{}","b".repeat(64))
    });
    let review = || {
        fixture
            .review_checkout_with_current_owners()
            .plan
            .expect("native source inventory")
    };
    let protected = |p: &removal::RemovalPlan| {
        p.targets[0]
            .blockers
            .iter()
            .any(|b| b == "protected_source_or_credentials")
    };
    assert!(protected(&review()), "no prior owner assessment");
    let record = |v: &serde_json::Value| {
        fixture.fixture.database.call(|c| {
            c.execute(
                "INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,technical_note,created_at,created_by)
                 VALUES('expired-db','project-alpha',10,'data','Verify expired test database disposal for feature-checkout',
                        'Reviewed test fixture',$1,'t','fixture')
                 ON CONFLICT(decision_id) DO UPDATE SET technical_note=EXCLUDED.technical_note",
                [v.to_string()]
            )?;
            Ok(())
        }).unwrap()
    };
    record(&witness);
    assert!(protected(&review()), "live port");
    drop(listener);
    let mut existing = vec![
        format!(
            "name=^/devcoordinator2-test-{}-postgres-shared-37a8eec1ce19687d$",
            &run[1..]
        ),
        format!("label=devcoordinator2.run={run}"),
        "label=devcoordinator2.worktree=feature-checkout".to_string(),
        format!("publish={port}"),
    ];
    existing.extend(ids.iter().map(|id| format!("id={id}")));
    for selector in existing {
        *containers.0.lock().unwrap() = Some(selector);
        assert!(
            protected(&review()),
            "a bound or stopped Docker object still exists"
        );
    }
    *containers.0.lock().unwrap() = None;
    let mut other = witness.clone();
    other["sha256"] = json!("0".repeat(64));
    record(&other);
    assert!(protected(&review()), "altered credential digest");
    let mut other = witness.clone();
    other["producer_source"] = json!("f".repeat(40));
    record(&other);
    assert!(protected(&review()), "unproven historical producer");
    record(&witness);
    if let Some(cache) = &cache {
        assert!(
            protected(&review()),
            "credential approval does not cover package caches"
        );
        let map = cache
            .entries
            .iter()
            .find(|p| p.extension().and_then(|v| v.to_str()) == Some("MAP"))
            .unwrap();
        let original = fs::read(map).unwrap();
        fs::write(map, b"{}").unwrap();
        witness["reviewed_v8_cache"] = cache.witness();
        record(&witness);
        assert!(
            protected(&review()),
            "an unrecognized cache remains protected even with matching file hashes"
        );
        fs::write(map, original).unwrap();
        let mut unrelated = cache.witness();
        unrelated["verification_sha256"] = json!("d".repeat(64));
        witness["reviewed_v8_cache"] = unrelated;
        record(&witness);
        assert!(
            protected(&review()),
            "the compiler receipt belongs to a different cache"
        );
        witness["reviewed_v8_cache"] = cache.witness();
        record(&witness);
    }
    let report_file = base.join("check-report.json");
    let original = fs::read(&report_file).unwrap();
    let mut changed = report.clone();
    changed["started_at"] = "2026-08-31T23:59:59Z".into();
    fs::write(&report_file, serde_json::to_vec(&changed).unwrap()).unwrap();
    let mut other = witness.clone();
    other["terminal_report_sha256"] = hash_file("check-report.json").into();
    record(&other);
    assert!(
        protected(&review()),
        "even a reviewed executor cannot predate its controller"
    );
    fs::write(&report_file, original).unwrap();
    record(&witness);
    // A legacy run may lack retry evidence. When present it must agree
    // with this exact run, including an interrupted executor snapshot.
    let actual = store.read_report(&opened).unwrap().unwrap();
    store
        .record_evidence(
            worktree,
            &actual,
            &summary.status,
            None,
            actor.uid,
            actor.gid,
        )
        .unwrap();
    let receipt_file = base.parent().unwrap().join("evidence.json");
    let exact = fs::read(&receipt_file).unwrap();
    let mut receipts: serde_json::Value = serde_json::from_slice(&exact).unwrap();
    let rows = receipts["runs"].as_array_mut().unwrap();
    assert_eq!(rows.len(), 1);
    rows.push(rows[0].clone());
    fs::write(&receipt_file, serde_json::to_vec(&receipts).unwrap()).unwrap();
    assert!(protected(&review()), "ambiguous retry receipt");
    receipts["runs"].as_array_mut().unwrap().pop();
    receipts["runs"][0]["case_selection"] = serde_json::json!({"different": ["case"]});
    fs::write(&receipt_file, serde_json::to_vec(&receipts).unwrap()).unwrap();
    assert!(protected(&review()), "different case selection");
    fs::write(&receipt_file, exact).unwrap();
    let qualified = review();
    assert!(qualified.blockers.is_empty(), "{:?}", qualified.blockers);
    assert!(qualified.requires_approval && !qualified.ready);
    assert_eq!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&qualified, None), &actor)
            .unwrap_err()
            .message,
        "exact_data_loss_approval_required"
    );
    assert!(
        qualified.targets[0]
            .possible_data_loss
            .iter()
            .any(|s| s == "expired_test_database_credentials")
    );
    assert_eq!(
        qualified.targets[0]
            .possible_data_loss
            .iter()
            .any(|v| v == "reviewed_package_manager_bytecode"),
        cache.is_some()
    );
    assert!(!serde_json::to_string(&qualified).unwrap().contains(&fake));
    let approval = fixture.approve(&qualified);
    if let Some(cache) = &cache {
        let blob = cache
            .entries
            .iter()
            .find(|p| p.extension().and_then(|v| v.to_str()) == Some("BLOB"))
            .unwrap();
        let original = fs::read(blob).unwrap();
        let mut changed = original.clone();
        let last = changed.last_mut().unwrap();
        *last ^= 1;
        fs::write(blob, changed).unwrap();
        fixture.assert_rejected(fixture.start(&qualified, Some(approval.receipt_id.clone())));
        assert!(descriptor.is_file() && worktree.is_dir());
        fs::write(blob, original).unwrap();
        witness["reviewed_v8_cache"] = cache.witness();
    } else {
        let mut changed = witness.clone();
        changed["custody_receipt_sha256"] = json!("invalid approval");
        record(&changed);
        fixture.assert_rejected(fixture.start(&qualified, Some(approval.receipt_id.clone())));
        assert!(descriptor.is_file() && worktree.is_dir());
    }
    record(&witness);
    let qualified = review();
    let approval = fixture.approve(&qualified);
    let result = fixture.execute(fixture.start(&qualified, Some(approval.receipt_id)));
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
    assert!(!worktree.exists());
    assert!(!serde_json::to_string(&result).unwrap().contains(&fake));
}
