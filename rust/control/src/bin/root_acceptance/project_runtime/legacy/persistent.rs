//! Only synthetic, marker-bound checkout data is used in this journey.
use super::*;

pub(super) fn seed(
    world: &World,
    root: &Path,
    relative: &str,
    contents: &str,
) -> Result<PathBuf, String> {
    let gid = world.harness.caller_gid;
    fs::set_permissions(root, fs::Permissions::from_mode(0o2770)).map_err(|e| e.to_string())?;
    run_status(
        "/usr/bin/setfacl",
        &[
            "-m",
            &format!("d:u::rwx,d:g::rwx,d:g:{gid}:rwx,d:m::rwx,d:o::---"),
            root.to_str().ok_or("invalid checkout path")?,
        ],
    )?;
    run_as(
        world.harness.caller_uid,
        gid,
        root,
        "/usr/bin/mkdir",
        &["-p", "--", "var/private"],
        &world.base,
    )?;
    let path = root.join(relative);
    for parent in path.ancestors().skip(1).take(3) {
        let st = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
        ensure!(
            st.uid() == world.harness.caller_uid && st.gid() == gid && st.mode() & 0o7777 == 0o2770,
            "fixture lost inherited group or directory mode"
        );
    }
    fs::write(&path, contents).map_err(|e| e.to_string())?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    chown_path(&path, world.harness.caller_uid, gid)?;
    let acl = command_stdout(
        "/usr/bin/getfacl",
        &["-ncp", path.to_str().ok_or("invalid fixture path")?],
    )?;
    ensure!(
        acl.contains(&format!("group:{gid}:rwx")) && acl.contains("mask::---"),
        "fixture data did not retain the inherited ACL with private mode"
    );
    Ok(path)
}

fn file_pin(path: &Path) -> Result<Value, String> {
    let st = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    Ok(json!({
        "pin":pin(path)?, "size":st.len(),
        "mtime_seconds":st.mtime(), "mtime_nanoseconds":st.mtime_nsec(),
        "ctime_seconds":st.ctime(), "ctime_nanoseconds":st.ctime_nsec()
    }))
}

pub(super) fn review(
    world: &World,
    rt: &Runtime,
    dir: &Path,
    request: &Value,
    reviewed: &mut Value,
    path: &Path,
) -> Result<(), String> {
    let id = request["deployment_id"]
        .as_str()
        .ok_or("missing request ID")?;
    let reject = |proof: &Value, reason: &str| {
        write_review(dir, id, proof)?;
        refuse(world, rt, proof, request.clone(), reason)
    };
    let mut old = reviewed.clone();
    for hop in old["handover"]["successors"].as_array_mut().unwrap() {
        hop.as_object_mut()
            .unwrap()
            .remove("deployment_spec_sha256");
    }
    old["parents"].as_array_mut().unwrap().retain(|entry| {
        !Path::new(entry["path"].as_str().unwrap()).starts_with(world.repo.join("var"))
    });
    reject(
        &old,
        "stateless v2 proof does not authorize a declared file",
    )?;

    reviewed["version"] = json!(3);
    reviewed["persistent_file"] = file_pin(path)?;
    for (field, label) in [
        ("/source_revision", "stale daemon source"),
        ("/deployment_spec_sha256", "changed saved declaration"),
        (
            "/handover/successors/0/deployment_spec_sha256",
            "changed intermediate owner",
        ),
        (
            "/handover/successors/1/deployment_spec_sha256",
            "changed serving owner",
        ),
    ] {
        let mut wrong = reviewed.clone();
        let value = wrong.pointer_mut(field).ok_or("missing review field")?;
        *value = json!("0".repeat(value.as_str().unwrap().len()));
        reject(&wrong, label)?;
    }
    let mut wrong = reviewed.clone();
    wrong["persistent_file"]["pin"]["path"] = json!(world.repo.join("../foreign"));
    reject(&wrong, "unsafe data path")?;
    let consumer = File::open(path).map_err(|e| e.to_string())?;
    reject(reviewed, "active data consumer")?;
    drop(consumer);

    let held = world.base.join("saved-private-file");
    fs::rename(path, &held).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(&held, path).map_err(|e| e.to_string())?;
    reject(reviewed, "symlinked data")?;
    fs::remove_file(path).map_err(|e| e.to_string())?;
    fs::rename(&held, path).map_err(|e| e.to_string())?;
    fs::hard_link(path, &held).map_err(|e| e.to_string())?;
    reviewed["persistent_file"] = file_pin(path)?;
    reject(reviewed, "hard-linked data")?;
    fs::remove_file(&held).map_err(|e| e.to_string())?;
    reviewed["persistent_file"] = file_pin(path)?;
    // Even an in-place, same-size rewrite with restored mtime invalidates the
    // private evidence. Re-review only after restoring the synthetic payload.
    let modified = fs::metadata(path)
        .and_then(|s| s.modified())
        .map_err(|e| e.to_string())?;
    fs::write(path, b"different content").map_err(|e| e.to_string())?;
    File::open(path)
        .and_then(|f| f.set_modified(modified))
        .map_err(|e| e.to_string())?;
    reject(reviewed, "concurrently rewritten data")?;
    fs::write(path, b"predecessor state").map_err(|e| e.to_string())?;
    reviewed["persistent_file"] = file_pin(path)?;
    let digest = write_review(dir, id, reviewed)?;
    let collision = rt
        .backing
        .with_file_name(format!(".dc2-preserved-{id}-{digest}"));
    fs::create_dir(&collision).map_err(|e| e.to_string())?;
    refuse(
        world,
        rt,
        reviewed,
        request.clone(),
        "occupied preservation destination",
    )?;
    fs::remove_dir(collision).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn remove_sibling_cache(world: &World, repo: &str) -> Result<(), String> {
    // Verify the ordinary storage path *before* refreshing the Explorer.
    // The durable data hold must not freeze unrelated disposable artifacts.
    world.write_owned("var/cache/build/output", b"temporary output")?;
    data(&world.call(
        "storage.roots.set",
        json!({
            "repository_id":repo,"expected_revision":0,"label":"Retired checkout cache",
            "path":world.repo.join("var/cache"),"kind":"dependency_cache"
        }),
    )?)?;
    let response = storage_cases::scanned(world, repo, "retired-checkout-cache")?;
    let cache = response["artifacts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["kind"] == "dependency_cache" && r["name"] == "build")
        })
        .ok_or("sibling cache absent from storage inventory")?;
    let plan = world.call(
        "storage.cleanup.plan",
        json!({"artifact_ids":[cache["artifact_id"]]}),
    )?;
    ensure!(
        data(&plan)?["ready"] == true,
        "sibling cache was not independently disposable"
    );
    let started = world.call(
        "storage.cleanup.start",
        json!({
            "plan_id":data(&plan)?["plan_id"], "idempotency_key":"remove-retired-sibling-cache"
        }),
    )?;
    let completed = storage_cases::wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("missing sibling cleanup job")?,
    )?;
    ensure!(
        completed["state"] == "completed" && absent(&world.repo.join("var/cache/build")),
        "retained data hold blocked unrelated cache cleanup"
    );
    Ok(())
}

pub(super) fn check_protection(
    world: &World,
    project: &str,
    worktree: &str,
    id: &str,
    digest: &str,
    relative: &str,
) -> Result<(), String> {
    let db = world.authority()?;
    let kept = db.read(|c| {
        c.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key=$1 AND value::jsonb->>'worktree_id'=$2 AND value::jsonb#>>'{retained_file,relative}'=$3)",
            devcoordinator2_control::database::params![format!("retired_process_data:{id}:{digest}"),worktree,relative], |r|r.get::<_,bool>(0)).map_err(Into::into)
    }).map_err(|e|e.to_string())?;
    db.close().map_err(|e| e.to_string())?;
    ensure!(kept, "missing durable private file hold");
    let refresh = world.call("project.refresh", json!({"project_id":project,"include_remote":false,"idempotency_key":"retained-process-inventory"}))?;
    let job = &data(&refresh)?["job_id"];
    let result = wait_for_value(
        "retained process inventory",
        Duration::from_secs(60),
        || {
            let response = world.call(
                "project.job.status",
                json!({"project_id":project,"job_id":job}),
            )?;
            let observed = data(&response)?;
            Ok(matches!(
                observed["state"].as_str(),
                Some("succeeded" | "failed" | "partial")
            )
            .then(|| observed.clone()))
        },
    )?;
    ensure!(
        result["state"] == "succeeded",
        "post-retirement inventory failed"
    );
    let copy = world.call(
        "project.checkout.get",
        json!({"project_id":project,"worktree_id":worktree}),
    )?;
    let copy = data(&copy)?;
    ensure!(
        copy["can_remove"] == false
            && copy["protection_reasons"]
                .as_array()
                .is_some_and(|reasons| reasons
                    .iter()
                    .any(|r| r == "checkout contains retained process data"))
            && !copy.to_string().contains(relative),
        "post-retirement checkout protection or redaction failed"
    );
    Ok(())
}
