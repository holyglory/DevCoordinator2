//! Real adopted staging data with a closed cache/venv hardlink group.
use super::*;

fn tree_digest(root: &Path) -> Result<String, String> {
    let mut pending = vec![root.to_owned()];
    let mut rows = BTreeMap::new();
    let mut links = BTreeMap::new();
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
        let content = if metadata.is_file() {
            sha256_hex(&fs::read(&path).map_err(|e| e.to_string())?)
        } else {
            String::new()
        };
        let alias = if metadata.is_file() {
            links
                .entry((metadata.dev(), metadata.ino()))
                .or_insert_with(|| relative.to_path_buf())
                .clone()
        } else {
            PathBuf::new()
        };
        rows.insert(relative.to_path_buf(), json!({"mode":metadata.mode(),"uid":metadata.uid(),"gid":metadata.gid(),"content":content,"alias":alias}));
        if metadata.is_dir() {
            let mut entries = fs::read_dir(&path)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            entries.sort_by_key(|e| e.file_name());
            pending.extend(entries.into_iter().rev().map(|e| e.path()));
        }
    }
    Ok(sha256_hex(
        &serde_json::to_vec(&rows).map_err(|e| e.to_string())?,
    ))
}

struct Reader {
    child: Child,
    _gate: UnixStream,
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn reader(world: &World, path: &Path, mode: &str) -> Result<Reader, String> {
    let socket = world.base.join(format!(
        "hardlink-{mode}-{}-ready.sock",
        REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let gate = std::os::unix::net::UnixListener::bind(&socket).map_err(|e| e.to_string())?;
    chown_path(&socket, world.harness.caller_uid, world.harness.caller_gid)?;
    let child = Command::new(&world.harness.fixture)
        .args(["hold-terminal-ipc", mode])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("FIXTURE_IPC_UID", world.harness.caller_uid.to_string())
        .env("FIXTURE_IPC_GID", world.harness.caller_gid.to_string())
        .env("FIXTURE_IPC_ENDPOINT", path)
        .env("FIXTURE_IPC_GATE", socket)
        .current_dir(&world.base)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            File::create(world.base.join(format!("hardlink-{mode}.log")))
                .map_err(|e| e.to_string())?,
        )
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut held = Reader {
        child,
        _gate: UnixStream::pair().map_err(|e| e.to_string())?.0,
    };
    held._gate = await_database_case(&gate)?;
    Ok(held)
}

pub(super) fn run(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    super::super::storage_cases::start_fixture_engine(world)?;
    let registered = data(&world.call("repository.register", json!({"path":world.repo}))?)?.clone();
    let repository = &registered["repository_id"];
    let staging = world.base.join("closed-hardlinks");
    let target = staging.join("reviewed-generated-original");
    for path in [
        &staging,
        &target,
        &target.join("old-cache"),
        &target.join("old-venv"),
    ] {
        fs::create_dir(path).map_err(|e| e.to_string())?;
        chown_path(path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    fs::write(
        target.join("derived.bin"),
        b"generated independent payload\n",
    )
    .map_err(|e| e.to_string())?;
    chown_path(
        &target.join("derived.bin"),
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    for index in 0..300 {
        let cache = target
            .join("old-cache")
            .join(format!("entry-{index:03}.bin"));
        fs::write(&cache, format!("generated cache payload {index}\n"))
            .map_err(|e| e.to_string())?;
        chown_path(&cache, world.harness.caller_uid, world.harness.caller_gid)?;
        fs::hard_link(
            &cache,
            target.join("old-venv").join(cache.file_name().unwrap()),
        )
        .map_err(|e| e.to_string())?;
    }
    for index in 0..256 {
        let directory = target.join(format!("empty-generated-{index:03}"));
        fs::create_dir(&directory).map_err(|e| e.to_string())?;
        chown_path(
            &directory,
            world.harness.caller_uid,
            world.harness.caller_gid,
        )?;
    }
    let retained = world.base.join("independent-retained-copy");
    run_status(
        "cp",
        &[
            "-a",
            "--",
            target.to_str().unwrap(),
            retained.to_str().unwrap(),
        ],
    )?;
    let digest = tree_digest(&target)?;
    ensure!(
        tree_digest(&retained)? == digest,
        "independent retained tree did not match"
    );
    let original_inode =
        fs::metadata(target.join("old-cache/entry-000.bin")).map_err(|e| e.to_string())?;
    let retained_inode =
        fs::metadata(retained.join("old-cache/entry-000.bin")).map_err(|e| e.to_string())?;
    ensure!(
        (original_inode.dev(), original_inode.ino())
            != (retained_inode.dev(), retained_inode.ino()),
        "retained destination aliases the source"
    );
    data(&world.call("storage.roots.set", json!({"repository_id":repository,"expected_revision":0,"label":"Reviewed generated hardlink fixture","path":staging,"kind":"unknown"}))?)?;
    let inventory = super::super::storage_cases::adoption_inventory(
        world,
        repository.as_str().ok_or("repository missing")?,
        "closed-hardlink-initial",
    )?;
    let original = inventory["artifacts"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|r| r["name"] == "reviewed-generated-original")
        })
        .ok_or("generated hardlink target missing")?;
    let adopted = data(&world.call("storage.register", json!({"artifact_id":original["artifact_id"],"expected_revision":original["revision"],"repository_id":repository,"effect":"rebuildable","reason":"Reviewed disposable hardlink staging fixture"}))?)?.clone();
    let (job, observed) = super::super::storage_cases::refreshed_target(
        world,
        &adopted,
        "closed-hardlink-native-observation",
    )?;
    ensure!(
        job["state"] == "completed" && observed["deletable"] == true,
        "a closed internal-only hardlink group could not be revalidated: {}",
        bounded_json(&job)
    );
    let id = observed["artifact_id"].clone();
    let source = target.join("old-cache/entry-000.bin");
    let external = world.base.join("external-hardlink");
    fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
    let (blocked, _) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "one-external-name-is-not-closed",
    )?;
    ensure!(
        blocked["state"] == "failed"
            && blocked["error_code"] == "external_alias"
            && external.exists(),
        "external hardlink passed closure: {}",
        bounded_json(&blocked)
    );
    fs::remove_file(&external).map_err(|e| e.to_string())?;
    let (fresh, mut observed) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "closed-again-before-late-race",
    )?;
    ensure!(
        fresh["state"] == "completed",
        "closed group did not recover"
    );
    let barrier = world.state.join("storage-pause-revalidation");
    let key = "closed-links-final-context-race";
    fs::write(&barrier, key).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(barrier.with_extension("ready"));
    let pending = data(&world.call(
        "storage.revalidate",
        json!({"artifact_id":id,"expected_revision":observed["revision"],"idempotency_key":key}),
    )?)?
    .clone();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !barrier.with_extension("ready").exists() {
        ensure!(
            Instant::now() < deadline,
            "hardlink final-context barrier not reached"
        );
        thread::sleep(Duration::from_millis(25));
    }
    fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    let late = super::super::storage_cases::wait_job(
        world,
        pending["job_id"].as_str().ok_or("late job missing")?,
    )?;
    ensure!(
        late["state"] == "failed"
            && late["error_code"] == "external_alias"
            && target.exists()
            && external.exists(),
        "late external link was accepted: {}",
        bounded_json(&late)
    );
    fs::remove_file(&external).map_err(|e| e.to_string())?;
    for mode in ["fifo", "mapped"] {
        fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
        let held = reader(world, &external, mode)?;
        fs::remove_file(&external).map_err(|e| e.to_string())?;
        let (blocked, _) = super::super::storage_cases::refreshed_target(
            world,
            &observed,
            &format!("hidden-alias-{mode}-is-live"),
        )?;
        ensure!(
            blocked["state"] == "failed" && blocked["error_code"] == "active_process",
            "hidden live inode was accepted: {}",
            bounded_json(&blocked)
        );
        drop(held);
    }
    let (fresh, closed) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "closed-before-late-live-reader",
    )?;
    ensure!(
        fresh["state"] == "completed",
        "closed group did not recover before live-use race"
    );
    observed = closed;
    let key = "closed-links-final-context-live-reader";
    fs::write(&barrier, key).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(barrier.with_extension("ready"));
    let pending = data(&world.call(
        "storage.revalidate",
        json!({"artifact_id":id,"expected_revision":observed["revision"],"idempotency_key":key}),
    )?)?
    .clone();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !barrier.with_extension("ready").exists() {
        ensure!(Instant::now() < deadline, "late reader barrier not reached");
        thread::sleep(Duration::from_millis(25));
    }
    fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
    let held = reader(world, &external, "mapped")?;
    fs::remove_file(&external).map_err(|e| e.to_string())?;
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    let late = super::super::storage_cases::wait_job(
        world,
        pending["job_id"]
            .as_str()
            .ok_or("late-reader job missing")?,
    )?;
    ensure!(
        late["state"] == "failed" && late["error_code"] == "active_process" && target.exists(),
        "late live mapping was not refused: {}",
        bounded_json(&late)
    );
    drop(held);
    let (fresh, closed) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "closed-inactive-before-native-cleanup",
    )?;
    ensure!(
        fresh["state"] == "completed" && closed["deletable"] == true,
        "inactive closed group could not be refreshed"
    );
    observed = closed;
    let live_plan =
        data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        live_plan["ready"] == true,
        "live-use cleanup plan was not initially ready"
    );
    fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
    let held = reader(world, &external, "mapped")?;
    fs::remove_file(&external).map_err(|e| e.to_string())?;
    let guarded=data(&world.call("storage.cleanup.start",json!({"plan_id":live_plan["plan_id"],"idempotency_key":"late-mapping-before-native-cleanup"}))?)?.clone();
    let guarded = super::super::storage_cases::wait_job(
        world,
        guarded["job_id"]
            .as_str()
            .ok_or("live cleanup job missing")?,
    )?;
    ensure!(
        guarded["state"] == "failed" && target.exists() && tree_digest(&target)? == digest,
        "late mapping did not stop cleanup before deletion: {}",
        bounded_json(&guarded)
    );
    drop(held);
    // A link added after a ready plan must be refused before any native unlink.
    let (fresh, closed) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "closed-after-live-cleanup-refusal",
    )?;
    ensure!(
        fresh["state"] == "completed" && closed["deletable"] == true,
        "closed group did not recover after live cleanup refusal"
    );
    observed = closed;
    let stale_plan =
        data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        stale_plan["ready"] == true,
        "late-cleanup plan was not initially ready"
    );
    fs::hard_link(&source, &external).map_err(|e| e.to_string())?;
    let guarded=data(&world.call("storage.cleanup.start",json!({"plan_id":stale_plan["plan_id"],"idempotency_key":"late-external-link-before-native-cleanup"}))?)?.clone();
    let guarded = super::super::storage_cases::wait_job(
        world,
        guarded["job_id"]
            .as_str()
            .ok_or("guarded cleanup job missing")?,
    )?;
    ensure!(
        guarded["state"] == "failed"
            && target.exists()
            && external.exists()
            && tree_digest(&target)? == digest,
        "late cleanup link was not refused before deletion: {}",
        bounded_json(&guarded)
    );
    fs::remove_file(&external).map_err(|e| e.to_string())?;
    let (fresh, closed) = super::super::storage_cases::refreshed_target(
        world,
        &observed,
        "closed-after-late-cleanup-refusal",
    )?;
    ensure!(
        fresh["state"] == "completed" && closed["deletable"] == true,
        "closed group did not recover from cleanup refusal"
    );
    observed = closed;
    let plan = data(&world.call(
        "storage.cleanup.plan",
        json!({"artifact_ids":[observed["artifact_id"]]}),
    )?)?
    .clone();
    ensure!(
        plan["ready"] == true,
        "closed hardlink cleanup plan was not ready: {}",
        bounded_json(&plan)
    );
    let started = data(&world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"closed-hardlinks-real-native-cleanup"}),
    )?)?
    .clone();
    let cleaned = super::super::storage_cases::wait_job(
        world,
        started["job_id"].as_str().ok_or("cleanup job missing")?,
    )?;
    ensure!(
        cleaned["state"] == "completed" && !target.exists(),
        "real closed-group cleanup did not finish: {}",
        bounded_json(&cleaned)
    );
    ensure!(
        tree_digest(&retained)? == digest,
        "native cleanup altered the independent retained destination"
    );
    world
        .measurements
        .insert("internal_hardlink_pairs".into(), 300);
    world.measurements.insert("generated_entries".into(), 859);
    world
        .measurements
        .insert("real_native_cleanup_completed".into(), 1);
    world
        .measurements
        .insert("hardlink_native_refusal_classes".into(), 7);
    Ok(())
}
