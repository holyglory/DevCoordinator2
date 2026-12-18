//! Repository-derived installations need the same native job and cleanup proof.
use super::super::*;

pub(super) fn run(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    super::super::storage_cases::start_fixture_engine(world)?;
    world.write_owned(".gitignore", "frontend/node_modules/\n/target/\n")?;
    world.write_owned("Cargo.toml", "[workspace]\nmembers = []\n")?;
    world.write_owned(
        "frontend/package.json",
        r#"{"name":"native-dependency-fixture","version":"1.0.0","private":true}"#,
    )?;
    let frontend =
        fs::symlink_metadata(world.repo.join("frontend")).map_err(|error| error.to_string())?;
    ensure!(
        frontend.is_dir() && frontend.uid() == world.harness.caller_uid,
        "nested repository inputs must be accessible to their owner under umask 077"
    );
    world.write_owned("frontend/package-lock.json", r#"{"name":"native-dependency-fixture","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"native-dependency-fixture","version":"1.0.0"}}}"#)?;
    world.git(&[
        "add",
        ".gitignore",
        "Cargo.toml",
        ".devcoordinator.toml",
        "frontend/package.json",
        "frontend/package-lock.json",
    ])?;
    world.git(&["commit", "-m", "Native repository dependency inputs"])?;
    let linked_parent = world.base.join("dependency-parent");
    fs::create_dir(&linked_parent).map_err(|error| error.to_string())?;
    chown_path(
        &linked_parent,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let linked = linked_parent.join("dependency-checkout");
    world.git(&[
        "worktree",
        "add",
        "--detach",
        linked.to_str().ok_or("fixture checkout path invalid")?,
        "HEAD",
    ])?;
    let registration = data(&world.call("repository.register", json!({"path":linked}))?)?.clone();
    let repository = registration["repository_id"]
        .as_str()
        .ok_or("dependency repository missing")?
        .to_owned();
    let target = linked.join("frontend/node_modules");
    fs::create_dir(&target).map_err(|error| error.to_string())?;
    chown_path(&target, world.harness.caller_uid, world.harness.caller_gid)?;
    for (name, contents) in [
        (
            ".package-lock.json",
            br#"{"lockfileVersion":3,"packages":{}}"#.as_slice(),
        ),
        ("derived.bin", &[53u8; 8192][..]),
    ] {
        let path = target.join(name);
        fs::write(&path, contents).map_err(|error| error.to_string())?;
        chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    // npm may install one executable under two names in the same dependency tree.
    fs::hard_link(target.join("derived.bin"), target.join("installed-command"))
        .map_err(|error| error.to_string())?;
    let inventory = super::super::storage_cases::adoption_inventory(
        world,
        &repository,
        "repository-node-dependencies-initial",
    )?;
    let original = inventory["artifacts"]
        .as_array()
        .ok_or("dependency inventory missing")?
        .iter()
        .find(|row| row["name"] == "frontend/node_modules")
        .ok_or("repository dependency was not discovered")?
        .clone();
    ensure!(
        original["group_id"].is_null() && original["ownership"] == "recognized",
        "fixture accidentally used a configured storage group"
    );
    let adopted = data(&world.call("storage.register", json!({"artifact_id":original["artifact_id"],"expected_revision":original["revision"],"repository_id":repository,"effect":"rebuildable","reason":"Exact generated native dependency fixture; retain all source and inputs"}))?)?.clone();
    let id = adopted["artifact_id"]
        .as_str()
        .ok_or("dependency artifact identity missing")?
        .to_owned();
    let current = |world: &World| -> Result<Value, String> {
        Ok(data(&world.call("storage.artifact.get", json!({"artifact_id":id}))?)?.clone())
    };
    let refresh = |world: &World, key: &str| {
        super::super::storage_cases::refreshed_target(world, &current(world)?, key)
    };
    let (job, clean) = refresh(world, "refresh-repository-owned-node-installation")?;
    ensure!(
        job["state"] == "completed" && clean["deletable"] == true && target.is_dir(),
        "genuine repository-derived dependency could not be revalidated: {}",
        bounded_json(&job)
    );
    let source_inputs = [
        linked.join("frontend/package.json"),
        linked.join("frontend/package-lock.json"),
    ];
    let original_inputs = source_inputs
        .iter()
        .map(fs::read)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let blocked = |world: &World, key: &str, expected: &[&str]| -> Result<(), String> {
        let (job, _) = refresh(world, key)?;
        ensure!(
            job["state"] == "failed" && expected.iter().any(|code| job["error_code"] == *code),
            "unsafe repository dependency accepted for {}: {}",
            key,
            bounded_json(&job)
        );
        ensure!(
            target.join("derived.bin").is_file(),
            "refused refresh removed generated or original files"
        );
        Ok(())
    };
    let private = target.join("credentials.json");
    fs::write(&private, b"synthetic private fixture").map_err(|error| error.to_string())?;
    let result = blocked(
        world,
        "repository-dependency-keeps-credential-refusal",
        &["protected_source_or_credentials"],
    );
    fs::remove_file(private).map_err(|error| error.to_string())?;
    result?;
    let outside = world.base.join("retained-package-alias");
    fs::write(&outside, b"preserved external original").map_err(|error| error.to_string())?;
    let alias = target.join("external-alias");
    fs::hard_link(&outside, &alias).map_err(|error| error.to_string())?;
    let result = blocked(
        world,
        "repository-dependency-keeps-external-hardlink-refusal",
        &["external_alias"],
    );
    fs::remove_file(alias).map_err(|error| error.to_string())?;
    result?;
    let marker = target.join(".package-lock.json");
    fs::rename(&marker, target.join("saved-marker")).map_err(|error| error.to_string())?;
    let result = blocked(
        world,
        "repository-dependency-requires-real-installation-marker",
        &["repository_dependency_scope_unverified"],
    );
    fs::rename(target.join("saved-marker"), &marker).map_err(|error| error.to_string())?;
    result?;
    let lock = &source_inputs[1];
    let saved = linked.join("frontend/saved-package-lock.json");
    fs::rename(lock, &saved).map_err(|error| error.to_string())?;
    let result = blocked(
        world,
        "repository-dependency-requires-retained-lockfile",
        &["repository_dependency_scope_unverified"],
    );
    fs::rename(saved, lock).map_err(|error| error.to_string())?;
    result?;
    let tracked = target.join("tracked-application-source.js");
    fs::write(&tracked, b"export const valuable = true;\n").map_err(|error| error.to_string())?;
    chown_path(&tracked, world.harness.caller_uid, world.harness.caller_gid)?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &linked,
        "/usr/bin/git",
        &[
            "add",
            "-f",
            "frontend/node_modules/tracked-application-source.js",
        ],
        &world.base,
    )?;
    let result = blocked(
        world,
        "repository-dependency-keeps-tracked-source-refusal",
        &["tracked_source"],
    );
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &linked,
        "/usr/bin/git",
        &[
            "rm",
            "--cached",
            "frontend/node_modules/tracked-application-source.js",
        ],
        &world.base,
    )?;
    fs::remove_file(tracked).map_err(|error| error.to_string())?;
    result?;
    let lease = data(&world.call(
        "storage.lease.set",
        json!({"artifact_ids":[id],"duration_seconds":60}),
    )?)?
    .clone();
    blocked(
        world,
        "repository-dependency-keeps-active-lease-refusal",
        &["active_lease"],
    )?;
    data(&world.call(
        "storage.lease.release",
        json!({"lease_id":lease["lease_id"]}),
    )?)?;
    let (job, clean) = refresh(world, "fresh-repository-dependency-after-guards-clear")?;
    ensure!(
        job["state"] == "completed" && clean["deletable"] == true,
        "repository dependency did not recover after blockers cleared: {}",
        bounded_json(&job)
    );
    let plan = data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        plan["ready"] == true,
        "real repository dependency cleanup was not ready: {}",
        bounded_json(&plan)
    );
    let started = data(&world.call("storage.cleanup.start", json!({"plan_id":plan["plan_id"],"idempotency_key":"repository-node-dependencies-exact-native-cleanup"}))?)?.clone();
    let cleaned = super::super::storage_cases::wait_job(
        world,
        started["job_id"]
            .as_str()
            .ok_or("dependency cleanup job missing")?,
    )?;
    ensure!(
        cleaned["state"] == "completed"
            && !target.exists()
            && fs::read(&outside).map_err(|error| error.to_string())?
                == b"preserved external original",
        "exact dependency cleanup failed or altered another resource: {}",
        bounded_json(&cleaned)
    );
    for (path, bytes) in source_inputs.iter().zip(original_inputs) {
        ensure!(
            fs::read(path).map_err(|error| error.to_string())? == bytes,
            "dependency cleanup modified package or lock source"
        );
    }
    ensure!(
        linked.join(".git").is_file() && linked.join(".devcoordinator.toml").is_file(),
        "dependency cleanup removed checkout identity/configuration"
    );
    world
        .measurements
        .insert("repository_dependency_native_cleanup".into(), 1);
    world
        .measurements
        .insert("repository_dependency_refusal_classes".into(), 6);
    verify_cargo_target(world, &repository, &linked)
}

fn verify_cargo_target(world: &World, repository: &str, linked: &Path) -> Result<(), String> {
    let target = linked.join("target");
    fs::create_dir(&target).map_err(|error| error.to_string())?;
    let marker = target.join("CACHEDIR.TAG");
    let payload = target.join("built-object");
    let alias = target.join("built-object-link");
    let cache_tag = b"Signature: 8a477f597d28d172789f06886806bc55\n# Cargo cache directory tag\n";
    let rustc_info = target.join(".rustc_info.json");
    fs::write(&rustc_info, b"{}").map_err(|error| error.to_string())?;
    fs::write(&marker, cache_tag).map_err(|error| error.to_string())?;
    fs::write(&payload, [37; 8192]).map_err(|error| error.to_string())?;
    fs::hard_link(&payload, &alias).map_err(|error| error.to_string())?;
    for path in [&target, &marker, &payload, &rustc_info] {
        chown_path(path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    let inventory =
        super::super::storage_cases::adoption_inventory(world, repository, "linked-cargo-target")?;
    let original = inventory["artifacts"]
        .as_array()
        .ok_or("missing Cargo inventory")?
        .iter()
        .find(|row| row["name"] == "target" && row["kind"] == "build_output")
        .ok_or("Cargo target missing from discovery")?;
    let adopted = data(&world.call("storage.register", json!({
        "artifact_id":original["artifact_id"], "expected_revision":original["revision"],
        "repository_id":repository, "effect":"rebuildable", "reason":"Retire the exact generated Cargo fixture"
    }))?)?.clone();
    let id = adopted["artifact_id"]
        .as_str()
        .ok_or("missing Cargo artifact ID")?;
    let refresh = |key| -> Result<(Value, Value), String> {
        let current = world.call("storage.artifact.get", json!({"artifact_id":id}))?;
        super::super::storage_cases::refreshed_target(world, data(&current)?, key)
    };
    fs::write(&marker, b"wrong signature").map_err(|error| error.to_string())?;
    let (job, _) = refresh("invalid-cargo-tag")?;
    ensure!(
        job["state"] == "failed" && job["error_code"] == "repository_cargo_scope_unverified",
        "invalid Cargo marker result: {}",
        bounded_json(&job)
    );
    fs::write(&marker, cache_tag).map_err(|error| error.to_string())?;
    let outside = world.base.join("saved-cargo-object");
    fs::hard_link(&payload, &outside).map_err(|error| error.to_string())?;
    let (job, _) = refresh("external-cargo-alias")?;
    ensure!(
        job["state"] == "failed" && job["error_code"] == "external_alias",
        "external Cargo hardlink result: {}",
        bounded_json(&job)
    );
    fs::remove_file(outside).map_err(|error| error.to_string())?;
    let (job, observed) = refresh("valid-cargo-target")?;
    ensure!(
        job["state"] == "completed" && observed["deletable"] == true,
        "ignored Cargo target could not be retired: {}",
        bounded_json(&job)
    );
    let plan = data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        plan["ready"] == true,
        "Cargo retirement plan failed: {}",
        bounded_json(&plan)
    );
    let start = data(&world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"retire-cargo-target"}),
    )?)?
    .clone();
    let done = super::super::storage_cases::wait_job(
        world,
        start["job_id"]
            .as_str()
            .ok_or("missing Cargo cleanup job")?,
    )?;
    ensure!(
        done["state"] == "completed"
            && !target.exists()
            && linked.join("Cargo.toml").is_file()
            && linked.join(".git").is_file(),
        "Cargo cleanup failed or affected the checkout: {}",
        bounded_json(&done)
    );
    Ok(())
}
