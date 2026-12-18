use super::*;

const OUTPUT: &str = ".next-acceptance";
const CONFIG: &str = "next.config.mjs";

pub(super) fn source_inputs(world: &World) -> Result<(), String> {
    world.write_owned(
        "frontend/package.json",
        r#"{"dependencies":{"next":"16.0.4"}}"#,
    )?;
    world.write_owned(
        "frontend/next.config.mjs",
        "export default {distDir: process.env.NEXT_DIST || '.next', output: 'standalone'};\n",
    )?;
    world.git(&["add", "frontend/package.json", "frontend/next.config.mjs"])
}

fn scan(world: &World, repo: &Value, key: &str) -> Result<(), String> {
    let job = data(&world.call(
        "storage.scan",
        json!({"repository_id":repo,"idempotency_key":key}),
    )?)?
    .clone();
    let done = super::super::storage_cases::wait_job(
        world,
        job["job_id"].as_str().ok_or("missing scan")?,
    )?;
    ensure!(
        done["state"] == "completed",
        "next output scan failed: {}",
        bounded_json(&done)
    );
    super::super::storage_cases::wait_pending_scans(world)
}

fn artifacts(world: &World, repo: &Value, kind: &str, query: &str) -> Result<Vec<Value>, String> {
    data(&world.call(
        "storage.inventory",
        json!({"repository_id":repo,"kind":kind,"query":query,"limit":20}),
    )?)?["artifacts"]
        .as_array()
        .cloned()
        .ok_or_else(|| "inventory missing".into())
}

fn generated_markers(world: &World, name: &str) -> Result<Value, String> {
    let folder = format!("frontend/{name}");
    world.write_owned(
        &format!("{folder}/standalone/server.js"),
        "require('next');\n",
    )?;
    world.write_owned(
        &format!("{folder}/standalone/package.json"),
        r#"{"dependencies":{"next":"16.0.4"}}"#,
    )?;

    let file_names = [
        "BUILD_ID",
        "routes-manifest.json",
        "build-manifest.json",
        "server/pages-manifest.json",
    ];
    let files: Vec<_> = file_names.iter().map(|n| format!("{name}/{n}")).collect();
    for (marker, value) in [
        ("BUILD_ID", "fixture-next-build"),
        ("routes-manifest.json", r#"{"version":3,"staticRoutes":[]}"#),
        ("build-manifest.json", r#"{"pages":{"/_app":[]}}"#),
        ("server/pages-manifest.json", r#"{"/_app":"pages/_app.js"}"#),
    ] {
        world.write_owned(&format!("{folder}/{marker}"), value)?;
    }
    let manifest = json!({"version":1,"config":{"distDir":name,"configFileName":CONFIG,"output":"standalone"},"files":files});
    world.write_owned(
        &format!("{folder}/required-server-files.json"),
        manifest.to_string(),
    )?;
    Ok(manifest)
}

pub(super) fn governed_retirement(world: &mut World, registered: &Value) -> Result<(), String> {
    let repo = &registered["repository_id"];
    let folder = format!("frontend/{OUTPUT}");
    let previously_consented = legacy_standard_consent(world, repo, "standard-next-prior-to-scan")?;
    let nested = format!("{folder}/standalone/node_modules");
    world.write_owned(
        &format!("{nested}/library/index.js"),
        "export default 'traced';\n",
    )?;
    world.write_owned(
        &format!("{folder}/standalone/server.js"),
        "require('next');\n",
    )?;
    world.write_owned(
        &format!("{folder}/standalone/package.json"),
        r#"{"dependencies":{"next":"16.0.4"}}"#,
    )?;
    // The configuration is clean again, but its stat data no longer matches
    // the index. A Git refresh here invalidates our own checkout observation.
    File::open(world.repo.join("frontend").join(CONFIG))
        .and_then(|file| file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(100)))
        .map_err(|e| e.to_string())?;
    let index = world.repo.join(".git/index");
    let before = retained_state(&index)?;
    scan(world, repo, "next-prior-nested-inventory")?;
    ensure!(
        retained_state(&index)? == before,
        "scanning restored Next.js inputs changed the checkout index"
    );
    let scanned = data(&world.call(
        "storage.artifact.get",
        json!({"artifact_id":previously_consented["artifact_id"]}),
    )?)?
    .clone();
    ensure!(
        scanned["ownership"] == "cleanup_owned" && scanned["effect"] == "rebuildable",
        "ordinary inventory lost the prior standard build consent"
    );
    let old_child = artifacts(world, repo, "dependency_cache", &nested)?;
    ensure!(
        old_child.len() == 1 && old_child[0]["effect"] == "unknown",
        "prior registry must own exactly the unrecognized nested package tree"
    );
    let shared = world.base.join("shared-turbopack");
    fs::create_dir(&shared).map_err(|e| e.to_string())?;
    fs::write(shared.join("keep"), b"independent cache").map_err(|e| e.to_string())?;
    let cache_dir = world.repo.join(&folder).join("cache");
    fs::create_dir(&cache_dir).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(&shared, cache_dir.join("turbopack")).map_err(|e| e.to_string())?;
    let manifest = generated_markers(world, OUTPUT)?;
    generated_markers(world, ".next-delivery")?;
    generated_markers(world, ".next-tracked")?;
    generated_markers(world, ".next-linked")?;
    let symlink_marker = world
        .repo
        .join("frontend/.next-linked/required-server-files.json");
    let borrowed_marker = world.base.join("borrowed-next-manifest.json");
    fs::rename(&symlink_marker, &borrowed_marker).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(&borrowed_marker, &symlink_marker).map_err(|e| e.to_string())?;
    world.write_owned(
        "frontend/.next-tracked/source.txt",
        "this is a tracked source input",
    )?;
    world.git(&["add", "-f", "frontend/.next-tracked/source.txt"])?;
    // A copy of the marker in an unrelated directory must never confer scope.
    world.write_owned(
        "frontend/.next-unrelated/required-server-files.json",
        manifest.to_string(),
    )?;
    world.write_owned(
        "frontend/.next-unrelated/source.txt",
        "keep this unrelated directory",
    )?;
    scan(world, repo, "next-find-configured-output")?;
    ensure!(
        artifacts(world, repo, "build_output", ".next-tracked")?.is_empty(),
        "tracked source under generated markers acquired a disposal record"
    );
    ensure!(
        artifacts(world, repo, "build_output", ".next-linked")?.is_empty(),
        "borrowed manifest conferred ownership"
    );
    let parents = artifacts(world, repo, "build_output", &folder)?;
    ensure!(
        parents.len() == 1 && parents[0]["name"] == folder && parents[0]["effect"] == "rebuildable",
        "configured output was not discovered as a single rebuildable artifact"
    );
    ensure!(
        artifacts(world, repo, "build_output", ".next-unrelated")?.is_empty(),
        "unrelated output-name or marker conferred ownership"
    );
    let children = artifacts(world, repo, "dependency_cache", &nested)?;
    ensure!(
        children.len() == 1
            && children[0]["artifact_id"] == old_child[0]["artifact_id"]
            && children[0]["effect"] == "rebuildable",
        "the prior nested identity was lost"
    );
    let parent_id = &parents[0]["artifact_id"];
    let child_id = &children[0]["artifact_id"];
    for artifact in [&parents[0], &children[0]] {
        let registered=data(&world.call("storage.register",json!({"artifact_id":artifact["artifact_id"],"expected_revision":artifact["revision"],"repository_id":repo,"effect":"rebuildable","reason":"Retire the isolated project’s fully generated Next output"}))?)?.clone();
        let (job, fresh) = super::super::storage_cases::refreshed_target(
            world,
            &registered,
            &format!("next-recheck-{}", registered["artifact_id"]),
        )?;
        ensure!(
            job["state"] == "completed" && fresh["deletable"] == true,
            "targeted configured-output revalidation failed: {}",
            bounded_json(&job)
        );
    }
    let child =
        data(&world.call("storage.artifact.get", json!({"artifact_id":child_id}))?)?.clone();
    let pin = data(&world.call(
        "storage.protection.set",
        json!({"artifact_id":child_id,"expected_revision":child["revision"],"protected":true}),
    )?)?
    .clone();
    let protected =
        data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[parent_id]}))?)?.clone();
    ensure!(
        protected["ready"] == false && world.repo.join(&nested).is_dir(),
        "nested protection did not stop the parent"
    );
    data(&world.call(
        "storage.protection.set",
        json!({"artifact_id":child_id,"expected_revision":pin["revision"],"protected":false}),
    )?)?;
    let plan =
        data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[parent_id]}))?)?.clone();
    ensure!(
        plan["ready"] == true
            && plan["items"]
                .as_array()
                .is_some_and(|items| items.len() == 2
                    && [parent_id, child_id]
                        .iter()
                        .all(|id| items.iter().any(|v| v.get("artifact_id") == Some(*id)))),
        "normal parent plan did not bind both distinct identities: {}",
        bounded_json(&plan)
    );
    let start = data(&world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"retire-configured-next-output"}),
    )?)?
    .clone();
    let result = super::super::storage_cases::wait_job(
        world,
        start["job_id"].as_str().ok_or("missing job")?,
    )?;
    ensure!(
        result["state"] == "completed"
            && result["receipts"]
                .as_array()
                .is_some_and(|v| v.len() == 2 && v.iter().all(|r| r["status"] == "removed"))
            && !world.repo.join(&folder).exists()
            && world.repo.join("frontend/next.config.mjs").is_file()
            && world
                .repo
                .join("frontend/.next-unrelated/source.txt")
                .is_file(),
        "configured output was not removed at the public boundary: {}",
        bounded_json(&result)
    );
    ensure!(
        fs::read(shared.join("keep")).is_ok_and(|bytes| bytes == b"independent cache"),
        "retirement followed the generated cache symlink"
    );
    // A qualification can be published after discovery. Exercise the normal
    // storage RPC against a real projected release row in this private authority.
    let worktree = registered["worktree_id"]
        .as_str()
        .ok_or("missing worktree")?;
    let repository = repo.as_str().ok_or("missing repository")?;
    let receipt=json!({"checked_at_ms":1,"qualified":true,"target":"next-fixture","worktree_id":worktree,"run_id":"retained-next-fixture"}).to_string();
    world.authority()?.transaction(|db| {
        db.execute("INSERT INTO releases(release_id,repository_id,seq,name,kind,status,created_at,created_by,updated_at) VALUES('next-held-release',$1,12345,'Next delivery','native_console','delivered','t','fixture','t')",[repository])?;
        db.execute("INSERT INTO release_evidence(receipt_id,release_id,repository_id,receipt_json) VALUES('next-held-receipt','next-held-release',$1,$2)",devcoordinator2_persistence::params![repository,receipt])?;
        Ok(())
    }).map_err(|e|e.to_string())?;
    let (held_standard, _) = super::super::storage_cases::refreshed_target(
        world,
        &previously_consented,
        "standard-next-held-qualified-delivery",
    )?;
    ensure!(
        held_standard["state"] == "failed"
            && held_standard["error_code"] == "qualified_delivery_source"
            && world.repo.join("frontend/.next/BUILD_ID").is_file(),
        "qualified standard build lost delivery protection: {}",
        bounded_json(&held_standard)
    );
    world.measurements.insert(
        "legacy_standard_next_rescan_and_qualified_delivery".into(),
        2,
    );
    let held = artifacts(world, repo, "build_output", ".next-delivery")?;
    ensure!(held.len() == 1, "missing retained-output fixture");
    let attempt=world.call("storage.register",json!({"artifact_id":held[0]["artifact_id"],"expected_revision":held[0]["revision"],"repository_id":repo,"effect":"rebuildable","reason":"Verify late delivery protection"}))?;
    ensure!(
        attempt["error"]["message"] == "qualified_delivery_source"
            && world
                .repo
                .join("frontend/.next-delivery/BUILD_ID")
                .is_file()
            && world
                .repo
                .join("frontend/.next-tracked/source.txt")
                .is_file(),
        "delivery/source bytes were not protected: {}",
        bounded_json(&attempt)
    );
    world.measurements.insert(
        "configured_next_native_removal_receipts".into(),
        result["receipts"]
            .as_array()
            .expect("two verified receipts")
            .len() as u128,
    );
    world
        .measurements
        .insert("configured_next_nested_pin_and_delivery_refusals".into(), 2);
    world.measurements.insert(
        "configured_next_unrelated_tracked_and_borrowed_inputs_preserved".into(),
        3,
    );
    world
        .measurements
        .insert("configured_next_external_cache_preserved".into(), 1);
    Ok(())
}

const STANDARD_REASON: &str = "Verified independent recovery of the original standalone build";

/// Create genuine untyped consent while the producer configuration has local edits.
/// Restoring the committed configuration leaves all previously measured output intact.
fn legacy_standard_consent(world: &World, repo: &Value, scan_key: &str) -> Result<Value, String> {
    let folder = "frontend/.next";
    world.write_owned(
        "frontend/.next/standalone/node_modules/fixture/index.js",
        "generated",
    )?;
    // A prior agent could register an ordinary build before it had clean canonical
    // inputs. The output itself already exists and must not change after consent.
    let config_file = "frontend/next.config.mjs";
    let clean_config =
        fs::read_to_string(world.repo.join(config_file)).map_err(|e| e.to_string())?;
    world.write_owned(config_file, format!("{clean_config}// local config edit\n"))?;
    generated_markers(world, ".next")?;
    scan(world, repo, scan_key)?;
    let records = artifacts(world, repo, "build_output", folder)?;
    let legacy = records
        .iter()
        .find(|r| r["name"] == folder)
        .ok_or("missing standard output")?;
    ensure!(
        legacy["ownership"] == "unknown" && legacy["effect"] == "unknown",
        "expected legacy ownership"
    );
    let reason = STANDARD_REASON;
    let owned = data(&world.call("storage.register",json!({"artifact_id":legacy["artifact_id"],"expected_revision":legacy["revision"],"repository_id":repo,"effect":"rebuildable","reason":reason}))?)?.clone();
    world.write_owned(config_file, &clean_config)?;
    Ok(owned)
}

/// Reproduce the original public registration before typed standalone receipts existed.
pub(super) fn standard_retirement(world: &mut World, registered: &Value) -> Result<(), String> {
    let repo = &registered["repository_id"];
    let folder = "frontend/.next";
    let owned = legacy_standard_consent(world, repo, "standard-next-old-row")?;
    let generated = world
        .repo
        .join(folder)
        .join("standalone/node_modules/fixture/index.js");
    let original_time = fs::metadata(&generated)
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?;
    // A changed file remains changed even when the size and mtime match
    // the original. This registration has no byte proof of a later restore.
    for (bytes, key) in [
        (vec![b'x'; 8192], "standard-next-changed-output"),
        (b"generated".to_vec(), "standard-next-restored-bytes"),
        (b"rewritten".to_vec(), "standard-next-restored-time"),
    ] {
        fs::write(&generated, &bytes).map_err(|e| e.to_string())?;
        fs::File::open(&generated)
            .and_then(|f| f.set_modified(original_time))
            .map_err(|e| e.to_string())?;
        let (changed, held) = super::super::storage_cases::refreshed_target(world, &owned, key)?;
        ensure!(
            changed["state"] == "failed"
                && changed["error_code"] == "next_build_inputs_changed"
                && held["deletable"] == false
                && fs::read(&generated).map_err(|e| e.to_string())? == bytes,
            "a changed legacy output acquired consent: {}",
            bounded_json(&changed)
        );
        ensure!(
            changed["receipts"][0]["status"] == "blocked"
                && changed["receipts"][0]["code"] == changed["error_code"]
                && changed["recovery"]["retryable"] == false
                && changed["recovery"]["options"][0]["operation"] == "storage.artifact.get"
                && changed["recovery"]["options"][0]["target"] == owned["artifact_id"],
            "revalidation did not retain the refusal and identify the affected output: {}",
            bounded_json(&changed)
        );
    }
    // A routine inventory taken before the producer configuration is
    // clean must never authorize the new bytes by updating the old baseline.
    let config_file = "frontend/next.config.mjs";
    let clean_config =
        fs::read_to_string(world.repo.join(config_file)).map_err(|e| e.to_string())?;
    world.write_owned(config_file, format!("{clean_config}// local config edit\n"))?;
    scan(world, repo, "standard-next-untyped-rescan")?;
    let untyped = world.call(
        "storage.artifact.get",
        json!({"artifact_id":owned["artifact_id"]}),
    )?;
    world.write_owned(config_file, &clean_config)?;
    scan(world, repo, "standard-next-changed-rescan")?;
    let current = world.call(
        "storage.artifact.get",
        json!({"artifact_id":owned["artifact_id"]}),
    )?;
    let rewritten_held = data(&untyped)?["ownership"] != "cleanup_owned"
        && data(&untyped)?["deletable"] == false
        && data(&current)?["ownership"] != "cleanup_owned"
        && data(&current)?["deletable"] == false
        && fs::read(&generated).map_err(|e| e.to_string())? == b"rewritten";
    // Simulate a registration stored before native directory evidence existed.
    // An identical size and timestamp cannot stand in for that missing proof.
    let prior = legacy_standard_consent(world, repo, "standard-next-pre-upgrade")?;
    let prior_id = prior["artifact_id"]
        .as_str()
        .ok_or("missing legacy output")?;
    let stripped = world.authority()?.transaction(|db| {
        db.execute(
            "UPDATE storage_artifacts SET record_json=record_json-'directory_baseline' WHERE artifact_id=$1
             AND record_json->'directory_baseline' IS NOT NULL AND record_json->'next_output_baseline' IS NULL",
            [prior_id],
        ).map_err(devcoordinator2_control::database::DatabaseError::from)
    }).map_err(|e|e.to_string())?;
    ensure!(stripped == 1, "failed to create a pre-upgrade registration");
    let (missing, held) = super::super::storage_cases::refreshed_target(
        world,
        &prior,
        "standard-next-unproven-target",
    )?;
    scan(world, repo, "standard-next-unproven-rescan")?;
    let rescanned = world.call("storage.artifact.get", json!({"artifact_id":prior_id}))?;
    let missing_held = missing["state"] == "failed"
        && missing["error_code"] == "next_build_inputs_changed"
        && held["deletable"] == false
        && data(&rescanned)?["ownership"] != "cleanup_owned"
        && data(&rescanned)?["deletable"] == false
        && fs::read(&generated).map_err(|e| e.to_string())? == b"generated";
    ensure!(
        rewritten_held && missing_held,
        "an old disposal approval transferred without matching proof (rewrite held {}, missing evidence held {})",
        rewritten_held,
        missing_held
    );
    let history = world.call("storage.history", json!({"artifact_id":prior_id}))?;
    ensure!(
        data(&history)?["jobs"]
            .as_array()
            .is_some_and(
                |jobs| jobs.iter().any(|job| job["job_id"] == missing["job_id"]
                    && job["receipts"] == missing["receipts"]
                    && job["error_code"] == missing["error_code"]
                    && job.get("recovery").is_none())
            ),
        "job status guidance changed the historical revalidation evidence"
    );
    // Recreate the independently reviewed fixture with fresh, explicit
    // registration. This output must stay untouched throughout revalidation.
    let owned = legacy_standard_consent(world, repo, "standard-next-unchanged")?;
    let (observed, fresh) =
        super::super::storage_cases::refreshed_target(world, &owned, "standard-next-targeted")?;
    ensure!(
        observed["state"] == "completed"
            && fresh["ownership"] == "cleanup_owned"
            && fresh["artifact_id"] == owned["artifact_id"]
            && fresh["deletable"] == true,
        "previously consented standard output failed targeted revalidation: {}",
        bounded_json(&observed)
    );
    let proof = world.authority()?.read(|db| {
        db.query_row("SELECT record_json->>'disposal_reason',record_json->>'next_output_baseline' FROM storage_artifacts WHERE artifact_id=$1", [owned["artifact_id"].as_str().unwrap_or("")], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?))).map_err(devcoordinator2_control::database::DatabaseError::from)
    }).map_err(|e|e.to_string())?;
    ensure!(
        proof.0 == STANDARD_REASON && proof.1.as_ref().is_some_and(|s| s.len() == 64),
        "registration or bound build identity lost"
    );
    let id = fresh["artifact_id"]
        .as_str()
        .ok_or("missing standard artifact ID")?;
    let pin = data(&world.call(
        "storage.protection.set",
        json!({"artifact_id":id,"expected_revision":fresh["revision"],"protected":true}),
    )?)?
    .clone();
    let plan = data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        plan["ready"] == false && world.repo.join(folder).is_dir(),
        "pin failed to retain the standard output"
    );
    data(&world.call(
        "storage.protection.set",
        json!({"artifact_id":id,"expected_revision":pin["revision"],"protected":false}),
    )?)?;
    let right_root = world
        .repo
        .to_str()
        .ok_or("fixture root not UTF-8")?
        .to_owned();
    let wrong_root = world
        .base
        .to_str()
        .ok_or("fixture base not UTF-8")?
        .to_owned();
    let set_root = |root: &str| {
        world.authority()?.transaction(|db| {
        db.execute("UPDATE storage_artifacts SET record_json=jsonb_set(record_json,'{locator,root}',to_jsonb($1::text)) WHERE artifact_id=$2", [root,id])?;Ok(())
    }).map_err(|e|e.to_string())
    };
    set_root(&wrong_root)?;
    let (wrong, _) = super::super::storage_cases::refreshed_target(
        world,
        &fresh,
        "standard-next-wrong-checkout",
    )?;
    set_root(&right_root)?;
    ensure!(
        wrong["state"] == "failed"
            && wrong["error_code"] == "repository_dependency_scope_unverified"
            && world.repo.join(folder).is_dir(),
        "mismatched registered source root was accepted: {}",
        bounded_json(&wrong)
    );
    // The working copy alone can look clean despite a staged edit, or
    // Git can be configured to hide edits to one of the producer inputs.
    let assert_held = |key: &str| -> Result<(), String> {
        let (blocked, held) = super::super::storage_cases::refreshed_target(
            world,
            &fresh,
            &format!("standard-next-{key}"),
        )?;
        ensure!(
            blocked["state"] == "failed"
                && blocked["error_code"] == "next_build_inputs_unverified"
                && held["deletable"] == false
                && world.repo.join(folder).is_dir(),
            "unverified {key} Next input was accepted: {}",
            bounded_json(&blocked)
        );
        Ok(())
    };
    world.write_owned(config_file, format!("{clean_config}// staged edit\n"))?;
    world.git(&["add", "--", config_file])?;
    world.write_owned(config_file, &clean_config)?;
    assert_held("staged")?;
    world.git(&["add", "--", config_file])?;
    for flag in ["assume-unchanged", "skip-worktree"] {
        world.git(&["update-index", &format!("--{flag}"), "--", config_file])?;
        assert_held(flag)?;
        world.git(&["update-index", &format!("--no-{flag}"), "--", config_file])?;
    }
    let (restored, _) = super::super::storage_cases::refreshed_target(
        world,
        &fresh,
        "standard-next-restored-root",
    )?;
    ensure!(
        restored["state"] == "completed",
        "restoring fixture source failed: {}",
        bounded_json(&restored)
    );
    let plan = data(&world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?)?.clone();
    ensure!(
        plan["ready"] == true
            && plan["items"]
                .as_array()
                .is_some_and(|v| v.len() == 1 && v[0]["artifact_id"] == id),
        "standard output plan does not match historical inventory: {}",
        bounded_json(&plan)
    );
    let job = data(&world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-registered-standard-next"}),
    )?)?
    .clone();
    let done =
        super::super::storage_cases::wait_job(world, job["job_id"].as_str().ok_or("missing job")?)?;
    ensure!(
        done["state"] == "completed"
            && done["receipts"][0]["artifact_id"] == id
            && done["receipts"][0]["status"] == "removed"
            && !world.repo.join(folder).exists()
            && world.repo.join("frontend/next.config.mjs").is_file(),
        "standard output was not retired cleanly: {}",
        bounded_json(&done)
    );
    world.measurements.insert(
        "legacy_standard_next_removed_with_original_consent".into(),
        1,
    );
    world.measurements.insert(
        "legacy_standard_next_pin_and_wrong_source_refusals".into(),
        2,
    );
    Ok(())
}
