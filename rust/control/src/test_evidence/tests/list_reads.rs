use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
fn write_current(repo: &Path, id: &str, passed: bool) {
    let uid = rustix::process::getuid().as_raw();
    let gid = rustix::process::getgid().as_raw();
    let store = crate::test_state::TestRunStore;
    let path = repo.join(".devcoordinator/test/current");
    fs::create_dir_all(&path).unwrap();
    let current = store.open_current(repo).unwrap().unwrap();
    let mut summary = crate::test_state::initial_summary(
        id,
        "all",
        "2026-09-02T01:02:58Z",
        uid,
        "codex",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    if passed {
        summary.status = TestStatus::Passed;
        summary.finished_at = Some("2026-09-02T01:03:00Z".into());
        store.record_history(repo, &summary, uid, gid).unwrap();
    }
    store.write_summary(&current, &summary, uid, gid).unwrap();
}

#[test]
fn cold_screenshot_history_does_not_hide_current_tests() {
    let world = world();
    let (plane, owner) = dispatcher(&world);
    for batch in 0..3 {
        let directory = if batch == 0 {
            world.evidence.clone()
        } else {
            world
                .evidence
                .join("formal-runs")
                .join(format!("{batch:064x}"))
        };
        fs::create_dir_all(directory.join("screenshots")).unwrap();
        let mut manifest = world.manifest.clone();
        manifest["runId"] = json!(format!("formal-{batch}"));
        manifest["coverage"]["checkedPages"] = json!(500);
        manifest["coverage"]["plannedPages"] = json!(500);
        let template = manifest["cells"][0].clone();
        manifest["cells"] = Value::Array(
            (0..500)
                .map(|index| {
                    let mut cell = template.clone();
                    cell["cellId"] = json!(format!("cell-{index}"));
                    cell["planIndex"] = json!(index);
                    let path = format!("screenshots/image-{index}.png");
                    fs::copy(&world.screenshot, directory.join(&path)).unwrap();
                    cell["screenshots"]["viewport"]["path"] = json!(path);
                    cell
                })
                .collect(),
        );
        write_manifest(&directory, &manifest);
    }
    write_current(&world.repo, RUN_ID, true);
    let exact = json!({"repository_id":world.repository_id,"worktree_id":world.worktree_id});
    let mut outsider = owner.clone();
    outsider.identity = Some("uninvited@example.test".into());
    assert!(
        plane
            .execute("test.list", exact.clone(), &outsider)
            .is_err()
    );
    let list = |params| {
        let started = Instant::now();
        let page = plane.execute("test.list", params, &owner).unwrap();
        let elapsed = started.elapsed();
        eprintln!(
            "test.list returned {} rows in {elapsed:?}",
            page["runs"].as_array().unwrap().len()
        );
        (page, elapsed)
    };
    let probe = &plane.test_evidence().list_readers.before_cell;
    let probes = Arc::new(AtomicUsize::new(0));
    let counter = probes.clone();
    *probe.lock().unwrap() = Some(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(8));
    }));
    let (current, exact_time) = list(exact.clone());
    write_current(&world.repo, "t20260902T020000Z-abcdef", true);
    write_manifest(&world.repo.join(".devcoordinator/test/logs/runs/t20260902T020000Z-abcdef/checks/formal-ui/check/evidence"), &json!({}));
    write_current(&world.repo, "t20260902T030000Z-abcdef", false);
    let (running, page_time) = list(json!({"repository_id":world.repository_id,"limit":1}));
    *probe.lock().unwrap() = None;
    assert_eq!(probes.load(Ordering::Relaxed), 3000);
    assert_eq!(current["runs"][0]["run_id"], RUN_ID);
    assert_eq!(current["runs"][0]["visual_evidence"]["image_count"], 1500);
    assert!(current["runs"][0].get("earlier_visual_evidence").is_none());
    assert!(
        current["runs"][0]
            .get("earlier_visual_evidence_error_code")
            .is_none()
    );
    assert_eq!(running["runs"][0]["run_id"], "t20260902T030000Z-abcdef");
    assert_eq!(running["runs"][0]["status"], "running");
    let historical = &running["runs"][0]["earlier_visual_evidence"];
    assert_eq!(historical["run_id"], RUN_ID);
    assert_eq!(historical["visual_evidence"]["image_count"], 1500);
    assert!(
        running["runs"][0]
            .get("earlier_visual_evidence_error_code")
            .is_none()
    );
    assert!(exact_time < Duration::from_secs(8) && page_time < Duration::from_secs(8));

    // A subsequent read must see changed files, not a cached image count.
    let screenshots = world.evidence.join("screenshots");
    fs::remove_file(screenshots.join("image-2.png")).unwrap();
    fs::write(screenshots.join("image-3.png"), b"broken").unwrap();
    let (changed, _) = list(exact);
    assert_eq!(
        changed["runs"][0]["earlier_visual_evidence"]["visual_evidence"]["image_count"],
        1498
    );
    let details = plane
        .execute(
            "test.evidence.get",
            json!({"path":world.repo,"run_id":RUN_ID,"limit":1}),
            &owner,
        )
        .unwrap();
    assert_eq!(details["image_count"], 1498);
    let id = &details["bundles"][0]["cells"][0]["screenshots"]["viewport"]["image_id"];
    let image = json!({"path":world.repo,"run_id":RUN_ID,"image_id":id});
    let chunk = plane
        .execute("test.evidence.image", image.clone(), &owner)
        .unwrap();
    assert_eq!(chunk["base64"], PNG_BASE64);
    let mut bytes = BASE64.decode(PNG_BASE64).unwrap();
    bytes[30] ^= 1;
    fs::write(screenshots.join("image-0.png"), bytes).unwrap();
    assert_eq!(
        plane
            .execute("test.evidence.image", image, &owner)
            .unwrap_err()
            .code,
        ErrorCode::TestEvidenceTampered
    );
}

fn sibling(
    world: &World,
    name: &str,
) -> (PathBuf, devcoordinator2_api::results::RegisteredRepository) {
    let path = world._temporary.path().join(name);
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let registration = world
        .service
        .registry
        .register(
            &path,
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw(),
        )
        .unwrap();
    let evidence = path.join(world.evidence.strip_prefix(&world.repo).unwrap());
    write_manifest(&evidence, &world.manifest);
    fs::create_dir(evidence.join("screenshots")).unwrap();
    fs::copy(
        &world.screenshot,
        evidence.join("screenshots/cell-1-desktop-viewport.png"),
    )
    .unwrap();
    write_current(&path, RUN_ID, true);
    (path, registration)
}

#[test]
fn stalled_reads_share_one_page_deadline_and_keep_their_slots_until_finished() {
    let world = world();
    write_current(&world.repo, RUN_ID, true);
    let (other, second) = sibling(&world, "repo-copy");
    write_current(&other, "t20260902T040000Z-abcdef", false);
    let (_, healthy) = sibling(&world, "repo-copy-2");
    let (plane, owner) = dispatcher(&world);
    let list = |params| plane.execute("test.list", params, &owner).unwrap();
    let exact = json!({"repository_id":world.repository_id,"worktree_id":world.worktree_id});
    let wrong = list(json!({"repository_id":second.repository_id,"worktree_id":world.worktree_id}));
    assert_eq!(wrong["runs"], json!([]));
    let readers = &plane.test_evidence().list_readers;
    let slots = readers.workers.available_permits();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let slow = [&world.repo, &other].map(|root| {
        let metadata = root
            .join(world.evidence.strip_prefix(&world.repo).unwrap())
            .metadata()
            .unwrap();
        (metadata.dev(), metadata.ino())
    });
    *readers.before_cell.lock().unwrap() = Some(Arc::new(move |directory| {
        let metadata = directory.metadata().unwrap();
        if slow.contains(&(metadata.dev(), metadata.ino())) {
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(20));
        }
    }));
    let start = Instant::now();
    let page = list(json!({}));
    let elapsed = start.elapsed();
    eprintln!("test.list returned mixed rows in {elapsed:?}");
    assert!(elapsed < Duration::from_secs(7));
    let rows = page["runs"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let row = |id: &str| rows.iter().find(|r| r["worktree_id"] == id).unwrap();
    let current = row(&world.worktree_id);
    assert_eq!(current["run_id"], RUN_ID);
    assert_eq!(current["visual_evidence"]["error_code"], "busy");
    assert!(current.get("earlier_visual_evidence_error_code").is_none());
    let prior = row(&second.worktree_id);
    assert_eq!(prior["status"], "running");
    assert_eq!(
        prior["visual_evidence"]["error_code"],
        "test_evidence_expired"
    );
    assert!(prior.get("earlier_visual_evidence").is_none());
    assert_eq!(prior["earlier_visual_evidence_error_code"], "busy");
    assert_eq!(
        row(&healthy.worktree_id)["visual_evidence"]["image_count"],
        1
    );

    // Keep only the two occupied worker slots. A second request must neither
    // oversubscribe those reads nor replace the pending counts with zero proof.
    assert_eq!(readers.workers.available_permits(), slots - 2);
    let held = readers
        .workers
        .try_acquire_many((slots - 2) as u32)
        .unwrap();
    let busy = list(exact.clone());
    assert_eq!(busy["runs"][0]["visual_evidence"]["error_code"], "busy");
    assert_eq!(
        busy["runs"][0]["earlier_visual_evidence_error_code"],
        "busy"
    );
    drop(held);
    drop(release);
    *readers.before_cell.lock().unwrap() = None;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        drop(
            tokio::time::timeout(
                Duration::from_secs(5),
                readers.workers.acquire_many(slots as u32),
            )
            .await
            .unwrap()
            .unwrap(),
        );
    });

    let mut ids = HashSet::new();
    let mut cursor = Value::Null;
    loop {
        let page = list(json!({"limit":1,"after_worktree_id":cursor}));
        let item = &page["runs"][0];
        let id = item["worktree_id"].as_str().unwrap();
        assert!(ids.insert(id.to_owned()));
        assert!(item.get("earlier_visual_evidence_error_code").is_none());
        if id == second.worktree_id {
            assert_eq!(item["earlier_visual_evidence"]["run_id"], RUN_ID);
            assert_eq!(
                item["earlier_visual_evidence"]["visual_evidence"]["image_count"],
                1
            );
        } else {
            assert_eq!(item["visual_evidence"]["image_count"], 1);
        }
        cursor = page["next_worktree_id"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(ids.len(), 3);
    fs::write(world.evidence.join(MANIFEST_NAME), b"{").unwrap();
    fs::write(world.repo.join(".devcoordinator/test/history.json"), b"{").unwrap();
    let rejected = list(exact);
    let row = &rejected["runs"][0];
    assert_eq!(row["visual_evidence"]["issue_count"], 1);
    assert!(row["visual_evidence"].get("error_code").is_none());
    assert_eq!(
        row["earlier_visual_evidence_error_code"],
        "test_log_unavailable"
    );
}
