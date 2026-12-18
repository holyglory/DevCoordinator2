//! The real exact-directory observation journey uses only marker-owned data.
use super::*;

pub(super) fn run(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    super::storage_cases::start_fixture_engine(world)?;
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repository = data(&registered)?["repository_id"]
        .as_str()
        .ok_or("directory fixture repository missing")?
        .to_owned();
    let staging = world.base.join("staging");
    let target = staging.join("reviewed-original");
    let sibling = staging.join("unrelated-original");
    for path in [&staging, &target, &sibling] {
        fs::create_dir(path).map_err(|error| error.to_string())?;
        chown_path(path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    for path in [&target, &sibling] {
        fs::write(path.join("derived.bin"), vec![31u8; 8192]).map_err(|error| error.to_string())?;
        chown_path(
            &path.join("derived.bin"),
            world.harness.caller_uid,
            world.harness.caller_gid,
        )?;
    }
    let configured = data(&world.call(
        "storage.roots.set",
        json!({
            "repository_id":repository,"expected_revision":0,
            "label":"Reviewed native directory fixture","path":staging,"kind":"unknown"
        }),
    )?)?
    .clone();
    let inventory = adoption_inventory(world, &repository, "neutral-staging-initial")?;
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("directory rows missing")?;
    let original = rows
        .iter()
        .find(|row| row["name"] == "reviewed-original")
        .ok_or("neutral staging target missing")?
        .clone();
    let unowned = rows
        .iter()
        .find(|row| row["name"] == "unrelated-original")
        .ok_or("unowned sibling missing")?
        .clone();
    let refused = world.call(
        "storage.revalidate",
        json!({
            "artifact_id":unowned["artifact_id"],"expected_revision":unowned["revision"],
            "idempotency_key":"unowned-directory-cannot-gain-ownership"
        }),
    )?;
    ensure!(
        error_code(&refused) == Some("storage_blocked")
            && refused["error"]["message"] == "revalidation_target_unsupported",
        "unowned neutral directory acquired target refresh authority"
    );
    ensure!(
        original["kind"] == "unknown" && original["ownership"] == "unknown",
        "neutral fixture was already granted ownership"
    );
    let adopted = data(&world.call(
        "storage.register",
        json!({
            "artifact_id":original["artifact_id"],"expected_revision":original["revision"],
            "repository_id":repository,"effect":"rebuildable",
            "reason":"Reviewed disposable native staging fixture"
        }),
    )?)?
    .clone();
    let id = adopted["artifact_id"]
        .as_str()
        .ok_or("directory identity missing")?;
    ensure!(
        adopted["group_id"] == configured["root_id"],
        "adopted staging directory lost its exact configured root"
    );
    world.authority()?.transaction(|connection| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        connection.execute(
            "UPDATE storage_artifacts SET record_json=jsonb_set(record_json,'{artifact,verified_at_ms}',to_jsonb($1::bigint)) WHERE artifact_id=$2",
            devcoordinator2_control::database::params![now as i64 - 3*3_600_000,id],
        )?;
        Ok(())
    }).map_err(|error| error.to_string())?;
    let stale = data(&world.call("storage.artifact.get", json!({"artifact_id":id}))?)?.clone();
    ensure!(
        stale["deletable"] == false
            && stale["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.contains(&json!("checks_expired"))),
        "expired native directory observation was not reproduced"
    );
    let (job, refreshed) = super::storage_cases::refreshed_target(
        world,
        &stale,
        "refresh-only-reviewed-native-directory",
    )?;
    ensure!(
        job["state"] == "completed"
            && job["receipts"][0]["status"] == "revalidated"
            && refreshed["deletable"] == true
            && refreshed["ownership"] == "cleanup_owned"
            && refreshed["effect"] == "rebuildable"
            && target.is_dir()
            && sibling.join("derived.bin").is_file(),
        "exact native directory observation failed or changed data: {}",
        bounded_json(&job)
    );
    ensure!(
        job["reclaimed_bytes"] == 0 && job["receipts"][0]["removed_at_ms"].is_null(),
        "directory observation performed cleanup"
    );
    let repeated = data(&world.call(
        "storage.revalidate",
        json!({
            "artifact_id":id,"expected_revision":stale["revision"],
            "idempotency_key":"refresh-only-reviewed-native-directory"
        }),
    )?)?
    .clone();
    ensure!(
        repeated["job_id"] == job["job_id"],
        "directory refresh did not recover its successful receipt before revision checking"
    );
    let stale_again = world.call(
        "storage.revalidate",
        json!({
            "artifact_id":id,"expected_revision":stale["revision"],
            "idempotency_key":"stale-directory-revision-is-refused"
        }),
    )?;
    ensure!(
        error_code(&stale_again) == Some("storage_conflict"),
        "a new directory refresh accepted a stale revision"
    );
    let current = || -> Result<Value, String> {
        Ok(data(&world.call("storage.artifact.get", json!({"artifact_id":id}))?)?.clone())
    };
    let blocked = |key: &str, reasons: &[&str]| -> Result<(), String> {
        let (job, after) = super::storage_cases::refreshed_target(world, &current()?, key)?;
        ensure!(
            job["state"] == "failed"
                && after["verified_at_ms"].is_null()
                && reasons.iter().any(|reason| job["error_code"] == *reason),
            "unsafe exact directory was refreshed for {}: {}",
            key,
            bounded_json(&job)
        );
        ensure!(
            target.is_dir() && target.join("derived.bin").is_file(),
            "blocked observation changed source data"
        );
        Ok(())
    };
    let before = current()?;
    data(&world.call(
        "storage.protection.set",
        json!({
            "artifact_id":id,"expected_revision":before["revision"],"protected":true
        }),
    )?)?;
    blocked(
        "protected-directory-stays-protected",
        &["explicitly_protected", "protected_shared_data"],
    )?;
    data(&world.call(
        "storage.protection.set",
        json!({
            "artifact_id":id,"expected_revision":current()?["revision"],"protected":false
        }),
    )?)?;
    let lease = data(&world.call(
        "storage.lease.set",
        json!({
            "artifact_ids":[id],"duration_seconds":60
        }),
    )?)?
    .clone();
    blocked("leased-directory-remains-in-use", &["active_lease"])?;
    data(&world.call(
        "storage.lease.release",
        json!({"lease_id":lease["lease_id"]}),
    )?)?;
    let sensitive = target.join("credentials.json");
    fs::write(&sensitive, b"synthetic private data\n").map_err(|e| e.to_string())?;
    let sensitive_result = blocked(
        "credential-content-never-gains-disposal",
        &["protected_source_or_credentials"],
    );
    fs::remove_file(sensitive).map_err(|e| e.to_string())?;
    sensitive_result?;
    fs::create_dir(target.join(".git")).map_err(|e| e.to_string())?;
    let git_result = blocked("nested-git-keeps-source-protection", &["nested_repository"]);
    fs::remove_dir(target.join(".git")).map_err(|e| e.to_string())?;
    git_result?;
    let outside = world.base.join("retained-external-file");
    fs::write(&outside, b"external fixture bytes\n").map_err(|e| e.to_string())?;
    let hardlink = target.join("external-alias.bin");
    fs::hard_link(&outside, &hardlink).map_err(|e| e.to_string())?;
    let alias_result = blocked(
        "external-hardlink-never-gains-disposal",
        &["external_alias"],
    );
    fs::remove_file(hardlink).map_err(|e| e.to_string())?;
    alias_result?;
    let fifo = target.join("special-pipe");
    run_status("mkfifo", &[fifo.to_str().ok_or("fixture path invalid")?])?;
    let fifo_result = blocked("special-file-never-gains-disposal", &["special_file"]);
    fs::remove_file(fifo).map_err(|e| e.to_string())?;
    fifo_result?;
    let replacement = staging.join("saved-physical-target");
    fs::rename(&target, &replacement).map_err(|e| e.to_string())?;
    fs::create_dir(&target).map_err(|e| e.to_string())?;
    fs::write(target.join("derived.bin"), vec![31u8; 8192]).map_err(|e| e.to_string())?;
    let replaced = blocked(
        "same-path-recreated-directory-is-not-adopted",
        &["identity_changed"],
    );
    fs::remove_file(target.join("derived.bin")).map_err(|e| e.to_string())?;
    fs::remove_dir(&target).map_err(|e| e.to_string())?;
    fs::rename(replacement, &target).map_err(|e| e.to_string())?;
    replaced?;
    let mount_source = world.base.join("mount-source");
    let mount_target = target.join("nested-mount");
    fs::create_dir(&mount_source).map_err(|e| e.to_string())?;
    fs::create_dir(&mount_target).map_err(|e| e.to_string())?;
    run_status(
        "mount",
        &[
            "--bind",
            mount_source.to_str().unwrap(),
            mount_target.to_str().unwrap(),
        ],
    )?;
    let mounted = blocked(
        "nested-mount-remains-protected",
        &["mounted_path", "directory_changed", "unexpected_filesystem"],
    );
    run_status("umount", &[mount_target.to_str().unwrap()])?;
    fs::remove_dir(mount_target).map_err(|e| e.to_string())?;
    mounted?;
    let saved_root = world.base.join("original-staging-root");
    fs::rename(&staging, &saved_root).map_err(|e| e.to_string())?;
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    fs::rename(saved_root.join("reviewed-original"), &target).map_err(|e| e.to_string())?;
    fs::rename(saved_root.join("unrelated-original"), &sibling).map_err(|e| e.to_string())?;
    let changed_root = blocked(
        "changed-configured-root-cannot-refresh-old-membership",
        &[
            "configured_root_identity_changed",
            "revalidation_inputs_changed",
        ],
    );
    fs::rename(&target, saved_root.join("reviewed-original")).map_err(|e| e.to_string())?;
    fs::rename(&sibling, saved_root.join("unrelated-original")).map_err(|e| e.to_string())?;
    fs::remove_dir(&staging).map_err(|e| e.to_string())?;
    fs::rename(saved_root, &staging).map_err(|e| e.to_string())?;
    changed_root?;
    let (recovered, final_row) = super::storage_cases::refreshed_target(
        world,
        &current()?,
        "fresh-observation-after-real-guards-clear",
    )?;
    ensure!(
        recovered["state"] == "completed"
            && final_row["deletable"] == true
            && final_row["artifact_id"] == adopted["artifact_id"]
            && outside.is_file(),
        "cleared fixture could not be observed without changing identity or external data"
    );
    // A long-running whole scan can finish after its initial observation has
    // expired. Exact observation must stamp its final fresh guards instead.
    let started_at = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    super::storage_cases::set_clock(world, started_at)?;
    let barrier = world.state.join("storage-pause-revalidation");
    let pause_at_final_probe = |key: &str| -> Result<String, String> {
        fs::write(&barrier, key).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(barrier.with_extension("ready"));
        let before = current()?;
        let pending = data(&world.call(
            "storage.revalidate",
            json!({
                "artifact_id":id,"expected_revision":before["revision"],"idempotency_key":key
            }),
        )?)?["job_id"]
            .as_str()
            .ok_or("revalidation has no identity")?
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(30);
        while fs::read_to_string(barrier.with_extension("ready"))
            .ok()
            .as_deref()
            != Some(&pending)
        {
            ensure!(
                Instant::now() < deadline,
                "directory final-probe barrier not reached"
            );
            thread::sleep(Duration::from_millis(25));
        }
        Ok(pending)
    };
    let pending = pause_at_final_probe("directory-final-guard-time")?;
    let final_time = started_at + 3 * 3_600_000;
    super::storage_cases::set_clock(world, final_time)?;
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    let result = super::storage_cases::wait_job(world, &pending)?;
    let final_observation = current()?;
    ensure!(
        result["state"] == "completed"
            && final_observation["verified_at_ms"] == final_time
            && final_observation["deletable"] == true
            && target.is_dir(),
        "exact directory observation reused its expired start timestamp: {}",
        bounded_json(&result)
    );
    // At this point only the last safety observation is left. A new
    // active-use lease must hold the directory even if the request raced it.
    let pending = pause_at_final_probe("directory-lease-at-final-probe")?;
    let response = world.call(
        "storage.lease.set",
        json!({"artifact_ids":[id],"duration_seconds":21600}),
    );
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    let outcome = super::storage_cases::wait_job(world, &pending)?;
    let lease = data(&response?)?.clone();
    let held = current()?;
    ensure!(
        outcome["state"] == "failed"
            && matches!(
                outcome["error_code"].as_str(),
                Some("artifact_changed" | "active_lease")
            )
            && outcome["receipts"][0]["status"] == "blocked"
            && outcome["receipts"][0]["artifact_id"] == id
            && held["deletable"] == false
            && held["automatic_eligible"] == false
            && held["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.iter().any(|r| r == "active_lease"))
            && target.join("derived.bin").is_file(),
        "concurrent protection was not retained across the final observation"
    );
    data(&world.call(
        "storage.lease.release",
        json!({"lease_id":lease["lease_id"]}),
    )?)?;
    world
        .measurements
        .insert("directory_observation_successes".into(), 3);
    world
        .measurements
        .insert("directory_native_refusal_classes".into(), 10);
    Ok(())
}

#[path = "directory_revalidation/hardlinks.rs"]
mod hardlinks;

#[path = "directory_revalidation/repository_dependencies.rs"]
mod repository_dependencies;

// A scan requested by registration may start during the explicit scan.
// Take the approval snapshot after both. The ordering scenarios elsewhere
// intentionally keep their scans concurrent.
fn adoption_inventory(world: &World, repository: &str, key: &str) -> Result<Value, String> {
    super::storage_cases::complete_scan(world, repository, key)?;
    super::storage_cases::wait_pending_scans(world)?;
    super::storage_cases::inventory(world, repository)
}

pub(super) fn internal_hardlinks(world: &mut World) -> Result<(), String> {
    hardlinks::run(world)
}

pub(super) fn repository_dependencies(world: &mut World) -> Result<(), String> {
    repository_dependencies::run(world)
}
