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
    Ok(())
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

pub(super) fn governed_retirement(world: &World, registered: &Value) -> Result<(), String> {
    let repo = &registered["repository_id"];
    let folder = format!("frontend/{OUTPUT}");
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
    scan(world, repo, "next-prior-nested-inventory")?;
    let old_child = artifacts(world, repo, "dependency_cache", &nested)?;
    ensure!(
        old_child.len() == 1 && old_child[0]["effect"] == "unknown",
        "prior registry must own exactly the unrecognized nested package tree"
    );
    let file_names = [
        "BUILD_ID",
        "routes-manifest.json",
        "build-manifest.json",
        "server/pages-manifest.json",
    ];
    let files: Vec<_> = file_names.iter().map(|n| format!("{OUTPUT}/{n}")).collect();
    for (name, value) in [
        ("BUILD_ID", "fixture-next-build"),
        ("routes-manifest.json", r#"{"version":3,"staticRoutes":[]}"#),
        ("build-manifest.json", r#"{"pages":{"/_app":[]}}"#),
        ("server/pages-manifest.json", r#"{"/_app":"pages/_app.js"}"#),
    ] {
        world.write_owned(&format!("{folder}/{name}"), value)?;
    }
    let manifest = json!({"version":1,"config":{"distDir":OUTPUT,"configFileName":CONFIG,"output":"standalone"},"files":files});
    world.write_owned(
        &format!("{folder}/required-server-files.json"),
        manifest.to_string(),
    )?;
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
    Ok(())
}
