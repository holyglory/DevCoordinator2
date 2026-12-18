use super::*;
use devcoordinator2_control::deployment_state::{
    DeploymentStore, ObservedContainerInput, ObservedDeploymentInput,
};

// This ordering scenario deliberately holds one scan while another performs
// a complete discovery. Keep its fixture watchdog aligned with wait_job's
// five-minute acceptance budget so host I/O pressure cannot make the paused
// scan fail before the fresh observation completes.
const ORDERING_SCAN_BUDGET: Duration = Duration::from_secs(300);

pub(super) fn start_fixture_engine(world: &mut World) -> Result<String, String> {
    let runtime = tempfile::Builder::new()
        .prefix("dc2-builder-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let exec_root = runtime.path().join("exec");
    world.builder_runtime = Some(runtime);
    let socket = world.base.join("builder.sock");
    let config = world.base.join("builder.json");
    write_private_json(&config, &json!({}))?;
    let namespace = format!("{}-builder", world.unit_prefix);
    let unit = format!(
        "devcoordinator2-rustint-builder-{}.service",
        world
            .unit_prefix
            .trim_start_matches("devcoordinator2-rustint-")
            .trim_end_matches("-test")
    );
    if !world.cleanup_fixture_units.contains(&unit) {
        world.cleanup_fixture_units.push(unit.clone());
    }
    run_status(
        "systemd-run",
        &[
            "--quiet",
            "--collect",
            &format!("--unit={unit}"),
            "--property=Type=notify",
            "--property=TimeoutStartSec=90",
            "--property=TimeoutStopSec=15",
            "--property=PrivateNetwork=yes",
            "/usr/sbin/dockerd",
            "--config-file",
            config.to_str().unwrap(),
            "--host",
            &format!("unix://{}", socket.display()),
            "--data-root",
            world.base.join("builder-data").to_str().unwrap(),
            "--exec-root",
            exec_root.to_str().unwrap(),
            "--pidfile",
            world.base.join("builder.pid").to_str().unwrap(),
            "--containerd-namespace",
            &namespace,
            "--containerd-plugins-namespace",
            &format!("{namespace}-plugins"),
            "--bridge=none",
            "--iptables=false",
            "--ip-masq=false",
            "--storage-driver=vfs",
        ],
    )?;
    write_private_json(
        &world.state.join("storage-fixture-engine.json"),
        &json!(socket),
    )?;
    Ok(format!("unix://{}", socket.display()))
}

fn fixture_observation(host: &str, kind: &str, identity: &str) -> Result<Value, String> {
    let name = match kind {
        "container" => "CONTAINER_FORMAT",
        "network" => "NETWORK_FORMAT",
        _ => return Err("unsupported fixture observation".into()),
    };
    let prefix = format!("const {name}: &str = r#\"");
    let format = include_str!("../../storage/native/docker.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix(&prefix)
                .and_then(|v| v.strip_suffix("\"#;"))
        })
        .ok_or("production Docker observation template missing")?;
    let output = Command::new("docker")
        .args([
            "--host", host, kind, "inspect", "--format", format, identity,
        ])
        .output()
        .map_err(|error| error.to_string())?;
    ensure!(
        output.status.success(),
        "unlabeled {} observation failed",
        kind
    );
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

pub(super) fn engine_cache_cleanup(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    let host = start_fixture_engine(world)?;
    let registration = world.call("repository.register", json!({"path":world.repo}))?;
    let repository = data(&registration)?["repository_id"]
        .as_str()
        .ok_or("fixture repository missing")?
        .to_owned();
    let label = format!("devcoordinator2.instance={}", world.unit_prefix);
    let network = format!("{}-network", world.unit_prefix);
    run_status(
        "docker",
        &[
            "--host", &host, "network", "create", "--label", &label, &network,
        ],
    )?;
    let mut tags = Vec::new();
    for name in ["selected", "retained", "unlabeled"] {
        let context = world.repo.join(name);
        fs::create_dir(&context).map_err(|e| e.to_string())?;
        fs::write(
            context.join("Dockerfile"),
            "FROM scratch\nCOPY payload /payload\n",
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            context.join("payload"),
            format!("{}-{name}", world.unit_prefix),
        )
        .map_err(|e| e.to_string())?;
        let tag = format!("{}-{name}:fixture", world.unit_prefix);
        let mut arguments = vec!["--host", &host, "build", "--network=none"];
        if name != "unlabeled" {
            arguments.extend(["--label", &label]);
        }
        arguments.extend(["--tag", &tag, context.to_str().unwrap()]);
        run_status("docker", &arguments)?;
        tags.push(tag);
    }
    let unlabeled_metadata = Command::new("docker")
        .args([
            "--host",
            &host,
            "image",
            "inspect",
            "--format",
            "{{json .Config.Labels}}",
            &tags[2],
        ])
        .output()
        .map_err(|error| error.to_string())?;
    ensure!(
        unlabeled_metadata.status.success()
            && String::from_utf8_lossy(&unlabeled_metadata.stdout).trim() == "null",
        "unlabeled fixture must exercise nil image labels"
    );
    let unlabeled_container = format!("{}-unlabeled", world.unit_prefix);
    let created = Command::new("docker")
        .args([
            "--host",
            &host,
            "create",
            "--network=none",
            "--name",
            &unlabeled_container,
            "--entrypoint",
            "/payload",
            &tags[2],
        ])
        .output()
        .map_err(|error| error.to_string())?;
    ensure!(
        created.status.success(),
        "unlabeled fixture container was not created"
    );
    let id = String::from_utf8(created.stdout).map_err(|error| error.to_string())?;
    let observed = fixture_observation(&host, "container", id.trim())?;
    ensure!(
        observed["id"] == id.trim()
            && ["instance", "repository", "deployment", "project"]
                .iter()
                .all(|key| observed[*key].is_null()),
        "unlabeled container lost identity or acquired ownership labels"
    );
    let unlabeled_network = format!("{}-unlabeled-network", world.unit_prefix);
    let created = Command::new("docker")
        .args(["--host", &host, "network", "create", &unlabeled_network])
        .output()
        .map_err(|error| error.to_string())?;
    ensure!(
        created.status.success(),
        "unlabeled fixture network was not created"
    );
    let id = String::from_utf8(created.stdout).map_err(|error| error.to_string())?;
    let observed = fixture_observation(&host, "network", id.trim())?;
    ensure!(
        observed["id"] == id.trim()
            && observed["name"] == unlabeled_network
            && observed["project"].is_null(),
        "unlabeled network lost identity or acquired an ownership label"
    );
    let scan = world.call(
        "storage.scan",
        json!({"idempotency_key":"engine-cache-initial"}),
    )?;
    ensure!(
        wait_job(world, data(&scan)?["job_id"].as_str().unwrap())?["state"] == "completed",
        "Engine API cache discovery failed"
    );
    // Keep a real nil-label image in the same batch as ordinary labeled images.
    // Its presence must not discard the inventory or invent cleanup ownership.
    let images = mcp(
        world,
        "storage_inventory",
        json!({"kind":"image","query":tags[2],"limit":10}),
    )?;
    let unlabeled = images["artifacts"]
        .as_array()
        .and_then(|rows| rows.first())
        .ok_or("unlabeled fixture image was not inventoried")?;
    ensure!(
        unlabeled["repository_id"].is_null()
            && unlabeled["ownership"] == "unknown"
            && unlabeled["deletable"] == false
            && unlabeled["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.contains(&json!("ownership_unknown"))),
        "unlabeled image acquired cleanup ownership"
    );
    let refusal = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[unlabeled["artifact_id"]]}),
    )?;
    ensure!(
        refusal["ready"] == false,
        "unlabeled image acquired a removal plan"
    );
    let inventory = mcp(
        world,
        "storage_inventory",
        json!({"kind":"build_cache","limit":100}),
    )?;
    let networks = mcp(
        world,
        "storage_inventory",
        json!({"kind":"network","query":network,"limit":20}),
    )?;
    let network_row = networks["artifacts"]
        .as_array()
        .and_then(|r| r.first())
        .ok_or("isolated network was not inventoried")?;
    let network_plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[network_row["artifact_id"]]}),
    )?;
    ensure!(
        network_plan["ready"] == true,
        "unused isolated network was not removable"
    );
    let network_job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":network_plan["plan_id"],"idempotency_key":"remove-isolated-network"}),
    )?;
    ensure!(
        wait_job(world, network_job["job_id"].as_str().unwrap())?["state"] == "completed",
        "exact network cleanup did not complete"
    );
    let initial = inventory["artifacts"]
        .as_array()
        .ok_or("cache rows missing")?;
    ensure!(
        !initial.is_empty(),
        "old Buildx formatter prevented structured Engine cache discovery"
    );
    ensure!(
        initial.iter().any(|r| r["reasons"]
            .as_array()
            .is_some_and(|v| v.contains(&json!("shared_image_layers")))),
        "shared image cache was not protected"
    );
    let shared = initial
        .iter()
        .find(|r| {
            r["reasons"]
                .as_array()
                .is_some_and(|v| v.contains(&json!("shared_image_layers")))
        })
        .unwrap();
    let refusal = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[shared["artifact_id"]]}),
    )?;
    ensure!(
        refusal["ready"] == false,
        "a shared cache entry acquired a removal plan"
    );
    // Release only our selected image through the normal storage contract.
    let images = mcp(
        world,
        "storage_inventory",
        json!({"kind":"image","query":tags[0],"limit":100}),
    )?;
    let image = images["artifacts"]
        .as_array()
        .and_then(|v| v.first())
        .ok_or("owned fixture image missing")?;
    mcp(
        world,
        "storage_register",
        json!({"artifact_id":image["artifact_id"],"expected_revision":image["revision"],"repository_id":repository,"effect":"rebuildable","reason":"Owned isolated builder fixture image"}),
    )?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[image["artifact_id"]]}),
    )?;
    ensure!(
        plan["ready"] == true,
        "fixture image removal was blocked: {}",
        bounded_json(&plan)
    );
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-cache-image"}),
    )?;
    ensure!(
        wait_job(world, job["job_id"].as_str().unwrap())?["state"] == "completed",
        "fixture image was not removed"
    );
    let scan = world.call(
        "storage.scan",
        json!({"idempotency_key":"engine-cache-after-image"}),
    )?;
    ensure!(
        wait_job(world, data(&scan)?["job_id"].as_str().unwrap())?["state"] == "completed",
        "cache refresh failed"
    );
    let inventory = mcp(
        world,
        "storage_inventory",
        json!({"kind":"build_cache","limit":100}),
    )?;
    let rows = inventory["artifacts"].as_array().unwrap();
    let selected = rows
        .iter()
        .find(|r| r["deletable"] == true)
        .ok_or("no unused isolated cache record became removable")?;
    let protected = rows
        .iter()
        .find(|r| r["deletable"] == false)
        .ok_or("retained image cache disappeared")?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[selected["artifact_id"]]}),
    )?;
    ensure!(plan["ready"] == true, "unused cache plan was blocked");
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-one-engine-cache"}),
    )?;
    let result = wait_job(world, job["job_id"].as_str().unwrap())?;
    ensure!(
        result["state"] == "completed",
        "exact Engine cache removal failed: {}",
        bounded_json(&result)
    );
    let kept = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":protected["artifact_id"]}),
    )?;
    ensure!(
        kept["removed_at_ms"].is_null(),
        "exact cache pruning removed an unselected shared record"
    );
    ensure!(
        result["unmeasured_items"] == 0,
        "cache removal did not retain its filesystem measurement"
    );
    run_status(
        "docker",
        &[
            "--host", &host, "image", "inspect", "--format", "{{.Id}}", &tags[1],
        ],
    )?;
    unused_image_ownership(world, &repository, &host, &tags[1])?;
    run_status(
        "docker",
        &[
            "--host", &host, "image", "inspect", "--format", "{{.Id}}", &tags[2],
        ],
    )?;
    unavailable_engine_observations(world, &host)?;
    Ok(())
}

fn unavailable_engine_observations(world: &mut World, host: &str) -> Result<(), String> {
    let name = format!("{}-observation", world.unit_prefix);
    run_status(
        "docker",
        &[
            "--host",
            host,
            "network",
            "create",
            "--label",
            &format!("devcoordinator2.instance={}", world.unit_prefix),
            &name,
        ],
    )?;
    let scan = world.call(
        "storage.scan",
        json!({"idempotency_key":"before-engine-outage"}),
    )?;
    wait_job(world, data(&scan)?["job_id"].as_str().unwrap())?;
    let before = mcp(
        world,
        "storage_inventory",
        json!({"kind":"network","query":name,"limit":10}),
    )?;
    let row = before["artifacts"]
        .as_array()
        .and_then(|rows| rows.first())
        .ok_or("outage fixture network missing")?
        .clone();
    ensure!(
        row["deletable"] == true,
        "unused fixture network was not initially eligible"
    );
    let deadline = (time::OffsetDateTime::now_utc() + time::Duration::seconds(90))
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|e| e.to_string())?;
    let mut cursor = 0;
    loop {
        let jobs = mcp(world, "storage_history", json!({"limit":50}))?;
        if !jobs["jobs"].as_array().is_some_and(|rows| {
            rows.iter().any(|job| {
                matches!(
                    job["state"].as_str(),
                    Some("queued" | "running" | "cancelling")
                )
            })
        }) {
            break;
        }
        let event=world.call("event.wait",json!({"cursor":cursor,"filters":[{"filter_id":"storage-idle","categories":["other"],"kinds":["storage.job.finished","storage.job.failed"],"deadline_at":deadline}]}))?;
        cursor = data(&event)?["cursor"]
            .as_u64()
            .ok_or("idle cursor missing")?;
        ensure!(
            data(&event)?["heartbeat_due"]
                .as_array()
                .is_none_or(|v| v.is_empty()),
            "fixture storage jobs did not settle before outage"
        );
    }
    let diagnostic_start = fs::metadata(world.base.join("daemon.log"))
        .map_err(|error| error.to_string())?
        .len() as usize;
    run_status(
        "systemctl",
        &[
            "stop",
            world
                .cleanup_fixture_units
                .first()
                .ok_or("fixture engine unit missing")?,
        ],
    )?;
    let scan = world.call(
        "storage.scan",
        json!({"idempotency_key":"during-engine-outage"}),
    )?;
    wait_job(world, data(&scan)?["job_id"].as_str().unwrap())?;
    let blocked = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        blocked["deletable"] == false && blocked["verified_at_ms"].is_null(),
        "a failed observation left a previously safe network eligible"
    );
    let diagnostics = fs::read(world.base.join("daemon.log")).map_err(|error| error.to_string())?;
    let diagnostics = String::from_utf8_lossy(
        diagnostics
            .get(diagnostic_start..)
            .ok_or("fixture diagnostic log shrank")?,
    );
    ensure!(
        diagnostics.contains("native Docker container snapshot failed")
            && diagnostics.contains("command_failed"),
        "failed Docker observation omitted its normalized failure category"
    );
    start_fixture_engine(world)?;
    let scan = world.call(
        "storage.scan",
        json!({"idempotency_key":"after-engine-outage"}),
    )?;
    wait_job(world, data(&scan)?["job_id"].as_str().unwrap())?;
    let recovered = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        recovered["deletable"] == true && !recovered["verified_at_ms"].is_null(),
        "a successful observation did not restore the checked network"
    );
    Ok(())
}

fn unused_image_ownership(
    world: &mut World,
    repository: &str,
    host: &str,
    tag: &str,
) -> Result<(), String> {
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    set_clock(world, now)?;
    let consumer = Command::new("docker")
        .args([
            "--host",
            host,
            "create",
            "--network=none",
            "--label",
            &format!("devcoordinator2.instance={}", world.unit_prefix),
            "--label",
            &format!("devcoordinator2.repository={repository}"),
            "--entrypoint",
            "/payload",
            tag,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        consumer.status.success(),
        "image consumer could not be created"
    );
    let consumer = String::from_utf8(consumer.stdout)
        .map_err(|e| e.to_string())?
        .trim()
        .to_owned();
    scanned(world, repository, "image-owned-consumer")?;
    run_status("docker", &["--host", host, "rm", &consumer])?;
    world.stop_daemon(false)?;
    world.start_daemon(None, None, None)?;
    let inventory = scanned(world, repository, "image-after-consumer")?;
    let row = inventory["artifacts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["kind"] == "image" && r["name"] == tag)
        })
        .ok_or("remembered image missing")?
        .clone();
    ensure!(
        row["repository_id"] == repository && row["deletable"] == true,
        "unused image lost its verified ownership after restart"
    );
    let identity = Command::new("docker")
        .args([
            "--host", host, "image", "inspect", "--format", "{{.Id}}", tag,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        identity.status.success(),
        "image identity could not be refreshed"
    );
    let identity = String::from_utf8(identity.stdout)
        .map_err(|e| e.to_string())?
        .trim()
        .to_owned();
    let short = identity
        .strip_prefix("sha256:")
        .ok_or("image identity is not a digest")?
        .get(..12)
        .ok_or("image identity too short")?
        .to_owned();
    for (index, reference) in [tag.to_owned(), identity, short].into_iter().enumerate() {
        let plan = mcp(
            world,
            "storage_cleanup_plan",
            json!({"artifact_ids":[row["artifact_id"]]}),
        )?;
        ensure!(plan["ready"] == true, "unused image could not be planned");
        // Persist a current stopped declaration after planning, without creating
        // a container consumer. The cleanup must refresh declaration evidence.
        world.write_config(&format!("schema=2\n[deployment.reserved]\nsource=[\"worktree\"]\ncomponents=[\"image\"]\n[deployment.reserved.component.image]\ntype=\"docker\"\nimage={reference:?}\n"))?;
        let spec = devcoordinator2_control::repository_config::load_deployment_spec(
            &world.repo,
            "reserved",
        )
        .map_err(|e| e.to_string())?;
        let database = world.authority()?;
        let store = DeploymentStore::new(database.clone());
        let target = devcoordinator2_control::deployment_state::RegisteredDeploymentTarget {
            repository_id: repository.into(),
            worktree_id: ids::worktree_id(&world.repo).map_err(|e| e.to_string())?,
        };
        let deployment =
            DeploymentStore::deployment_id(&target.worktree_id, "reserved", "worktree");
        store
            .upsert(
                &deployment,
                &target,
                &spec,
                "worktree",
                None,
                "stopped",
                world.harness.caller_uid,
                "other",
                None,
            )
            .map_err(|e| e.message)?;
        database.close().map_err(|e| e.to_string())?;
        let started = mcp(
            world,
            "storage_cleanup_start",
            json!({"plan_id":plan["plan_id"],"idempotency_key":format!("reject-new-image-declaration-{index}")}),
        )?;
        let refused = wait_job(world, started["job_id"].as_str().unwrap())?;
        ensure!(
            refused["state"] == "failed"
                && refused["receipts"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r["code"] == "current_deployment")),
            "a current stopped image declaration did not block a previously prepared plan"
        );
        run_status(
            "docker",
            &[
                "--host", host, "image", "inspect", "--format", "{{.Id}}", tag,
            ],
        )?;
        world.write_config("schema=2\n")?;
        scanned(
            world,
            repository,
            &format!("image-declaration-retired-{index}"),
        )?;
    }
    set_clock(world, now + 14 * 86_400_000 - 1)?;
    scanned(world, repository, "image-before-fourteen-days")?;
    run_status(
        "docker",
        &[
            "--host", host, "image", "inspect", "--format", "{{.Id}}", tag,
        ],
    )?;
    set_clock(world, now + 14 * 86_400_000)?;
    scanned(world, repository, "image-at-fourteen-days")?;
    wait_automatic_receipt(world, row["artifact_id"].as_str().unwrap())?;
    let inspect = Command::new("docker")
        .args(["--host", host, "image", "inspect", tag])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        !inspect.status.success(),
        "automatic image receipt did not match Docker state"
    );
    Ok(())
}

fn drain_log_retention(world: &World) -> Result<(), String> {
    let database = world.authority()?;
    let logs = devcoordinator2_control::test_logs::TestLogService::new(
        database.clone(),
        devcoordinator2_control::repository::Registry::new(database),
    );
    let mut cursor = None;
    for _ in 0..256 {
        let step = logs
            .run_maintenance_step(cursor, 1, Duration::from_secs(2))
            .map_err(|error| error.message)?;
        ensure!(
            step.report.errors.is_empty(),
            "retention maintenance failed"
        );
        cursor = step.next_worktree_id;
        if step.complete {
            return Ok(());
        }
    }
    Err("retention maintenance did not finish".into())
}

pub(super) fn retained_evidence_after_run(world: &World, run_id: &str) -> Result<(), String> {
    let repository = ids::repository_id(&world.repo).map_err(|e| e.to_string())?;
    let inventory = scanned(world, &repository, "retained-evidence-inventory")?;
    let evidence = inventory["artifacts"]
        .as_array()
        .ok_or("evidence inventory missing")?
        .iter()
        .filter(|r| r["kind"] == "evidence")
        .collect::<Vec<_>>();
    ensure!(
        evidence.len() == 1,
        "real retained run missing from storage inventory: {}",
        bounded_json(&inventory)
    );
    let row = evidence[0];
    ensure!(
        row["automatic_eligible"] == false && row["eligible_at_ms"].is_null(),
        "storage replaced the existing evidence retention policy"
    );
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":row["artifact_id"],"expected_revision":row["revision"],"protected":true}),
    )?;
    let blocked = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[row["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(blocked["ready"] == false, "pinned evidence was removable");
    drain_log_retention(world).map_err(|error| format!("pinned evidence maintenance: {error}"))?;
    ensure!(
        !world.log_catalog(run_id, "main")?["entries"]
            .as_array()
            .unwrap()
            .is_empty(),
        "pinning destroyed retained evidence"
    );
    mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":row["artifact_id"],"expected_revision":pin["revision"],"protected":false}),
    )?;
    drain_log_retention(world)
        .map_err(|error| format!("unpinned evidence maintenance: {error}"))?;
    let refreshed = scanned(world, &repository, "retained-evidence-after-unpin")?;
    let row = refreshed["artifacts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|candidate| candidate["artifact_id"] == row["artifact_id"])
        })
        .ok_or("refreshed retained evidence missing")?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[row["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        plan["ready"] == true,
        "manual evidence plan remained blocked: {}",
        bounded_json(&plan)
    );
    // Another run may be half-published or damaged after this exact plan was
    // prepared. Its metadata must neither block nor join the selected cleanup.
    let sibling = world
        .repo
        .join(".devcoordinator/test/logs/runs/malformed-cleanup-sibling");
    fs::create_dir(&sibling).map_err(|error| error.to_string())?;
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-retained-evidence"}),
    )?;
    let removed = wait_job(
        world,
        job["job_id"]
            .as_str()
            .ok_or("evidence cleanup job missing")?,
    )?;
    ensure!(
        removed["state"] == "completed",
        "existing evidence engine did not remove the run: {}",
        bounded_json(&removed)
    );
    let after = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        !after["removed_at_ms"].is_null(),
        "evidence receipt did not persist"
    );
    ensure!(
        sibling.is_dir(),
        "cleanup removed an unselected evidence run"
    );
    fs::remove_dir(&sibling).map_err(|error| error.to_string())?;
    let tail = world.log_tail(run_id, "main", "stdout");
    ensure!(
        tail.is_err()
            || tail
                .as_ref()
                .is_ok_and(|v| !response_text(v).contains("uid=")),
        "retired evidence payload remains available"
    );
    let history = mcp(
        world,
        "storage_history",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        history["jobs"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["job_id"] == job["job_id"])),
        "retention lost the cleanup receipt"
    );
    // A real non-root process owns this exact existing active.lock. Its
    // presence alone is not the acceptance assertion: the kernel lease must
    // prevent retirement until that process exits.
    struct HeldRun(Child);
    impl Drop for HeldRun {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let run = world
        .repo
        .join(".devcoordinator/test/logs/runs")
        .join(run_id);
    let manifest = fs::read(run.join("run.json")).map_err(|error| error.to_string())?;
    let mut held = HeldRun(
        Command::new("setpriv")
            .arg(format!("--reuid={}", world.harness.caller_uid))
            .arg(format!("--regid={}", world.harness.caller_gid))
            .args([
                "--clear-groups",
                "--",
                "/usr/bin/flock",
                "--exclusive",
                "--no-fork",
            ])
            .arg(run.join("active.lock"))
            .arg(&world.harness.fixture)
            .arg("print-write-sleep")
            .arg("lease-held")
            .arg(world.repo.join("retention-lease-ready"))
            .args(["held", "60"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?,
    );
    let mut ready = [0_u8; 11];
    held.0
        .stdout
        .take()
        .ok_or("lease readiness pipe missing")?
        .read_exact(&mut ready)
        .map_err(|error| error.to_string())?;
    ensure!(&ready == b"lease-held\n", "real run lease was not acquired");
    drain_log_retention(world)
        .map_err(|error| format!("process-held lease maintenance: {error}"))?;
    ensure!(
        fs::read(run.join("run.json")).map_err(|error| error.to_string())? == manifest,
        "a process-held run lease did not preserve lifecycle metadata"
    );
    drop(held);
    drain_log_retention(world).map_err(|error| format!("released lease maintenance: {error}"))?;
    ensure!(
        !world.repo.join(".devcoordinator/test/logs").exists(),
        "retired evidence left protected log containers that prevent worktree inventory"
    );
    let history = mcp(
        world,
        "storage_history",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        history["jobs"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["job_id"] == job["job_id"])),
        "retiring lifecycle metadata removed the durable cleanup receipt"
    );
    // An interruption after removing runs must not strand the remaining
    // verified-empty root. The retention path owns recovery, not a read API.
    let interrupted = world.repo.join(".devcoordinator/test/logs");
    fs::create_dir_all(interrupted.join(".garbage")).map_err(|error| error.to_string())?;
    fs::write(interrupted.join("maintenance.lock"), b"").map_err(|error| error.to_string())?;
    drain_log_retention(world)
        .map_err(|error| format!("interrupted empty-root maintenance: {error}"))?;
    ensure!(
        !interrupted.exists(),
        "interrupted empty-root retirement did not recover"
    );
    fs::create_dir_all(interrupted.join(".garbage")).map_err(|error| error.to_string())?;
    fs::write(
        interrupted.join(".garbage/owner-data"),
        b"unknown garbage bytes",
    )
    .map_err(|error| error.to_string())?;
    ensure!(
        drain_log_retention(world).is_err(),
        "nonempty unverified garbage was accepted"
    );
    ensure!(
        fs::read(interrupted.join(".garbage/owner-data")).map_err(|error| error.to_string())?
            == b"unknown garbage bytes",
        "unknown garbage changed during recovery"
    );
    let catalogue = world.call(
        "test.log.catalog",
        json!({"path":world.repo,"run_id":run_id}),
    )?;
    ensure!(
        data(&catalogue).is_err() && !interrupted.join("runs").exists(),
        "a read catalogue recreated missing retention containers"
    );
    fs::remove_file(interrupted.join(".garbage/owner-data")).map_err(|error| error.to_string())?;
    fs::write(interrupted.join("owner-data"), b"unknown root bytes")
        .map_err(|error| error.to_string())?;
    ensure!(
        drain_log_retention(world).is_err(),
        "unknown root data was accepted"
    );
    ensure!(
        fs::read(interrupted.join("owner-data")).map_err(|error| error.to_string())?
            == b"unknown root bytes",
        "unknown root data changed during recovery"
    );
    fs::remove_file(interrupted.join("owner-data")).map_err(|error| error.to_string())?;
    drain_log_retention(world).map_err(|error| format!("verified empty-root recovery: {error}"))?;
    ensure!(
        !interrupted.exists(),
        "verified empty root did not retire after blockers were removed"
    );
    Ok(())
}

// A configured cache inside Git needs an observable HEAD and index. Commit
// the source metadata before placing any generated files in the checkout.
fn configured_cache_checkout(world: &World, ignore: &str) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    world.write_owned(".gitignore", ignore)?;
    world.git(&["add", ".gitignore", ".devcoordinator.toml"])?;
    world.git(&[
        "-c",
        "user.name=Storage fixture",
        "-c",
        "user.email=storage@example.invalid",
        "commit",
        "-qm",
        "Configured cache source",
    ])
}

pub(super) fn cancellation_receipts(world: &mut World) -> Result<(), String> {
    configured_cache_checkout(world, "cache/\n")?;
    for n in 0..16 {
        world.write_owned(&format!("cache/item-{n}/data"), vec![7u8; 4096])?;
    }
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registered)?["repository_id"]
        .as_str()
        .ok_or("repository missing")?
        .to_owned();
    data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Cancellation fixture","path":world.repo.join("cache"),"kind":"dependency_cache"}))?)?;
    let inventory = adoption_inventory(world, &repo, "cancellation-inventory")?;
    let ids = inventory["artifacts"]
        .as_array()
        .ok_or("cancellation artifacts missing")?
        .iter()
        .filter(|r| r["kind"] == "dependency_cache")
        .map(|r| r["artifact_id"].clone())
        .collect::<Vec<_>>();
    ensure!(ids.len() == 16, "cancellation fixture inventory incomplete");
    let plan = mcp(world, "storage_cleanup_plan", json!({"artifact_ids":ids}))?;
    ensure!(plan["ready"] == true, "cancellation plan was not ready");
    let started = world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"cancel-during-native-cleanup"}),
    )?;
    let id = data(&started)?["job_id"]
        .as_str()
        .ok_or("cancel job identity missing")?
        .to_owned();
    mcp(world, "storage_job_cancel", json!({"job_id":id}))?;
    let result = wait_job(world, &id)?;
    let remaining = (0..16)
        .filter(|n| world.repo.join(format!("cache/item-{n}/data")).exists())
        .count();
    let mut failures = Vec::new();
    if result["state"] != "cancelled" {
        failures.push(format!("cancelled operation ended as {}", result["state"]));
    }
    if let Some(rows) = result["receipts"].as_array() {
        if rows.len() != ids.len()
            || ids
                .iter()
                .any(|id| rows.iter().filter(|row| row["artifact_id"] == *id).count() != 1)
        {
            failures.push("cancellation did not return one receipt per planned item".into());
        }
        let removed = rows.iter().filter(|row| row["status"] == "removed").count();
        let cancelled = rows
            .iter()
            .filter(|row| row["status"] == "cancelled" && row["code"] == "cleanup_cancelled")
            .count();
        if cancelled != remaining || removed + remaining != ids.len() {
            failures.push("cancellation receipts disagreed with the retained files".into());
        }
    } else {
        failures.push("cancellation omitted per-item receipts".into());
    }
    if remaining == 0 {
        failures.push("cancellation did not preserve remaining data".into());
    }
    let rows_match = |world: &World, job: &Value| -> Result<bool, String> {
        let Some(receipts) = job["receipts"].as_array() else {
            return Ok(false);
        };
        let expected = receipts
            .iter()
            .enumerate()
            .map(|(step, receipt)| json!([receipt["artifact_id"], step, receipt]))
            .collect::<Vec<_>>();
        let stored = world
            .authority_connection()?
            .query_row(
                "SELECT COALESCE(jsonb_agg(jsonb_build_array(artifact_id,step,receipt_json)
                         ORDER BY step),'[]'::jsonb)::text
                 FROM storage_item_receipts WHERE job_id=$1",
                [&id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(
            serde_json::from_str::<Value>(&stored).map_err(|e| e.to_string())?
                == Value::Array(expected),
        )
    };
    if !rows_match(world, &result)? {
        failures.push("persisted item receipts disagreed with the cancelled job".into());
    }
    world.stop_daemon(false)?;
    world.start_daemon(None, None, None)?;
    let retained = mcp(world, "storage_job_status", json!({"job_id":id}))?;
    if !rows_match(world, &retained)? {
        failures.push("persisted cancellation receipts disagreed after restart".into());
    }
    if retained["state"] != result["state"] || retained["receipts"] != result["receipts"] {
        failures.push("restart changed the cancellation receipt".into());
    }
    if (0..16)
        .filter(|n| world.repo.join(format!("cache/item-{n}/data")).exists())
        .count()
        != remaining
    {
        failures.push("cancelled cleanup resumed after restart".into());
    }
    if !failures.is_empty() {
        return Err(failures.join("; "));
    }
    Ok(())
}

pub(super) fn current_stopped_data(world: &World, volume: &str) -> Result<(), String> {
    let repository = ids::repository_id(&world.repo).map_err(|e| e.to_string())?;
    let inventory = scanned(world, &repository, "current-stopped-deployment-storage")?;
    let data_row = inventory["artifacts"]
        .as_array()
        .ok_or("stopped deployment inventory missing")?
        .iter()
        .find(|r| r["kind"] == "volume" && r["name"] == volume)
        .ok_or("current stopped database volume missing from inventory")?;
    ensure!(
        data_row["deletable"] == false && data_row["automatic_eligible"] == false,
        "a current stopped database was labelled safe"
    );
    ensure!(
        data_row["reasons"]
            .as_array()
            .is_some_and(|r| r.contains(&json!("current_deployment"))),
        "current deployment protection reason missing"
    );
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":data_row["artifact_id"],"expected_revision":data_row["revision"],"protected":true}),
    )?;
    let released = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":data_row["artifact_id"],"expected_revision":pin["revision"],"protected":false}),
    )?;
    ensure!(
        released["deletable"] == false,
        "removing an explicit pin overrode current deployment protection"
    );
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[data_row["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        plan["ready"] == false,
        "current stopped database acquired a cleanup plan"
    );
    ensure!(
        volume_exists(volume)?,
        "storage inspection changed the current database volume"
    );
    Ok(())
}

pub(super) fn shared_alias_protection(world: &mut World) -> Result<(), String> {
    configured_cache_checkout(world, "cache/\n")?;
    world.write_owned("cache/shared/data", vec![6u8; 16384])?;
    const CACHE_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n";
    world.write_owned("cache/shared/CACHEDIR.TAG", CACHE_TAG)?;
    world.write_owned("cache/shared/sdists-v9/.git", "")?;
    let alias = world.base.join("cache-alias");
    fs::create_dir(&alias).map_err(|e| e.to_string())?;
    let output = Command::new("systemd-escape")
        .args(["--path", "--suffix=mount"])
        .arg(&alias)
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(output.status.success(), "alias fixture unit unavailable");
    world.cleanup_storage_mount_units.push(
        String::from_utf8(output.stdout)
            .map_err(|e| e.to_string())?
            .trim()
            .into(),
    );
    run_status(
        "systemd-mount",
        &[
            "--collect",
            "--type=none",
            "--options=bind",
            world.repo.join("cache").to_str().unwrap(),
            alias.to_str().unwrap(),
        ],
    )?;
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registered)?["repository_id"]
        .as_str()
        .ok_or("alias repository missing")?
        .to_owned();
    for (label, path) in [
        ("Original", world.repo.join("cache")),
        ("Alias", alias.clone()),
    ] {
        data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":label,"path":path,"kind":"dependency_cache"}))?)?;
    }
    let inventory = adoption_inventory(world, &repo, "shared-aliases")?;
    let rows = inventory["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["name"] == "shared")
        .cloned()
        .collect::<Vec<_>>();
    ensure!(rows.len() == 2, "both bind aliases were not inventoried");
    ensure!(
        rows[0]["accounting_id"] == rows[1]["accounting_id"],
        "bind aliases were counted as different data"
    );
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":rows[0]["artifact_id"],"expected_revision":rows[0]["revision"],"protected":true}),
    )?;
    let other = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":rows[1]["artifact_id"]}),
    )?;
    ensure!(
        other["deletable"] == false && other["safety"] == "protected",
        "a second alias bypassed protection"
    );
    let blocked = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[rows[1]["artifact_id"]]}),
    )?;
    ensure!(
        blocked["ready"] == false,
        "protected shared data acquired a plan through another alias"
    );
    mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":rows[0]["artifact_id"],"expected_revision":pin["revision"],"protected":false}),
    )?;
    let lease = mcp(
        world,
        "storage_lease_set",
        json!({"artifact_ids":[rows[0]["artifact_id"]],"duration_seconds":300}),
    )?;
    let other = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":rows[1]["artifact_id"]}),
    )?;
    ensure!(
        other["deletable"] == false && other["safety"] == "in_use",
        "a second alias bypassed active use"
    );
    mcp(
        world,
        "storage_lease_release",
        json!({"lease_id":lease["lease_id"]}),
    )?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[rows[0]["artifact_id"],rows[1]["artifact_id"]]}),
    )?;
    ensure!(
        plan["ready"] == true,
        "released aliases were not removable: {}",
        bounded_json(&plan)
    );
    ensure!(
        plan["reclaimable_bytes"] == rows[0]["allocated_bytes"],
        "cleanup plan counted shared data twice"
    );
    let start = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-shared-aliases"}),
    )?;
    let done = wait_job(world, start["job_id"].as_str().unwrap())?;
    ensure!(
        done["state"] == "completed",
        "shared reference removal failed: {}",
        bounded_json(&done)
    );
    ensure!(
        !alias.join("shared").exists() && !world.repo.join("cache/shared").exists(),
        "shared data remained visible through an alias"
    );
    ensure!(
        done["receipts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["code"] == "removed_shared_reference")
            .count()
            == 1,
        "cleanup tried to delete the same data twice"
    );
    world.write_owned("cache/tree/leaf/data", vec![8u8; 4096])?;
    world.write_owned("cache/sibling/data", vec![9u8; 4096])?;
    world.write_owned("cache/linked-source/CACHEDIR.TAG", CACHE_TAG)?;
    world.write_owned(
        "cache/linked-source/sdists-v9/.git",
        "gitdir: ../real-source\n",
    )?;
    data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Nested cache","path":world.repo.join("cache/tree"),"kind":"dependency_cache"}))?)?;
    let inventory = scanned(world, &repo, "nested-protection")?;
    let all = inventory["artifacts"].as_array().unwrap();
    let linked = all
        .iter()
        .find(|row| row["name"] == "linked-source")
        .ok_or("nested Git pointer missing")?;
    ensure!(
        linked["deletable"] == false
            && linked["reasons"]
                .as_array()
                .is_some_and(|r| r.iter().any(|reason| reason == "nested_repository")),
        "cache cleanup lost nested Git pointer protection"
    );
    let leaf = all
        .iter()
        .find(|r| r["name"] == "leaf")
        .ok_or("nested leaf missing")?;
    let tree = all
        .iter()
        .find(|r| r["name"] == "tree")
        .ok_or("parent tree missing")?;
    let sibling = all
        .iter()
        .find(|r| r["name"] == "sibling")
        .ok_or("sibling tree missing")?;
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":leaf["artifact_id"],"expected_revision":leaf["revision"],"protected":true}),
    )?;
    let parent = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":tree["artifact_id"]}),
    )?;
    ensure!(
        parent["safety"] == "protected" && parent["deletable"] == false,
        "parent removal bypassed a protected descendant"
    );
    let unrelated = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":sibling["artifact_id"]}),
    )?;
    ensure!(
        unrelated["deletable"] == true,
        "nested protection incorrectly blocked a sibling"
    );
    mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":leaf["artifact_id"],"expected_revision":pin["revision"],"protected":false}),
    )?;
    let lease = mcp(
        world,
        "storage_lease_set",
        json!({"artifact_ids":[leaf["artifact_id"]],"duration_seconds":300}),
    )?;
    let parent = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":tree["artifact_id"]}),
    )?;
    ensure!(
        parent["safety"] == "in_use" && parent["deletable"] == false,
        "parent removal bypassed a descendant lease"
    );
    let released = mcp(
        world,
        "storage_lease_release",
        json!({"lease_id":lease["lease_id"]}),
    )?;
    let parent = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":tree["artifact_id"]}),
    )?;
    ensure!(
        parent["last_used_at_ms"].as_u64() >= released["expires_at_ms"].as_u64(),
        "parent inactivity ignored recent descendant use"
    );
    let mut failures = Vec::new();
    let nested = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[leaf["artifact_id"],tree["artifact_id"]]}),
    )?;
    ensure!(
        nested["ready"] == true,
        "nested cleanup is unexpectedly blocked"
    );
    if nested["reclaimable_bytes"] != tree["allocated_bytes"] {
        failures.push("nested cleanup counted descendant bytes twice");
    }
    let parent_only = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[tree["artifact_id"]]}),
    )?;
    if !parent_only["items"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|r| r["artifact_id"] == leaf["artifact_id"])
    }) {
        failures.push("parent cleanup omitted the nested artifact from its exact targets");
    }
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":nested["plan_id"],"idempotency_key":"remove-nested-once"}),
    )?;
    let result = wait_job(
        world,
        job["job_id"].as_str().ok_or("nested cleanup job missing")?,
    )?;
    if result["state"] != "completed"
        || result["receipts"]
            .as_array()
            .is_none_or(|rows| rows.len() != 2 || rows.iter().any(|r| r["status"] != "removed"))
    {
        failures.push("nested cleanup did not retain one successful receipt per selected identity");
    }
    if world.repo.join("cache/tree").exists() || !world.repo.join("cache/sibling/data").exists() {
        failures.push("nested cleanup left selected data or affected a sibling");
    }
    ensure!(
        failures.is_empty(),
        "nested cleanup failures: {}",
        failures.join("; ")
    );
    Ok(())
}

pub(super) fn legacy_docker_consumers(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    let registration = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registration)?["repository_id"]
        .as_str()
        .ok_or("repository id missing")?
        .to_owned();
    let project = format!("{}-legacy", world.unit_prefix);
    let volume = format!("{project}-data");
    world.track_volume(volume.clone());
    let instance = format!("devcoordinator2.instance={}", world.unit_prefix);
    let project_label = format!("com.docker.compose.project={project}");
    run_status(
        "docker",
        &[
            "volume",
            "create",
            "--label",
            &instance,
            "--label",
            &project_label,
            &volume,
        ],
    )?;
    let backing = world.base.join("legacy-backing");
    fs::create_dir(&backing).map_err(|e| e.to_string())?;
    let mountpoint = Command::new("docker")
        .args(["volume", "inspect", "--format", "{{.Mountpoint}}", &volume])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        mountpoint.status.success(),
        "fixture volume mountpoint unavailable"
    );
    let mountpoint = PathBuf::from(
        String::from_utf8(mountpoint.stdout)
            .map_err(|e| e.to_string())?
            .trim(),
    );
    let fstab = format!(
        "# preserve this unrelated configuration\n{} {} none bind,nofail,x-systemd.automount 0 0\n",
        backing.display(),
        mountpoint.display()
    );
    fs::write(world.state.join("storage-fixture.fstab"), &fstab).map_err(|e| e.to_string())?;
    let commit = devcoordinator2_control::SOURCE_COMMIT;
    let binary_hash = sha256_hex(&fs::read(&world.harness.daemon).map_err(|e| e.to_string())?);
    write_private_json(
        &world.state.join("storage-fixture-install.json"),
        &json!({"source_commit":commit,"binaries":[{"name":"devcoordinator2","path":world.harness.daemon,"sha256":binary_hash,"source_commit":commit}]}),
    )?;
    for suffix in ["automount", "mount"] {
        let output = Command::new("systemd-escape")
            .arg("--path")
            .arg(format!("--suffix={suffix}"))
            .arg(&mountpoint)
            .output()
            .map_err(|e| e.to_string())?;
        ensure!(
            output.status.success(),
            "fixture mount unit identity unavailable"
        );
        world.cleanup_storage_mount_units.push(
            String::from_utf8(output.stdout)
                .map_err(|e| e.to_string())?
                .trim()
                .into(),
        );
    }
    run_status(
        "systemd-mount",
        &[
            "--no-block",
            "--collect",
            "--automount=yes",
            "--type=none",
            "--options=bind",
            backing.to_str().ok_or("fixture path invalid")?,
            mountpoint.to_str().ok_or("fixture path invalid")?,
        ],
    )?;
    // Access deliberately activates the real automount before Docker consumes it.
    fs::read_dir(&mountpoint).map_err(|e| e.to_string())?;
    let mount = format!("type=volume,source={volume},target=/data");
    run_status(
        "docker",
        &[
            "run",
            "--rm",
            "--network=none",
            "--label",
            &instance,
            "--mount",
            &mount,
            "--entrypoint",
            "/bin/sh",
            "postgres:16-alpine",
            "-c",
            "printf retained-fixture > /data/storage-fixture",
        ],
    )?;
    let mut ids = Vec::new();
    for name in ["service", "bootstrap"] {
        let output = Command::new("docker")
            .args([
                "create",
                "--network=none",
                "--label",
                &instance,
                "--label",
                &project_label,
                "--name",
                &format!("{project}-{name}"),
                "--mount",
                &mount,
                "--entrypoint",
                "/bin/sh",
                "postgres:16-alpine",
                "-c",
                "exit 0",
            ])
            .output()
            .map_err(|e| e.to_string())?;
        ensure!(
            output.status.success(),
            "cannot create owned legacy fixture"
        );
        let id = String::from_utf8(output.stdout)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
        ensure!(id.len() == 64, "legacy fixture identity is not exact");
        ids.push(id);
    }
    world.stop_daemon(false)?;
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    let deployment = "d1234567890abcdef";
    store
        .replace_observed_current(
            &[ObservedDeploymentInput {
                deployment_id: deployment.into(),
                repository_id: repo.clone(),
                name: project.clone(),
                native_project: project.clone(),
                state: "stopped".into(),
                health: "unknown".into(),
                evidence: json!({"fixture":"owned legacy retirement"}),
            }],
            &[ObservedContainerInput {
                container_id: ids[0].clone(),
                deployment_id: deployment.into(),
                repository_id: repo.clone(),
                name: format!("{project}-service"),
                image: "postgres:16-alpine".into(),
                compose_service: "service".into(),
                status: "created".into(),
                health: "none".into(),
            }],
            &[],
            "2026-10-02T00:00:00Z",
        )
        .map_err(|e| e.to_string())?;
    database.close().map_err(|e| e.to_string())?;
    world.start_daemon(None, None, None)?;
    let refusal = world.call(
        "deployment.remove",
        json!({"deployment_id":deployment,"delete_data":true}),
    )?;
    ensure!(
        error_code(&refusal) == Some("observed_only"),
        "ordinary deployment removal lost its observed-only guard"
    );
    let scan = world.call(
        "storage.scan",
        json!({"repository_id":repo,"idempotency_key":"legacy-scan"}),
    )?;
    let job = wait_job(
        world,
        data(&scan)?["job_id"].as_str().ok_or("scan id missing")?,
    )?;
    ensure!(
        job["state"] == "completed",
        "legacy scan failed: {}",
        bounded_json(&job)
    );
    let inventory = world.call(
        "storage.inventory",
        json!({"repository_id":repo,"limit":100}),
    )?;
    let inventory = data(&inventory)?;
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("legacy artifact rows missing")?;
    ensure!(
        rows.iter().filter(|r| r["kind"] == "container").count() == 2,
        "discovery missed the unrecorded bootstrap consumer"
    );
    let target = rows
        .iter()
        .find(|r| r["kind"] == "volume" && r["name"] == volume)
        .ok_or("legacy volume missing")?;
    ensure!(
        target["deletable"] == false,
        "unreviewed legacy data was labelled safe"
    );
    let registered=world.call("storage.legacy.register",json!({"deployment_id":deployment,"expected_inventory_revision":inventory["revision"],"reason":"Owned acceptance fixture is retired and disposable"}))?;
    let registered = wait_job(
        world,
        data(&registered)?["job_id"]
            .as_str()
            .ok_or("registration job missing")?,
    )?;
    ensure!(
        registered["state"] == "completed",
        "legacy ownership verification failed: {}",
        bounded_json(&registered)
    );
    let plan = world.call(
        "storage.cleanup.plan",
        json!({"artifact_ids":[target["artifact_id"]],"include_persistent_data":true}),
    )?;
    let plan = data(&plan)?;
    ensure!(
        plan["ready"] == true,
        "registered legacy group remained blocked: {}",
        bounded_json(plan)
    );
    ensure!(
        plan["items"].as_array().is_some_and(|items| items
            .iter()
            .filter(|r| r["kind"] == "container")
            .count()
            == 2),
        "cleanup omitted a real consumer"
    );
    fs::write(
        world.state.join("storage-crash-after-remove"),
        b"verify whole-group recovery metadata",
    )
    .map_err(|e| e.to_string())?;
    let start = world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"retire-legacy"}),
    )?;
    let cleanup_id = data(&start)?["job_id"]
        .as_str()
        .ok_or("cleanup job missing")?
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if world
            .daemon
            .as_mut()
            .ok_or("fixture daemon missing")?
            .try_wait()
            .map_err(|e| e.to_string())?
            .is_some()
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "legacy cleanup did not reach its interruption boundary"
        );
        thread::sleep(Duration::from_millis(50));
    }
    world.daemon.take();
    let recovery = fs::read_dir(world.state.join("storage-recovery"))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    ensure!(
        recovery.len() == 4,
        "the whole group's recovery metadata was not saved before removal"
    );
    let mut metadata_bytes = 0;
    for item in recovery {
        let metadata = item.metadata().map_err(|e| e.to_string())?;
        ensure!(
            metadata.uid() == 0 && metadata.mode() & 0o077 == 0,
            "recovery metadata was not private"
        );
        metadata_bytes += metadata.len();
    }
    ensure!(
        metadata_bytes < 1024 * 1024,
        "cleanup copied disposable data instead of recovery metadata"
    );
    ensure!(
        volume_exists(&volume)? && backing.join("storage-fixture").is_file(),
        "interruption removed data before retiring its consumers"
    );
    world.start_daemon(None, None, None)?;
    let result = wait_job(world, &cleanup_id)?;
    ensure!(
        result["state"] == "completed",
        "legacy cleanup failed: {}",
        bounded_json(&result)
    );
    ensure!(
        !volume_exists(&volume)?,
        "legacy volume survived successful cleanup"
    );
    ensure!(!backing.exists(), "legacy backing data survived cleanup");
    ensure!(
        fs::read_to_string(world.state.join("storage-fixture.fstab")).map_err(|e| e.to_string())?
            == "# preserve this unrelated configuration\n",
        "retirement changed unrelated configuration"
    );
    ensure!(
        !devcoordinator2_control::storage::fs::mount_targets()
            .map_err(|e| e.message)?
            .contains(&mountpoint),
        "retired mount can still be accessed"
    );
    for id in ids {
        let output = Command::new("docker")
            .args(["container", "inspect", &id])
            .output()
            .map_err(|e| e.to_string())?;
        ensure!(!output.status.success(), "legacy consumer survived cleanup");
    }
    world.forget_volume(&volume);
    unused_volume_ownership(world, &repo)?;
    Ok(())
}

fn unused_volume_ownership(world: &mut World, repo: &str) -> Result<(), String> {
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    set_clock(world, now)?;
    let instance = format!("devcoordinator2.instance={}", world.unit_prefix);
    let repository = format!("devcoordinator2.repository={repo}");
    let mut volumes = Vec::new();
    let mut mountpoints = Vec::new();
    for (name, owner) in [
        ("labelled", Some(repository.as_str())),
        ("remembered", None),
        ("unknown", None),
    ] {
        let volume = format!("{}-{name}", world.unit_prefix);
        let mut args = vec!["volume", "create", "--label", &instance];
        if let Some(owner) = owner {
            args.extend(["--label", owner]);
        }
        args.push(&volume);
        run_status("docker", &args)?;
        world.track_volume(&volume);
        let inspected = Command::new("docker")
            .args(["volume", "inspect", "--format", "{{.Mountpoint}}", &volume])
            .output()
            .map_err(|e| e.to_string())?;
        ensure!(
            inspected.status.success(),
            "owned volume mountpoint unavailable"
        );
        mountpoints.push(PathBuf::from(
            String::from_utf8(inspected.stdout)
                .map_err(|e| e.to_string())?
                .trim(),
        ));
        volumes.push(volume);
    }
    let consumer = Command::new("docker")
        .args([
            "create",
            "--network=none",
            "--label",
            &instance,
            "--label",
            &repository,
            "--mount",
            &format!("type=volume,source={},target=/data", volumes[1]),
            "--entrypoint",
            "/bin/true",
            "postgres:16-alpine",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        consumer.status.success(),
        "owned stopped consumer could not be created"
    );
    let consumer = String::from_utf8(consumer.stdout)
        .map_err(|e| e.to_string())?
        .trim()
        .to_owned();
    let global = |world: &World, key: &str| -> Result<Value, String> {
        let scan = world.call("storage.scan", json!({"idempotency_key":key}))?;
        ensure!(
            wait_job(
                world,
                data(&scan)?["job_id"]
                    .as_str()
                    .ok_or("volume scan missing")?
            )?["state"]
                == "completed",
            "volume discovery failed"
        );
        mcp(
            world,
            "storage_inventory",
            json!({"kind":"volume","limit":100}),
        )
    };
    global(world, "volume-owners-with-consumer")?;
    run_status("docker", &["rm", &consumer])?;
    world.stop_daemon(false)?;
    world.start_daemon(None, None, None)?;
    let observed = global(world, "volume-owners-after-consumer")?;
    let rows = observed["artifacts"]
        .as_array()
        .ok_or("volume inventory missing")?;
    let mut failures = Vec::new();
    let mut owned = Vec::new();
    for name in &volumes[..2] {
        let row = rows
            .iter()
            .find(|r| r["name"] == *name)
            .ok_or("owned volume absent from inventory")?;
        if row["repository_id"] != repo || row["deletable"] != true {
            failures.push("an unused volume lost its verified ownership");
        }
        owned.push(row.clone());
    }
    let unknown = rows
        .iter()
        .find(|r| r["name"] == volumes[2])
        .ok_or("unknown volume missing")?;
    if unknown["deletable"] != false {
        failures.push("unknown volume ownership authorized deletion");
    }
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[owned[0]["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        plan["ready"] == true,
        "known unused volume was not plannable"
    );
    fs::write(
        mountpoints[0].join("new-data-after-plan"),
        b"new fixture data",
    )
    .map_err(|e| e.to_string())?;
    let start = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"reject-changed-volume-data"}),
    )?;
    let refused = wait_job(world, start["job_id"].as_str().unwrap())?;
    ensure!(
        refused["state"] == "failed"
            && refused["receipts"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["code"] == "activity_changed")),
        "volume data changed after planning without blocking removal"
    );
    ensure!(
        mountpoints[0].join("new-data-after-plan").is_file(),
        "freshly written volume data was removed"
    );
    global(world, "volume-after-activity-change")?;
    set_clock(world, now + 14 * 86_400_000 - 1)?;
    global(world, "volume-before-fourteen-days")?;
    for name in &volumes {
        if !volume_exists(name)? {
            failures.push("a volume was removed before its observation deadline");
        }
    }
    set_clock(world, now + 14 * 86_400_000)?;
    global(world, "volume-at-fourteen-days")?;
    for (index, row) in owned.iter().enumerate() {
        if row["deletable"] == true {
            let id = row["artifact_id"]
                .as_str()
                .ok_or("owned volume id missing")?;
            wait_automatic_removal(world, id, &mountpoints[index])?;
        }
    }
    if !volume_exists(&volumes[2])? {
        failures.push("an old timestamp authorized removal of unknown data");
    }
    ensure!(
        failures.is_empty(),
        "unused volume ownership failures: {}",
        failures.join("; ")
    );
    Ok(())
}

fn cli(world: &World, operation: &str, params: Value) -> Result<Value, String> {
    let socket = format!("DEVCOORDINATOR2_SOCKET={}", world.socket.display());
    let program = world
        .harness
        .daemon
        .to_str()
        .ok_or("candidate path is not UTF-8")?;
    let encoded = serde_json::to_string(&params).map_err(|e| e.to_string())?;
    let all = vec![
        socket.as_str(),
        program,
        "call",
        operation,
        "--params",
        encoded.as_str(),
    ];
    let text = command_stdout_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &world.repo,
        "/usr/bin/env",
        &all,
        &world.base,
    )?;
    serde_json::from_str(&text).map_err(|_| "normal client returned invalid JSON".into())
}

fn mcp(world: &World, name: &str, arguments: Value) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let operation = devcoordinator2_api::mcp_tool(name)
        .ok_or("unknown acceptance operation alias")?
        .operation
        .name;
    tokio::runtime::Runtime::new().map_err(|e|e.to_string())?.block_on(async {
        tokio::time::timeout(Duration::from_secs(30),async {
            let mut child=tokio::process::Command::new("/usr/bin/setpriv")
                .args([format!("--reuid={}",world.harness.caller_uid),format!("--regid={}",world.harness.caller_gid),"--init-groups".into(),"--".into()])
                .arg(&world.harness.daemon).arg("mcp").env("DEVCOORDINATOR2_SOCKET",&world.socket)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true)
                .spawn().map_err(|e|e.to_string())?;
            let mut input=child.stdin.take().ok_or("MCP input missing")?;
            let mut lines=tokio::io::BufReader::new(child.stdout.take().ok_or("MCP output missing")?).lines();
            let initialize=json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"storage-acceptance","version":"1"}}});
            input.write_all(format!("{initialize}\n").as_bytes()).await.map_err(|e|e.to_string())?;
            let initialized:Value=serde_json::from_str(&lines.next_line().await.map_err(|e|e.to_string())?.ok_or("MCP initialization closed")?).map_err(|e|e.to_string())?;
            ensure!(initialized["id"]==1 && initialized.get("error").is_none(),"MCP initialization failed");
            input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await.map_err(|e|e.to_string())?;
            let request=json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"call_operation","arguments":{"operation":operation,"params":arguments}}});
            input.write_all(format!("{request}\n").as_bytes()).await.map_err(|e|e.to_string())?;
            loop {
                let line=lines.next_line().await.map_err(|e|e.to_string())?.ok_or("MCP tool call closed")?;
                let response:Value=serde_json::from_str(&line).map_err(|e|e.to_string())?;
                if response["id"]!=2 {continue;}
                ensure!(response.get("error").is_none() && response["result"]["isError"]!=true,"MCP storage operation failed: {}",bounded_json(&response));
                let result=response["result"]["structuredContent"].clone();
                ensure!(!result.is_null(),"MCP storage operation omitted its typed result");
                child.kill().await.map_err(|e|e.to_string())?;
                return Ok(result);
            }
        }).await.map_err(|_|"MCP storage operation exceeded its deadline".to_owned())?
    })
}

pub(super) fn wait_job(world: &World, id: &str) -> Result<Value, String> {
    let deadline = time::OffsetDateTime::now_utc() + time::Duration::minutes(5);
    let deadline = deadline
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|e| e.to_string())?;
    let mut cursor = 0;
    loop {
        let response = world.call("storage.job.status", json!({"job_id":id}))?;
        let job = data(&response)?.clone();
        if matches!(
            job["state"].as_str(),
            Some("completed" | "partial" | "failed" | "cancelled")
        ) {
            return Ok(job);
        }
        let events=world.call("event.wait",json!({"cursor":cursor,"filters":[{"filter_id":"storage","categories":["other"],"kinds":["storage.job.finished","storage.job.failed"],"deadline_at":deadline}]}))?;
        let events = data(&events)?;
        cursor = events["cursor"].as_u64().ok_or("event cursor missing")?;
        ensure!(
            events["heartbeat_due"]
                .as_array()
                .is_none_or(|v| v.is_empty()),
            "storage job missed its completion deadline"
        );
    }
}

pub(super) fn set_clock(world: &World, now: u64) -> Result<(), String> {
    let path = world.state.join("storage-test-clock-ms");
    fs::write(path.with_extension("next"), now.to_string()).map_err(|e| e.to_string())?;
    fs::rename(path.with_extension("next"), path).map_err(|e| e.to_string())
}

// A scheduled scan can advance an observation without changing the public
// revision. Finish already queued scans before reading an approval target.
pub(super) fn wait_pending_scans(world: &World) -> Result<(), String> {
    let history = world.call("storage.history", json!({"limit":100}))?;
    for job in data(&history)?["jobs"]
        .as_array()
        .ok_or("missing storage history")?
    {
        if job["kind"] == "scan"
            && matches!(
                job["state"].as_str(),
                Some("queued" | "running" | "cancelling")
            )
        {
            wait_job(
                world,
                job["job_id"]
                    .as_str()
                    .ok_or("missing prior scan identity")?,
            )?;
        }
    }
    Ok(())
}

fn complete_scan(world: &World, repo: &str, key: &str) -> Result<(), String> {
    let scan = world.call(
        "storage.scan",
        json!({"repository_id":repo,"idempotency_key":key}),
    )?;
    let finished = wait_job(
        world,
        data(&scan)?["job_id"]
            .as_str()
            .ok_or("scan identity missing")?,
    )?;
    ensure!(
        finished["state"] == "completed",
        "controlled-clock scan failed: {}",
        bounded_json(&finished)
    );
    Ok(())
}

pub(super) fn scanned(world: &World, repo: &str, key: &str) -> Result<Value, String> {
    complete_scan(world, repo, key)?;
    inventory(world, repo)
}

// A scan requested by registration may start during the explicit scan.
// Take the approval snapshot after both. The ordering scenarios elsewhere
// intentionally keep their scans concurrent.
pub(super) fn adoption_inventory(
    world: &World,
    repository: &str,
    key: &str,
) -> Result<Value, String> {
    complete_scan(world, repository, key)?;
    wait_pending_scans(world)?;
    inventory(world, repository)
}

fn inventory(world: &World, repo: &str) -> Result<Value, String> {
    let inventory = world.call(
        "storage.inventory",
        json!({"repository_id":repo,"limit":100}),
    )?;
    Ok(data(&inventory)?.clone())
}

fn wait_automatic_removal(world: &World, id: &str, path: &Path) -> Result<(), String> {
    wait_automatic_receipt(world, id)?;
    ensure!(!path.exists(), "automatic receipt did not remove real data");
    Ok(())
}

fn wait_automatic_receipt(world: &World, id: &str) -> Result<(), String> {
    let deadline = (time::OffsetDateTime::now_utc() + time::Duration::seconds(90))
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|e| e.to_string())?;
    let mut cursor = 0;
    loop {
        let history = world.call("storage.history", json!({"artifact_id":id,"limit":20}))?;
        for job in data(&history)?["jobs"]
            .as_array()
            .ok_or("cleanup history missing")?
        {
            // These fixtures submit manual operations as caller_uid; only the
            // service's maintenance caller schedules automatic cleanup.
            if job["actor"] != "uid:0" || job["kind"] != "cleanup" {
                continue;
            }
            ensure!(
                job["state"] != "failed" && job["state"] != "partial",
                "automatic cleanup failed: {}",
                bounded_json(job)
            );
            if job["state"] == "completed" {
                ensure!(
                    job["receipts"].as_array().is_some_and(|rows| rows
                        .iter()
                        .any(|r| r["artifact_id"] == id && r["status"] == "removed")),
                    "completed job omitted the artifact removal receipt"
                );
                return Ok(());
            }
        }
        let response=world.call("event.wait",json!({"cursor":cursor,"filters":[{"filter_id":"automatic-storage","categories":["other"],"kinds":["storage.job.finished","storage.job.failed"],"deadline_at":deadline}]}))?;
        let events = data(&response)?;
        cursor = events["cursor"].as_u64().ok_or("event cursor missing")?;
        ensure!(
            events["heartbeat_due"]
                .as_array()
                .is_none_or(|r| r.is_empty()),
            "automatic deletion missed its deadline"
        );
    }
}

pub(super) fn automatic_policy_boundaries(world: &mut World) -> Result<(), String> {
    configured_cache_checkout(world, "cache/\nretired/\n")?;
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registered)?["repository_id"]
        .as_str()
        .ok_or("repository identity missing")?
        .to_owned();
    let start = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    set_clock(world, start)?;
    for name in ["due", "leased", "pinned", "delayed"] {
        world.write_owned(&format!("cache/{name}/output"), vec![42u8; 16384])?;
    }
    world.write_owned("retired/data/output", vec![51u8; 16384])?;
    data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Policy cache","path":world.repo.join("cache"),"kind":"dependency_cache"}))?)?;
    data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Retired data","path":world.repo.join("retired"),"kind":"unknown"}))?)?;
    let inventory = adoption_inventory(world, &repo, "policy-initial")?;
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("policy rows missing")?;
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or_else(|| format!("policy artifact {name} missing"))
    };
    let due = row("due")?;
    let leased = row("leased")?;
    let pinned = row("pinned")?;
    let data_row = row("data")?;
    for r in [&due, &leased, &pinned, &data_row] {
        ensure!(
            r["automatic_eligible"] == false,
            "historical timestamps bypassed observation"
        );
    }
    ensure!(
        due["eligible_at_ms"].as_u64() == Some(start + 3 * 86_400_000),
        "cache default is not three days"
    );
    data(&world.call("storage.register",json!({"artifact_id":data_row["artifact_id"],"expected_revision":data_row["revision"],"repository_id":repo,"effect":"permanent_data","reason":"Disposable isolated policy fixture"}))?)?;
    observation_age_and_plan_expiry(world, &row("delayed")?, &data_row, start)?;
    data(&world.call("storage.protection.set",json!({"artifact_id":pinned["artifact_id"],"expected_revision":pinned["revision"],"protected":true}))?)?;
    set_clock(world, start + 3 * 86_400_000 - 1)?;
    let lease = world.call(
        "storage.lease.set",
        json!({"artifact_ids":[leased["artifact_id"]],"duration_seconds":86_400}),
    )?;
    data(&lease)?;
    scanned(world, &repo, "before-three-days")?;
    let history = mcp(world, "storage_history", json!({"limit":50}))?;
    let pending_scans = history["jobs"]
        .as_array()
        .ok_or("scan history missing")?
        .iter()
        .filter(|job| {
            job["kind"] == "scan" && matches!(job["state"].as_str(), Some("queued" | "running"))
        })
        .count();
    ensure!(
        pending_scans <= 1,
        "the storage clock queued duplicate background scans before eligibility"
    );
    ensure!(
        world.repo.join("cache/due/output").exists(),
        "cache was deleted before the three-day boundary"
    );
    set_clock(world, start + 3 * 86_400_000)?;
    scanned(world, &repo, "at-three-days")?;
    wait_automatic_removal(
        world,
        due["artifact_id"].as_str().unwrap(),
        &world.repo.join("cache/due"),
    )?;
    ensure!(
        world.repo.join("cache/leased/output").exists()
            && world.repo.join("cache/pinned/output").exists(),
        "active lease or pin did not protect data"
    );
    set_clock(world, start + 14 * 86_400_000 - 1)?;
    scanned(world, &repo, "before-fourteen-days")?;
    ensure!(
        world.repo.join("retired/data/output").exists(),
        "persistent data was deleted before fourteen days"
    );
    set_clock(world, start + 14 * 86_400_000)?;
    scanned(world, &repo, "at-fourteen-days")?;
    wait_automatic_removal(
        world,
        data_row["artifact_id"].as_str().unwrap(),
        &world.repo.join("retired/data"),
    )?;
    ensure!(
        world.repo.join("cache/pinned/output").exists(),
        "an explicit pin expired with the policy"
    );
    // A project override changes only that project's next observation deadline.
    data(&world.call("storage.policy.set",json!({"repository_id":repo,"expected_revision":0,"automatic":true,"cache_idle_seconds":5*86_400,"data_idle_seconds":14*86_400,"minimum_verified_backups":2}))?)?;
    world.write_owned("cache/override/output", vec![19u8; 8192])?;
    let observed = scanned(world, &repo, "override-observation")?;
    let overridden = observed["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "override")
        .ok_or("override artifact missing")?
        .clone();
    ensure!(
        overridden["eligible_at_ms"].as_u64() == Some(start + 19 * 86_400_000),
        "project override was not applied"
    );
    set_clock(world, start + 19 * 86_400_000 - 1)?;
    scanned(world, &repo, "before-override-deadline")?;
    ensure!(
        world.repo.join("cache/override/output").exists(),
        "project override deleted early"
    );
    set_clock(world, start + 19 * 86_400_000)?;
    scanned(world, &repo, "at-override-deadline")?;
    wait_automatic_removal(
        world,
        overridden["artifact_id"].as_str().unwrap(),
        &world.repo.join("cache/override"),
    )?;
    managed_cargo(world, &repo)
}

// Exercise registration, lease protection and automatic deletion over the
// daemon socket without submitting another broad scan or manual cleanup.
fn managed_cargo(world: &World, repo: &str) -> Result<(), String> {
    let build_root = world.base.join("build-area");
    let target = build_root.join("builds/isolated-test");
    fs::create_dir_all(&target).map_err(|e| e.to_string())?;
    for dir in [&build_root, target.parent().unwrap(), &target] {
        chown_path(dir, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    data(&world.call("project.configure",json!({
        "expected_revision":0,"name":"Cargo lifecycle","slug":"cargo-lifecycle",
        "roots":[{"kind":"source","label":"Primary","path":world.repo},
                 {"kind":"build","label":"Build","path":build_root}],
        "repositories":[{"name":"Fixture","repository_id":repo,"physical_repository_ids":[repo]}]
    }))?)?;
    let request = |action: &str| {
        world.call(
            "storage.build",
            json!({
                "repository_id":repo,"path":target,"purpose":"one_off",
                "run_id":"ace00000123456789abcdef012345678","action":action
            }),
        )
    };
    let started = data(&request("begin")?)?.clone();
    let id = started["artifact_id"]
        .as_str()
        .ok_or("missing managed build")?;
    ensure!(
        started["safety"] == "in_use" && started["deletable"] == false,
        "build lease missing"
    );
    let deps = target.join("debug/deps");
    fs::create_dir_all(&deps).map_err(|e| e.to_string())?;
    fs::write(deps.join("test-abc"), vec![41; 16384]).map_err(|e| e.to_string())?;
    fs::hard_link(deps.join("test-abc"), target.join("debug/test")).map_err(|e| e.to_string())?;
    let renewed = data(&request("renew")?)?.clone();
    ensure!(
        renewed["artifact_id"] == id && renewed["safety"] == "in_use",
        "lost active build"
    );
    let report = data(&world.call("storage.capacity", json!({}))?)?.clone();
    ensure!(
        report["filesystems"]
            .as_array()
            .is_some_and(|v| !v.is_empty()),
        "build device missing"
    );
    let finished = data(&request("succeeded")?)?.clone();
    ensure!(
        finished["artifact_id"] == id,
        "completion changed the target"
    );
    wait_automatic_removal(world, id, &target)?;
    ensure!(
        world.repo.join("cache/pinned/output").exists(),
        "lost protected sibling"
    );
    Ok(())
}

fn observation_age_and_plan_expiry(
    world: &World,
    row: &Value,
    persistent: &Value,
    now: u64,
) -> Result<(), String> {
    // Model the persisted timestamp of the measured 9–21 minute host scans.
    // A sequence advance keeps an older in-flight scan from replacing this
    // controlled observation; the normal API still derives all safety facts.
    let age = |verified: Option<u64>| -> Result<(), String> {
        let database = world.authority()?;
        let id = row["artifact_id"]
            .as_str()
            .ok_or("freshness artifact missing")?
            .to_owned();
        database.transaction(move|c| {
            c.execute("UPDATE storage_scan_state SET revision=revision+1 WHERE singleton=1",[])?;
            let sequence:i64=c.query_row("SELECT revision FROM storage_scan_state WHERE singleton=1",[],|r|r.get(0))?;
            c.execute("UPDATE storage_artifacts SET record_json=jsonb_set(jsonb_set(record_json,'{artifact,verified_at_ms}',coalesce(to_jsonb($1::bigint),'null'::jsonb)),'{update_sequence}',to_jsonb($2::bigint)) WHERE artifact_id=$3",devcoordinator2_control::database::params![verified.map(|v|v as i64),sequence,id])?;
            Ok(())
        }).map_err(|e|e.to_string())?;
        database.close().map_err(|e| e.to_string())
    };
    age(Some(now - 20 * 60_000))?;
    let recent = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":row["artifact_id"]}),
    )?;
    ensure!(
        recent["deletable"] == true && recent["verified_at_ms"] == now - 20 * 60_000,
        "an hourly scan expired before its result could be used"
    );
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[row["artifact_id"]]}),
    )?;
    ensure!(
        plan["ready"] == true && plan["expires_at_ms"].as_u64() == Some(now + 5 * 60_000),
        "inventory freshness changed the five-minute cleanup plan limit"
    );
    age(Some(now - 2 * 3_600_000 - 1))?;
    ensure!(
        mcp(
            world,
            "storage_artifact_get",
            json!({"artifact_id":row["artifact_id"]})
        )?["deletable"]
            == false,
        "missed discovery cycles stayed eligible indefinitely"
    );
    age(None)?;
    ensure!(
        mcp(
            world,
            "storage_artifact_get",
            json!({"artifact_id":row["artifact_id"]})
        )?["deletable"]
            == false,
        "an unavailable observation became eligible"
    );
    age(Some(now))?;
    let permanent = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[persistent["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        permanent["ready"] == true && permanent["expires_at_ms"] == plan["expires_at_ms"],
        "the persistent control must have a valid plan with the same deadline"
    );
    set_clock(world, now + 5 * 60_000 + 1)?;
    let expired = world.call(
        "storage.cleanup.start",
        json!({"plan_id":permanent["plan_id"],"idempotency_key":"reject-expired-permanent-plan"}),
    )?;
    ensure!(
        error_code(&expired) == Some("storage_conflict")
            && expired["error"]["message"] == "plan_expired"
            && world.repo.join("retired/data/output").is_file(),
        "the expired permanent plan acquired new authority"
    );

    // A separate unchanged cache can get a new comparison, while the
    // automatic policy's three-day target and the persistent control stay put.
    let started = world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"renew-expired-disposable-plan"}),
    )?;
    let job = wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("missing delayed cleanup job")?,
    )?;
    ensure!(
        job["state"] == "completed"
            && job["plan_id"] == plan["plan_id"]
            && job["refreshed_plan_ids"].as_array().is_some_and(|ids| {
                ids.len() == 1 && ids[0].is_string() && ids[0] != plan["plan_id"]
            })
            && job["receipts"].as_array().is_some_and(|items| {
                items.len() == 1
                    && items[0]["artifact_id"] == row["artifact_id"]
                    && items[0]["status"] == "removed"
            })
            && !world.repo.join("cache/delayed").exists()
            && world.repo.join("cache/due/output").is_file()
            && world.repo.join("retired/data/output").is_file(),
        "renewal did not preserve the original plan or selection: {}",
        bounded_json(&job)
    );
    Ok(())
}

pub(super) fn refreshed_target(
    world: &World,
    target: &Value,
    key: &str,
) -> Result<(Value, Value), String> {
    let current = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":target["artifact_id"]}),
    )?;
    let input = json!({"artifact_id":current["artifact_id"],"expected_revision":current["revision"],"idempotency_key":key});
    let job = mcp(world, "storage_revalidate", input)?;
    let result = wait_job(
        world,
        job["job_id"].as_str().ok_or("revalidation job missing")?,
    )?;
    let after = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":target["artifact_id"]}),
    )?;
    Ok((result, after))
}

fn targeted_worktree_revalidation(
    world: &mut World,
    target: &Value,
    path: &Path,
    sibling: &Value,
    child: &Value,
) -> Result<Value, String> {
    let raw = |id: &Value| -> Result<String, String> {
        world
            .authority()?
            .read(|db| {
                Ok(db.query_row(
                    "SELECT record_json FROM storage_artifacts WHERE artifact_id=$1",
                    [id.as_str().ok_or_else(|| {
                        devcoordinator2_control::database::DatabaseError::Domain(
                            devcoordinator2_api::ProtocolError::new(
                                devcoordinator2_api::ErrorCode::InternalError,
                                "fixture_id_missing",
                            ),
                        )
                    })?],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .map_err(|e| e.to_string())
    };
    let sibling_before = raw(&sibling["artifact_id"])?;
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    world.authority()?.transaction(|db| {
        db.execute("UPDATE storage_scan_state SET revision=revision+1 WHERE singleton=1",[])?;
        let sequence:i64=db.query_row("SELECT revision FROM storage_scan_state WHERE singleton=1",[],|row|row.get(0))?;
        db.execute("UPDATE storage_artifacts SET record_json=jsonb_set(jsonb_set(record_json,'{artifact,verified_at_ms}',to_jsonb($1::bigint)),'{update_sequence}',to_jsonb($2::bigint)) WHERE artifact_id=$3",devcoordinator2_control::database::params![now.saturating_sub(3*3_600_000),sequence,target["artifact_id"].as_str().unwrap()])?;
        Ok(())
    }).map_err(|e|e.to_string())?;
    let expired = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":target["artifact_id"]}),
    )?;
    ensure!(
        expired["deletable"] == false
            && expired["reasons"]
                .as_array()
                .is_some_and(|r| r.contains(&json!("checks_expired"))),
        "expired worktree did not reproduce stale safety observations"
    );
    let before_probe = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    let (job, refreshed) = refreshed_target(world, &expired, "target-refresh-expired")?;
    ensure!(
        job["state"] == "completed"
            && job["receipts"][0]["status"] == "revalidated"
            && refreshed["deletable"] == true
            && path.is_dir(),
        "target refresh did not preserve and revalidate archived source: {}",
        bounded_json(&job)
    );
    ensure!(
        refreshed["verified_at_ms"]
            .as_u64()
            .is_some_and(|at| at >= before_probe
                && at
                    <= (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64),
        "target observation time did not bind actual probes"
    );
    ensure!(
        raw(&sibling["artifact_id"])? == sibling_before,
        "target-only revalidation changed a sibling record"
    );
    let original_input = json!({"artifact_id":expired["artifact_id"],"expected_revision":expired["revision"],"idempotency_key":"target-refresh-expired"});
    let retried = mcp(world, "storage_revalidate", original_input.clone())?;
    ensure!(
        retried["job_id"] == job["job_id"] && retried["state"] == "completed",
        "lost successful revalidation reply was not recovered before revision validation"
    );
    let mut stale = original_input.clone();
    stale["idempotency_key"] = json!("target-refresh-stale");
    ensure!(
        error_code(&world.call("storage.revalidate", stale)?) == Some("storage_conflict"),
        "stale target revision was accepted"
    );
    let mut reused = original_input;
    reused["expected_revision"] = refreshed["revision"].clone();
    ensure!(
        error_code(&world.call("storage.revalidate", reused)?) == Some("storage_conflict"),
        "revalidation request key accepted different input"
    );

    let child_now = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":child["artifact_id"]}),
    )?;
    let pinned = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":child_now["artifact_id"],"expected_revision":child_now["revision"],"protected":true}),
    )?;
    let (blocked, after) = refreshed_target(world, target, "target-refresh-protected-descendant")?;
    ensure!(
        blocked["state"] == "failed"
            && blocked["error_code"] == "protected_shared_data"
            && after["verified_at_ms"].is_null(),
        "protected descendant failed to invalidate target refresh: {}",
        bounded_json(&blocked)
    );
    mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":pinned["artifact_id"],"expected_revision":pinned["revision"],"protected":false}),
    )?;
    let lease = mcp(
        world,
        "storage_lease_set",
        json!({"artifact_ids":[child["artifact_id"]],"duration_seconds":3600}),
    )?;
    let (blocked, _) = refreshed_target(world, target, "target-refresh-leased-descendant")?;
    ensure!(
        blocked["state"] == "failed" && blocked["error_code"] == "active_lease",
        "leased descendant passed target refresh: {}",
        bounded_json(&blocked)
    );
    mcp(
        world,
        "storage_lease_release",
        json!({"lease_id":lease["lease_id"]}),
    )?;

    let mut process = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", world.harness.caller_uid),
            format!("--regid={}", world.harness.caller_gid),
            "--init-groups".into(),
            "--".into(),
            "/bin/sleep".into(),
            "60".into(),
        ])
        .current_dir(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let process_result = refreshed_target(world, target, "target-refresh-active-process");
    let _ = process.kill();
    let _ = process.wait();
    let (blocked, _) = process_result?;
    ensure!(
        blocked["state"] == "failed"
            && matches!(
                blocked["error_code"].as_str(),
                Some("active_process" | "active_worktree")
            ),
        "active process passed target refresh: {}",
        bounded_json(&blocked)
    );

    let active_root = path.join(".devcoordinator/test/current");
    fs::create_dir_all(&active_root).map_err(|e| e.to_string())?;
    fs::write(
        active_root.join("summary.json"),
        r#"{"status":"running","run_id":"fixture-active-run"}"#,
    )
    .map_err(|e| e.to_string())?;
    let active_result = refreshed_target(world, target, "target-refresh-active-test");
    fs::remove_dir_all(path.join(".devcoordinator")).map_err(|e| e.to_string())?;
    let (blocked, _) = active_result?;
    ensure!(
        blocked["state"] == "failed" && blocked["error_code"] == "active_worktree",
        "active test passed target refresh: {}",
        bounded_json(&blocked)
    );

    fs::write(
        path.join("source.txt"),
        "dirty during target revalidation\n",
    )
    .map_err(|e| e.to_string())?;
    let (blocked, _) = refreshed_target(world, target, "target-refresh-dirty")?;
    ensure!(
        blocked["state"] == "failed" && blocked["error_code"] == "dirty_worktree",
        "dirty source passed target refresh: {}",
        bounded_json(&blocked)
    );
    fs::write(path.join("source.txt"), "authoritative fixture source\n")
        .map_err(|e| e.to_string())?;

    let saved = path.with_extension("revalidation-saved");
    for (key, symlink) in [
        ("target-refresh-replacement", false),
        ("target-refresh-symlink", true),
    ] {
        fs::rename(path, &saved).map_err(|e| e.to_string())?;
        if symlink {
            std::os::unix::fs::symlink(&saved, path).map_err(|e| e.to_string())?;
        } else {
            fs::create_dir(path).map_err(|e| e.to_string())?;
        }
        let attempt = refreshed_target(world, target, key);
        if symlink {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        } else {
            let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
            let replacement_key = format!("fs:{}:{}", metadata.dev(), metadata.ino());
            let owners:i64=world.authority()?.read(|db|Ok(db.query_row("SELECT COUNT(*) FROM storage_artifacts WHERE removed_at_ms IS NULL AND projection_resource_key=$1 AND (record_json->>'disposal_approved')::boolean",[replacement_key],|row|row.get(0))?)).map_err(|e|e.to_string())?;
            ensure!(owners == 0, "replacement inherited disposal ownership");
            fs::remove_dir(path).map_err(|e| e.to_string())?;
        }
        fs::rename(&saved, path).map_err(|e| e.to_string())?;
        let (blocked, after) = attempt?;
        ensure!(
            blocked["state"] == "failed" && after["verified_at_ms"].is_null(),
            "replacement identity or symlink passed target refresh: {}",
            bounded_json(&blocked)
        );
    }
    let fifo = path.join("incomplete-probe-fifo");
    let fifo_c =
        std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    ensure!(
        unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) } == 0,
        "cannot create isolated incomplete-measurement fixture"
    );
    let incomplete = refreshed_target(world, target, "target-refresh-incomplete-measurement");
    fs::remove_file(&fifo).map_err(|e| e.to_string())?;
    let (blocked, after) = incomplete?;
    ensure!(
        blocked["state"] == "failed"
            && blocked["error_code"] == "special_file"
            && after["verified_at_ms"].is_null(),
        "incomplete measurement renewed safety evidence: {}",
        bounded_json(&blocked)
    );
    let engine_config = world.state.join("storage-fixture-engine.json");
    let engine_before = fs::read(&engine_config).map_err(|e| e.to_string())?;
    write_private_json(
        &engine_config,
        &json!(world.base.join("missing-revalidation-engine.sock")),
    )?;
    let incomplete = refreshed_target(world, target, "target-refresh-incomplete-docker");
    fs::write(&engine_config, engine_before).map_err(|e| e.to_string())?;
    let (blocked, after) = incomplete?;
    ensure!(
        blocked["state"] == "failed" && after["verified_at_ms"].is_null(),
        "incomplete Docker probe renewed safety evidence: {}",
        bounded_json(&blocked)
    );

    let mount_source = world.base.join("revalidation-mount-source");
    fs::create_dir(&mount_source).map_err(|e| e.to_string())?;
    let mount_target = path.join("protected-child");
    run_status(
        "/usr/bin/mount",
        &[
            "--bind",
            mount_source.to_str().unwrap(),
            mount_target.to_str().unwrap(),
        ],
    )?;
    let mounted = refreshed_target(world, target, "target-refresh-mounted-descendant");
    run_status("/usr/bin/umount", &[mount_target.to_str().unwrap()])?;
    let (blocked, after) = mounted?;
    ensure!(
        blocked["state"] == "failed" && after["verified_at_ms"].is_null(),
        "mounted descendant passed target refresh: {}",
        bounded_json(&blocked)
    );

    let docker_context = world.base.join("revalidation-container-context");
    fs::create_dir(&docker_context).map_err(|e| e.to_string())?;
    fs::write(
        docker_context.join("Dockerfile"),
        "FROM scratch\nCOPY payload /payload\n",
    )
    .map_err(|e| e.to_string())?;
    fs::write(docker_context.join("payload"), "fixture\n").map_err(|e| e.to_string())?;
    let docker_host = format!("unix://{}", world.base.join("builder.sock").display());
    let tag = format!("{}-target-revalidation:fixture", world.unit_prefix);
    let container = format!("{}-target-revalidation", world.unit_prefix);
    run_status(
        "docker",
        &[
            "--host",
            &docker_host,
            "build",
            "--quiet",
            "--tag",
            &tag,
            docker_context.to_str().unwrap(),
        ],
    )?;
    run_status(
        "docker",
        &[
            "--host",
            &docker_host,
            "create",
            "--name",
            &container,
            "--label",
            &format!("devcoordinator2.instance={}", world.unit_prefix),
            "--mount",
            &format!("type=bind,source={},target=/fixture", path.display()),
            &tag,
            "/payload",
        ],
    )?;
    let consumer = refreshed_target(world, target, "target-refresh-docker-mount-consumer");
    run_status("docker", &["--host", &docker_host, "rm", &container])?;
    run_status("docker", &["--host", &docker_host, "image", "rm", &tag])?;
    let (blocked, after) = consumer?;
    ensure!(
        blocked["state"] == "failed"
            && blocked["error_code"] == "consumer_not_in_cleanup"
            && after["verified_at_ms"].is_null(),
        "Docker mount consumer passed target refresh: {}",
        bounded_json(&blocked)
    );

    // Pause before the final live-use probes. Cancellation and restart use the
    // real durable worker, rather than a fixture-only completion shortcut.
    let barrier = world.state.join("storage-pause-revalidation");
    for (key, restart) in [
        ("target-refresh-cancel", false),
        ("target-refresh-restart", true),
    ] {
        fs::write(&barrier, key).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(barrier.with_extension("ready"));
        let current = mcp(
            world,
            "storage_artifact_get",
            json!({"artifact_id":target["artifact_id"]}),
        )?;
        let request = json!({"artifact_id":current["artifact_id"],"expected_revision":current["revision"],"idempotency_key":key});
        let started = mcp(world, "storage_revalidate", request)?;
        let id = started["job_id"]
            .as_str()
            .ok_or("paused target job missing")?;
        let deadline = Instant::now() + Duration::from_secs(60);
        while !barrier.with_extension("ready").exists() {
            ensure!(
                Instant::now() < deadline,
                "target revalidation never reached its final-probe barrier"
            );
            thread::sleep(Duration::from_millis(25));
        }
        if restart {
            world.stop_daemon(true)?;
            fs::write(path.join("source.txt"), "dirty after worker restart\n")
                .map_err(|e| e.to_string())?;
            fs::remove_file(&barrier).map_err(|e| e.to_string())?;
            world.start_daemon(None, None, None)?;
            let result = wait_job(world, id)?;
            ensure!(
                result["state"] == "failed"
                    && result["error_code"] == "dirty_worktree"
                    && path.exists(),
                "restarted target refresh reused earlier probes: {}",
                bounded_json(&result)
            );
            fs::write(path.join("source.txt"), "authoritative fixture source\n")
                .map_err(|e| e.to_string())?;
        } else {
            mcp(world, "storage_job_cancel", json!({"job_id":id}))?;
            fs::remove_file(&barrier).map_err(|e| e.to_string())?;
            let result = wait_job(world, id)?;
            ensure!(
                result["state"] == "cancelled" && result["receipts"][0]["status"] == "cancelled",
                "cancelled target refresh lacked its durable receipt: {}",
                bounded_json(&result)
            );
            let after = mcp(
                world,
                "storage_artifact_get",
                json!({"artifact_id":target["artifact_id"]}),
            )?;
            ensure!(
                after["revision"] == current["revision"],
                "cancelled refresh changed the target"
            );
        }
    }
    fs::write(&barrier, "target-refresh-unrelated-use").map_err(|e| e.to_string())?;
    let _ = fs::remove_file(barrier.with_extension("ready"));
    let current = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":target["artifact_id"]}),
    )?;
    let started = mcp(
        world,
        "storage_revalidate",
        json!({"artifact_id":current["artifact_id"],"expected_revision":current["revision"],"idempotency_key":"target-refresh-unrelated-use"}),
    )?;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !barrier.with_extension("ready").exists() {
        ensure!(
            Instant::now() < deadline,
            "unrelated-use revalidation never reached final-probe barrier"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let unrelated_test = world.repo.join(".devcoordinator/test/current");
    fs::create_dir_all(&unrelated_test).map_err(|e| e.to_string())?;
    fs::write(
        unrelated_test.join("summary.json"),
        r#"{"status":"running","run_id":"fixture-unrelated-active"}"#,
    )
    .map_err(|e| e.to_string())?;
    world.write_config("schema=2\n[deployment.unrelated]\nsource=\"worktree\"\ncomponents=[\"fixture\"]\n[deployment.unrelated.component.fixture]\ntype=\"process\"\ncommand=[\"/usr/bin/true\"]\n")?;
    world.authority()?.transaction(|db| {
        db.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,created_at,created_by_uid,client,updated_at) SELECT 'd1111111111111111',repository_id,worktree_id,'unrelated','worktree','fixture','{}','stopped',1,'t',$1,'fixture','t' FROM worktrees WHERE worktree_path=$2",devcoordinator2_control::database::params![world.harness.caller_uid,world.repo.to_string_lossy().to_string()])?;
        Ok(())
    }).map_err(|e|e.to_string())?;
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    let independent = wait_job(
        world,
        started["job_id"]
            .as_str()
            .ok_or("independent target job missing")?,
    );
    fs::remove_file(unrelated_test.join("summary.json")).map_err(|e| e.to_string())?;
    let independent = independent?;
    ensure!(
        independent["state"] == "completed",
        "unrelated active test/deployment invalidated target refresh: {}",
        bounded_json(&independent)
    );
    world.authority()?.transaction(|db| {
        db.execute("INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES('d1111111111111111',1,'fixture',0,$1,'fixture','t','current')",[world.base.join("unrelated-generation").to_string_lossy().to_string()])?;
        db.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('d1111111111111111',1,$1,$2)",devcoordinator2_control::database::params![devcoordinator2_control::ids::worktree_id(path).unwrap(),path.to_string_lossy().to_string()])?;
        Ok(())
    }).map_err(|e|e.to_string())?;
    let (selected, after) =
        refreshed_target(world, target, "target-refresh-selected-deployment-origin")?;
    ensure!(
        selected["state"] == "failed"
            && selected["error_code"] == "current_deployment"
            && after["verified_at_ms"].is_null()
            && path.exists(),
        "selected deployment source origin passed target refresh: {}",
        bounded_json(&selected)
    );
    world
        .authority()?
        .transaction(|db| {
            db.execute(
                "DELETE FROM generations WHERE deployment_id='d1111111111111111'",
                [],
            )?;
            db.execute(
                "DELETE FROM deployments WHERE deployment_id='d1111111111111111'",
                [],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    world.write_config("schema=2\n")?;

    let (job, after) = refreshed_target(world, target, "target-refresh-after-restart")?;
    ensure!(
        job["state"] == "completed" && after["deletable"] == true && path.exists(),
        "target did not recover for separate normal cleanup: {}",
        bounded_json(&job)
    );
    Ok(after)
}

pub(super) fn worktrees_and_backup_floor(world: &mut World) -> Result<(), String> {
    // Own every filesystem and container fixture in a real private engine so
    // unrelated host-container churn cannot invalidate cleanup prerequisites.
    start_fixture_engine(world)?;
    world.write_config("schema = 2\n")?;
    world.write_owned("source.txt", "authoritative fixture source\n")?;
    world.write_owned("package.json", "{\"name\":\"storage-fixture\"}\n")?;
    world.write_owned(
        ".gitignore",
        "backups/\nnode_modules/\n.serena/\n.devcoordinator/\n.devcoordinator.toml\n",
    )?;
    world.git(&["add", "."])?;
    world.git(&[
        "-c",
        "user.name=Storage fixture",
        "-c",
        "user.email=storage@example.invalid",
        "commit",
        "-qm",
        "source baseline",
    ])?;
    let origin = world.base.join("origin.git");
    fs::create_dir(&origin).map_err(|e| e.to_string())?;
    chown_path(&origin, world.harness.caller_uid, world.harness.caller_gid)?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &world.repo,
        "/usr/bin/git",
        &["init", "--bare", "-q", origin.to_str().unwrap()],
        &world.base,
    )?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &origin,
        "/usr/bin/git",
        &["symbolic-ref", "HEAD", "refs/heads/main"],
        &world.base,
    )?;
    world.git(&["remote", "add", "origin", origin.to_str().unwrap()])?;
    world.git(&["push", "-q", "origin", "HEAD:main"])?;
    let registration = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registration)?["repository_id"]
        .as_str()
        .ok_or("repository missing")?
        .to_owned();
    let mut trees = Vec::new();
    let worktrees = world.base.join("worktrees");
    fs::create_dir(&worktrees).map_err(|e| e.to_string())?;
    chown_path(
        &worktrees,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    for name in [
        "clean-worktree",
        "dirty-worktree",
        "unique-worktree",
        "cache-worktree",
        "metadata-worktree",
    ] {
        let path = worktrees.join(name);
        fs::create_dir(&path).map_err(|e| e.to_string())?;
        chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
        world.git(&[
            "worktree",
            "add",
            "--detach",
            path.to_str().unwrap(),
            "HEAD",
        ])?;
        // The clean checkout also owns a configured root for its children.
        let registration = world.call("repository.register", json!({"path":path}))?;
        ensure!(
            data(&registration)?["repository_id"] == repo,
            "linked fixture registered under a different repository"
        );
        trees.push(path);
    }
    let cache_path = trees[3].join("node_modules");
    fs::create_dir_all(&cache_path).map_err(|e| e.to_string())?;
    fs::write(cache_path.join(".package-lock.json"), "{}\n").map_err(|e| e.to_string())?;
    chown_path(
        &cache_path,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    chown_path(
        &cache_path.join(".package-lock.json"),
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let dirty_cache_path = trees[1].join(".serena");
    fs::create_dir_all(&dirty_cache_path).map_err(|e| e.to_string())?;
    fs::write(dirty_cache_path.join("settings.json"), "{}\n").map_err(|e| e.to_string())?;
    chown_path(
        &dirty_cache_path,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    chown_path(
        &dirty_cache_path.join("settings.json"),
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let metadata_root = trees[4].join(".devcoordinator");
    let current_root = metadata_root.join("test/current");
    fs::create_dir_all(&current_root).map_err(|e| e.to_string())?;
    chown_path(
        &metadata_root,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    chown_path(
        &metadata_root.join("test"),
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    chown_path(
        &current_root,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let metadata = [
        (".devcoordinator.toml", "schema = 2\n"),
        (".devcoordinator/test/current/check-plan.json", "{}\n"),
        (".devcoordinator/test/current/check-report.json", "{}\n"),
        (
            ".devcoordinator/test/current/container-lifecycle.json",
            "{}\n",
        ),
        (".devcoordinator/test/current/env", "fixture=1\n"),
        (
            ".devcoordinator/test/current/summary.json",
            "{\"status\":\"completed\"}\n",
        ),
        (".devcoordinator/test/history.json", "[]\n"),
        (".devcoordinator/test/evidence.json", "{}\n"),
    ];
    for (relative, body) in metadata {
        let path = trees[4].join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&path, body).map_err(|e| e.to_string())?;
        chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    let logs_root = metadata_root.join("test/logs");
    let runs_root = logs_root.join("runs");
    fs::create_dir_all(&runs_root).map_err(|e| e.to_string())?;
    for path in [&logs_root, &runs_root] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o711)).map_err(|e| e.to_string())?;
        chown_path(path, 0, 0)?;
    }
    // Real leaf retention leaves a valid run manifest, lease file and empty
    // check ancestors, rather than the literally empty runs root formerly
    // used by this acceptance fixture.
    let retired_run = "worktree-retention-fixture";
    let retired_directory = runs_root.join(retired_run);
    fs::create_dir(&retired_directory).map_err(|error| error.to_string())?;
    let lease =
        devcoordinator2_executor_core::RunLogLease::acquire(&retired_directory, retired_run)
            .map_err(|error| error.to_string())?;
    let finished = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    lease
        .publish_run_metadata(&devcoordinator2_executor_core::RunLogMetadata {
            schema: 2,
            run_id: retired_run.into(),
            test: "complete".into(),
            started_at_epoch_ms: finished.saturating_sub(100),
            finished_at_epoch_ms: Some(finished),
            status: devcoordinator2_executor_core::protocol::RunStatus::Passed,
            complete: true,
        })
        .map_err(|error| error.to_string())?;
    drop(lease);
    fs::create_dir_all(retired_directory.join("checks/retired/cases"))
        .map_err(|error| error.to_string())?;
    for path in [
        &retired_directory,
        &retired_directory.join("run.json"),
        &retired_directory.join("active.lock"),
    ] {
        chown_path(path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    for name in ["protected-child", "leased-child"] {
        let path = trees[0].join(name);
        fs::create_dir(&path).map_err(|e| e.to_string())?;
        chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
    }
    data(&world.call(
        "storage.roots.set",
        json!({
            "repository_id":repo,
            "expected_revision":0,
            "label":"Nested worktree fixtures",
            "path":trees[0],
            "kind":"unknown"
        }),
    )?)?;
    fs::write(trees[1].join("source.txt"), "valuable uncommitted changes")
        .map_err(|e| e.to_string())?;
    fs::write(trees[2].join("source.txt"), "valuable unique commit").map_err(|e| e.to_string())?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &trees[2],
        "/usr/bin/git",
        &[
            "-c",
            "user.name=Storage fixture",
            "-c",
            "user.email=storage@example.invalid",
            "commit",
            "-am",
            "unique work",
            "-q",
        ],
        &world.base,
    )?;
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    for (index, name) in ["old", "recent", "latest", "required-rollback"]
        .iter()
        .enumerate()
    {
        let bytes = format!("verified recovery generation {name}");
        world.write_owned(&format!("backups/{name}/data"), &bytes)?;
        let manifest = json!({"lineage":"fixture-database","created_at_ms":now-10000+(if index==3 {0} else {index as u64+1})*1000,"files":[{"file":"data","sha256":sha256_hex(bytes.as_bytes())}]});
        world.write_owned(
            &format!("backups/{name}/backup-manifest.json"),
            manifest.to_string(),
        )?;
    }
    world.write_owned("backups/invalid/data", "damaged backup")?;
    world.write_owned("backups/invalid/backup-manifest.json",json!({"lineage":"fixture-database","created_at_ms":now,"files":[{"file":"data","sha256":"0".repeat(64)}]}).to_string())?;
    data(&world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Recovery generations","path":world.repo.join("backups"),"kind":"backup"}))?)?;
    let inventory = adoption_inventory(world, &repo, "worktree-and-backup-inventory")?;
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("storage inventory missing")?;
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or_else(|| format!("missing storage artifact {name}"))
    };
    let clean = row("clean-worktree")?;
    let dirty = row("dirty-worktree")?;
    let unique = row("unique-worktree")?;
    let ignored = row("metadata-worktree")?;
    let cache = row("node_modules")?;
    ensure!(
        dirty["deletable"] == false && unique["deletable"] == false,
        "valuable worktree was labelled safe"
    );
    let reason_codes = |r: &Value| r["reasons"].as_array().cloned().unwrap_or_default();
    ensure!(
        reason_codes(&dirty).contains(&json!("dirty_worktree")),
        "dirty worktree reason missing"
    );
    ensure!(
        reason_codes(&unique).contains(&json!("unique_worktree_commits")),
        "unique commit reason missing"
    );
    ensure!(
        !reason_codes(&cache).contains(&json!("git_baseline_unverified")),
        "linked-worktree cache used the canonical Git root"
    );
    let dirty_intent = mcp(
        world,
        "storage_register",
        json!({"artifact_id":dirty["artifact_id"],"expected_revision":dirty["revision"],"repository_id":repo,"effect":"source_worktree","reason":"Preserve the dirty worktree blockers while recording intent"}),
    )?;
    ensure!(
        dirty_intent["deletable"] == json!(false)
            && reason_codes(&dirty_intent).contains(&json!("dirty_worktree")),
        "bounded dirty worktree registration did not preserve blockers: {}",
        bounded_json(&dirty_intent)
    );
    let ignored_intent = mcp(
        world,
        "storage_register",
        json!({"artifact_id":ignored["artifact_id"],"expected_revision":ignored["revision"],"repository_id":repo,"effect":"source_worktree","reviewed_ignored_files":metadata.iter().map(|(path,body)| json!({"path":path,"sha256":sha256_hex(body.as_bytes())})).collect::<Vec<_>>(),"reason":"Review exact generated worktree metadata before recording intent"}),
    )?;
    ensure!(
        ignored_intent["deletable"] == json!(false)
            && (reason_codes(&ignored_intent).contains(&json!("unreviewed_ignored_files"))
                || reason_codes(&ignored_intent).contains(&json!("ignored_files_unverified"))),
        "bounded ignored worktree registration did not preserve blockers: {}",
        bounded_json(&ignored_intent)
    );
    let history_path = trees[4].join(".devcoordinator/test/history.json");
    fs::write(&history_path, "[\"changed\"]\n").map_err(|e| e.to_string())?;
    let changed_inventory = scanned(world, &repo, "changed-reviewed-metadata")?;
    let changed_worktree = changed_inventory["artifacts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "metadata-worktree"))
        .cloned()
        .ok_or("changed metadata worktree missing")?;
    ensure!(
        reason_codes(&changed_worktree).contains(&json!("ignored_review_file_changed"))
            || reason_codes(&changed_worktree).contains(&json!("unreviewed_ignored_files"))
            || reason_codes(&changed_worktree).contains(&json!("ignored_files_unverified")),
        "changed reviewed metadata was accepted: {}",
        bounded_json(&changed_worktree)
    );
    let (refresh, after) = refreshed_target(
        world,
        &changed_worktree,
        "revalidate-changed-ignored-review",
    )?;
    ensure!(
        refresh["state"] == "failed"
            && matches!(
                refresh["error_code"].as_str(),
                Some(
                    "ignored_review_file_changed"
                        | "unreviewed_ignored_files"
                        | "ignored_files_unverified"
                )
            )
            && after["verified_at_ms"].is_null(),
        "changed ignored evidence passed revalidation: {}",
        bounded_json(&refresh)
    );
    let changed_worktree = after;
    fs::write(&history_path, "[]\n").map_err(|e| e.to_string())?;
    let refreshed = mcp(
        world,
        "storage_register",
        json!({"artifact_id":changed_worktree["artifact_id"],"expected_revision":changed_worktree["revision"],"repository_id":repo,"effect":"source_worktree","reviewed_ignored_files":metadata.iter().map(|(path,body)| json!({"path":path,"sha256":sha256_hex(body.as_bytes())})).collect::<Vec<_>>(),"reason":"Refresh changed metadata review"}),
    )?;
    ensure!(
        refreshed["deletable"] == json!(false)
            && reason_codes(&refreshed).contains(&json!("ignored_review_pending")),
        "changed metadata review was not invalidated before rescanning: {}",
        bounded_json(&refreshed)
    );
    let database = world.authority()?;
    let logs = devcoordinator2_control::test_logs::TestLogService::new(
        database.clone(),
        devcoordinator2_control::repository::Registry::new(database),
    );
    let mut retention_cursor = None;
    for _ in 0..64 {
        let step = logs
            .run_maintenance_step(retention_cursor, 32, Duration::from_secs(2))
            .map_err(|error| error.message)?;
        retention_cursor = step.next_worktree_id;
        if step.complete {
            break;
        }
    }
    let inventory = scanned(world, &repo, "reviewed-metadata-after-retention")?;
    ensure!(
        !logs_root.exists(),
        "retired worktree log scaffolding survived supported retention"
    );
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("reviewed metadata inventory missing")?;
    let reviewed_worktree = rows
        .iter()
        .find(|row| row["name"] == "metadata-worktree")
        .cloned()
        .ok_or("reviewed worktree missing after retention")?;
    ensure!(
        !reason_codes(&reviewed_worktree).contains(&json!("unreviewed_ignored_files"))
            && !reason_codes(&reviewed_worktree).contains(&json!("ignored_files_unverified")),
        "exact reviewed metadata remained blocked after supported retention: {}",
        bounded_json(&reviewed_worktree)
    );
    let reviewed_plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[reviewed_worktree["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        reviewed_plan["ready"] == json!(true),
        "reviewed metadata worktree cleanup plan was not ready: {}",
        bounded_json(&reviewed_plan)
    );
    let reviewed_job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":reviewed_plan["plan_id"],"idempotency_key":"remove-reviewed-metadata-worktree"}),
    )?;
    let reviewed_result = wait_job(
        world,
        reviewed_job["job_id"]
            .as_str()
            .ok_or("reviewed cleanup job missing")?,
    )?;
    ensure!(
        reviewed_result["state"] == "completed" && !trees[4].exists(),
        "reviewed metadata worktree cleanup failed: {}",
        bounded_json(&reviewed_result)
    );
    let cache_intent = mcp(
        world,
        "storage_register",
        json!({"artifact_id":cache["artifact_id"],"expected_revision":cache["revision"],"repository_id":repo,"effect":"rebuildable","reason":"Validated linked-worktree dependency cache"}),
    )?;
    ensure!(
        cache_intent["deletable"] == json!(true),
        "linked-worktree cache registration remained blocked: {}",
        bounded_json(&cache_intent)
    );
    let cache_plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[cache["artifact_id"]]}),
    )?;
    ensure!(
        cache_plan["ready"] == json!(true),
        "linked-worktree cache cleanup plan was not ready: {}",
        bounded_json(&cache_plan)
    );
    let cache_job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":cache_plan["plan_id"],"idempotency_key":"remove-linked-worktree-cache"}),
    )?;
    let cache_result = wait_job(
        world,
        cache_job["job_id"]
            .as_str()
            .ok_or("cache cleanup job missing")?,
    )?;
    ensure!(
        cache_result["state"] == "completed"
            && !cache_path.exists()
            && trees[3].join("package.json").is_file(),
        "linked-worktree cache cleanup did not preserve tracked source: {}",
        bounded_json(&cache_result)
    );
    let protected_child = row("protected-child")?;
    let leased_child = row("leased-child")?;
    let protected = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":protected_child["artifact_id"],"expected_revision":protected_child["revision"],"protected":true}),
    )?;
    let refused = world.call(
        "storage.register",
        json!({"artifact_id":clean["artifact_id"],"expected_revision":clean["revision"],"repository_id":repo,"effect":"source_worktree","reason":"Protected nested fixture must remain blocked"}),
    )?;
    ensure!(
        error_code(&refused) == Some("storage_blocked")
            && refused["error"]["message"] == "protected_shared_data",
        "protected nested worktree registration was accepted: {}",
        bounded_json(&refused)
    );
    let protected_revision = protected["revision"]
        .as_u64()
        .ok_or("protected child revision missing")?;
    data(&world.call(
        "storage.protection.set",
        json!({"artifact_id":protected_child["artifact_id"],"expected_revision":protected_revision,"protected":false}),
    )?)?;
    let lease = mcp(
        world,
        "storage_lease_set",
        json!({"artifact_ids":[leased_child["artifact_id"]],"duration_seconds":3600}),
    )?;
    let refused = world.call(
        "storage.register",
        json!({"artifact_id":clean["artifact_id"],"expected_revision":clean["revision"],"repository_id":repo,"effect":"source_worktree","reason":"Leased nested fixture must remain blocked"}),
    )?;
    ensure!(
        error_code(&refused) == Some("storage_blocked")
            && refused["error"]["message"] == "active_lease",
        "leased nested worktree registration was accepted: {}",
        bounded_json(&refused)
    );
    data(&world.call(
        "storage.lease.release",
        json!({"lease_id":lease["lease_id"]}),
    )?)?;
    for child in [&protected_child, &leased_child] {
        let current = mcp(
            world,
            "storage_artifact_get",
            json!({"artifact_id":child["artifact_id"]}),
        )?;
        let registered_child = mcp(
            world,
            "storage_register",
            json!({"artifact_id":child["artifact_id"],"expected_revision":current["revision"],"repository_id":repo,"effect":"rebuildable","reason":"Nested fixture is disposable after safety release"}),
        )?;
        ensure!(
            registered_child["deletable"] == json!(true),
            "nested fixture remained blocked after safety release: {}",
            bounded_json(&registered_child)
        );
    }
    let registered = mcp(
        world,
        "storage_register",
        json!({"artifact_id":clean["artifact_id"],"expected_revision":clean["revision"],"repository_id":repo,"effect":"source_worktree","reason":"Verified disposable fixture worktree has no remaining owner"}),
    )?;
    ensure!(
        registered["deletable"] == true,
        "clean retired worktree remained blocked: {}",
        bounded_json(&registered)
    );
    let renewed = mcp(
        world,
        "storage_register",
        json!({"artifact_id":clean["artifact_id"],"expected_revision":registered["revision"],"repository_id":repo,"effect":"source_worktree","reason":"Renew existing source-worktree disposal intent"}),
    )?;
    ensure!(
        renewed["deletable"] == json!(true),
        "existing cleanup-owned source-worktree intent was not bounded: {}",
        bounded_json(&renewed)
    );
    fs::write(trees[0].join("source.txt"), "dirty after intent\n").map_err(|e| e.to_string())?;
    let guarded_plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[clean["artifact_id"]],"include_persistent_data":true}),
    )?;
    let guarded_job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":guarded_plan["plan_id"],"idempotency_key":"reject-changed-worktree-after-intent"}),
    )?;
    let guarded_result = wait_job(
        world,
        guarded_job["job_id"]
            .as_str()
            .ok_or("guarded cleanup job missing")?,
    )?;
    ensure!(
        matches!(guarded_result["state"].as_str(), Some("failed" | "partial")) && trees[0].exists(),
        "final worktree validation did not reject dirty data after intent: {}",
        bounded_json(&guarded_result)
    );
    fs::write(
        trees[0].join("source.txt"),
        "authoritative fixture source\n",
    )
    .map_err(|e| e.to_string())?;
    let inventory = scanned(world, &repo, "worktree-clean-after-intent-rejection")?;
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("restored storage inventory missing")?;
    let clean = rows
        .iter()
        .find(|row| row["name"] == "clean-worktree")
        .cloned()
        .ok_or("restored clean worktree missing")?;
    // The earlier partial cleanup may already have removed its nested items
    // before the dirty parent was rejected. Recreate a live descendant for the
    // refresh journey; protecting a removed tombstone must not protect new data.
    let refresh_child_path = trees[0].join("protected-child");
    if !refresh_child_path.exists() {
        fs::create_dir(&refresh_child_path).map_err(|e| e.to_string())?;
        chown_path(
            &refresh_child_path,
            world.harness.caller_uid,
            world.harness.caller_gid,
        )?;
    }
    let refresh_inventory = scanned(world, &repo, "revalidation-live-descendant-fixture")?;
    let refresh_child = refresh_inventory["artifacts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "protected-child"))
        .ok_or("live refresh descendant missing")?;
    let refresh_child = mcp(
        world,
        "storage_register",
        json!({"artifact_id":refresh_child["artifact_id"],"expected_revision":refresh_child["revision"],"repository_id":repo,"effect":"rebuildable","reason":"Dedicated live disposable descendant for target revalidation guards"}),
    )?;
    let clean = targeted_worktree_revalidation(world, &clean, &trees[0], &dirty, &refresh_child)?;
    let old = row("old")?;
    let recent = row("recent")?;
    let latest = row("latest")?;
    let rollback = row("required-rollback")?;
    ensure!(
        recent["safety"] == "protected" && latest["safety"] == "protected",
        "two verified generations were not protected"
    );
    ensure!(
        row("invalid")?["deletable"] == false,
        "corrupt backup was counted as verified"
    );
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":rollback["artifact_id"],"expected_revision":rollback["revision"],"protected":true}),
    )?;
    ensure!(pin["deletable"] == false, "required rollback pin failed");
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"],clean["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        plan["ready"] == true,
        "verified source and backup cleanup plan failed: {}",
        bounded_json(&plan)
    );
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"remove-worktree-and-old-backup"}),
    )?;
    let result = wait_job(
        world,
        job["job_id"].as_str().ok_or("MCP cleanup job missing")?,
    )?;
    ensure!(
        result["state"] == "completed",
        "real worktree/backup cleanup failed: {}",
        bounded_json(&result)
    );
    ensure!(
        !trees[0].exists() && !world.repo.join("backups/old").exists(),
        "real worktree or backup remained after cleanup"
    );
    for name in ["recent", "latest", "required-rollback", "invalid"] {
        ensure!(
            world.repo.join("backups").join(name).join("data").is_file(),
            "cleanup removed a protected or unverified backup"
        );
    }
    ensure!(
        trees[1].join("source.txt").is_file() && trees[2].join("source.txt").is_file(),
        "cleanup removed valuable work"
    );
    ensure!(
        fs::read_to_string(world.repo.join("source.txt")).map_err(|e| e.to_string())?
            == "authoritative fixture source\n",
        "cleanup changed the source repository"
    );
    native_backup_retirement(world, &repo)?;
    terminal_checkout_retirement(world, &repo, &worktrees)
}

/// Exercise project checkout retirement against an actual completed test and
/// its persisted evidence. The storage clock belongs to this private daemon.
fn terminal_checkout_retirement(
    world: &World,
    repository: &str,
    worktrees: &Path,
) -> Result<(), String> {
    let source = worktrees.join("terminal-retirement");
    world.git(&[
        "worktree",
        "add",
        "--detach",
        source.to_str().ok_or("fixture path is not UTF-8")?,
        "refs/remotes/origin/main",
    ])?;
    let config = source.join(".devcoordinator.toml");
    fs::write(&config, "schema=2\n[test.retirement]\n[[test.retirement.check]]\nname=\"probe\"\ntier=\"development\"\ncommand=[\"/usr/bin/true\"]\n").map_err(|e| e.to_string())?;
    chown_path(&config, world.harness.caller_uid, world.harness.caller_gid)?;
    let checkout = data(&world.call("repository.register", json!({"path":source}))?)?.clone();
    let configured = data(&world.call("project.configure", json!({
        "expected_revision":0, "name":"Terminal checkout retirement", "slug":"terminal-checkout-retirement",
        "roots":[{"kind":"source","label":"Primary source","path":world.repo},
                 {"kind":"source","label":"Linked checkouts","path":worktrees}],
        "repositories":[{"name":"Fixture","repository_id":repository,"physical_repository_ids":[repository]}]
    }))?)?.clone();
    let project = configured.get("project").unwrap_or(&configured)["project_id"]
        .as_str()
        .ok_or("retirement project ID missing")?;
    let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp() * 1000)
        .map_err(|e| e.to_string())?;
    set_clock(world, now)?;
    let started = world.start_fresh(
        json!({"path":source,"test":"retirement","tier":"development"}),
        None,
    )?;
    let run = test_run_id(&started)?;
    world.wait_status_for(&source, Some(run), &["passed"], Duration::from_secs(90))?;
    let current = source.join(".devcoordinator/test/current");
    ensure!(
        current.join("scratch").is_dir()
            && current.join("artifacts").is_dir()
            && current.join("checks").is_dir(),
        "the real run did not create its framework directories"
    );

    let review = |source: &Path, key: &str| -> Result<Value, String> {
        let copy = data(&world.call(
            "project.checkout.get",
            json!({"project_id":project,"worktree_id":checkout["worktree_id"]}),
        )?)?
        .clone();
        ensure!(
            copy["role"] == "worktree"
                && copy["absolute_path"] == source.to_string_lossy().as_ref(),
            "fixture is not a registered linked checkout"
        );
        let project_status = world.call("project.status", json!({"project_id":project}))?;
        let inputs = json!({"project_id":project,"expected_project_revision":data(&project_status)?["revision"],
            "targets":[{"worktree_id":checkout["worktree_id"],"expected_revision":copy["revision"]}],
            "idempotency_key":format!("terminal-state-review-{key}")});
        let admitted = world.call("project.checkout.remove.plan", inputs)?;
        let job = data(&admitted)?["job"]["job_id"]
            .as_str()
            .ok_or("checkout review ID missing")?;
        let finished = wait_job(world, job)?;
        // A checkout with retained, owner-only log payloads may be rejected
        // before the filesystem review. Keep that real refusal in the receipt.
        if matches!(key, "recent" | "pinned")
            && finished["state"] == "failed"
            && finished["error_code"] == "ignored_files_unverified"
            && source
                .join(".devcoordinator/test/logs/runs")
                .join(run)
                .is_dir()
        {
            return Ok(finished);
        }
        ensure!(
            finished["state"] == "completed",
            "terminal checkout review {key} failed: {}",
            bounded_json(&finished)
        );
        let result = world.call(
            "project.checkout.remove.plan.status",
            json!({"project_id":project,"job_id":job}),
        )?;
        Ok(data(&result)?["plan"].clone())
    };
    let blocked = |plan: &Value| {
        plan["blockers"].as_array().is_some_and(|v| !v.is_empty())
            || plan["error_code"] == "ignored_files_unverified"
    };
    ensure!(
        blocked(&review(&source, "recent")?),
        "a recent test checkout became disposable"
    );

    drain_log_retention(world)?;
    scanned(world, repository, "terminal-checkout-evidence")?;
    let inventory = world.call(
        "storage.inventory",
        json!({"repository_id":repository,"kind":"evidence","query":"retirement"}),
    )?;
    let rows = data(&inventory)?["artifacts"]
        .as_array()
        .ok_or("run inventory missing")?;
    let mut matching = rows.iter().filter(|row| row["name"] == "retirement");
    let row = matching
        .next()
        .ok_or("real retirement test evidence missing")?;
    ensure!(
        matching.next().is_none(),
        "fixture test evidence is ambiguous"
    );
    let pin=world.call("storage.protection.set",json!({"artifact_id":row["artifact_id"],"expected_revision":row["revision"],"protected":true}))?;
    set_clock(world, now + 180 * 86_400_000)?;
    ensure!(
        blocked(&review(&source, "pinned")?) && current.join("summary.json").is_file(),
        "a pinned old run lost its checkout protection"
    );
    data(&world.call("storage.protection.set",json!({"artifact_id":row["artifact_id"],"expected_revision":data(&pin)?["revision"],"protected":false}))?)?;

    // Retire the old sealed payload through its supported operation. This
    // leaves the same terminal metadata and framework directories as a host
    // checkout whose run evidence has already aged out.
    scanned(world, repository, "unprotected-terminal-payload")?;
    let evidence_plan = world.call(
        "storage.cleanup.plan",
        json!({
            "artifact_ids":[row["artifact_id"]], "include_persistent_data":true
        }),
    )?;
    let evidence_plan = data(&evidence_plan)?;
    ensure!(
        evidence_plan["ready"] == true,
        "unprotected evidence is not removable: {}",
        bounded_json(evidence_plan)
    );
    let started = world.call(
        "storage.cleanup.start",
        json!({
            "plan_id":evidence_plan["plan_id"], "idempotency_key":"retire-terminal-payload"
        }),
    )?;
    let removed = wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("evidence cleanup job missing")?,
    )?;
    ensure!(
        removed["state"] == "completed",
        "evidence removal failed: {}",
        bounded_json(&removed)
    );
    drain_log_retention(world)?;
    ensure!(
        !source
            .join(".devcoordinator/test/logs/runs")
            .join(run)
            .exists(),
        "sealed payload survived its removal"
    );

    // Keep the emitted plan bytes at their real historical origin while moving the linked
    // checkout twice through the normal relocation and Git worktree operations.
    let plan_bytes = fs::read(current.join("check-plan.json")).map_err(|e| e.to_string())?;
    let mut source = source;
    for name in ["terminal-intermediate", "terminal-final"] {
        let target = worktrees.join(name);
        let copy = world.call(
            "project.checkout.get",
            json!({"project_id":project,"worktree_id":checkout["worktree_id"]}),
        )?;
        let prepared = world.call("project.checkout.relocate.prepare", json!({
            "project_id":project, "repository_id":repository, "worktree_id":checkout["worktree_id"],
            "old_path":source, "new_path":target, "expected_checkout_revision":data(&copy)?["revision"],
            "idempotency_key":format!("move-{name}")
        }))?;
        let prepared = data(&prepared)?;
        let reference = json!({"relocation_id":prepared["relocation_id"],"expected_fingerprint":prepared["fingerprint"]});
        world.git(&[
            "worktree",
            "move",
            source.to_str().ok_or("invalid old fixture path")?,
            target.to_str().ok_or("invalid new fixture path")?,
        ])?;
        data(&world.call("project.checkout.relocate.verify", reference.clone())?)?;
        let completed = world.call("project.checkout.relocate.commit", reference)?;
        ensure!(
            data(&completed)?["state"] == "committed" && !source.exists(),
            "worktree relocation did not commit"
        );
        source = target;
    }
    let current = source.join(".devcoordinator/test/current");
    ensure!(
        fs::read(current.join("check-plan.json")).map_err(|e| e.to_string())? == plan_bytes,
        "relocation changed the original run plan"
    );
    retire_empty_interrupted_fixture(world, &source, now)?;

    let private_input = current.join("scratch/operator-input.txt");
    fs::write(&private_input, b"unique private fixture input\n").map_err(|e| e.to_string())?;
    chown_path(
        &private_input,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    ensure!(
        blocked(&review(&source, "unrecognized")?) && private_input.is_file(),
        "unrecognized scratch input became disposable"
    );
    fs::remove_file(private_input).map_err(|e| e.to_string())?;
    let plan = review(&source, "aged")?;
    ensure!(
        !blocked(&plan),
        "aged generated checkout remained protected: {}",
        bounded_json(&plan["blockers"])
    );
    ensure!(
        plan["requires_approval"] == true
            && plan["targets"][0]["possible_data_loss"]
                .as_array()
                .is_some_and(|losses| losses
                    .iter()
                    .any(|label| label == "interrupted_run_lifecycle_metadata")),
        "the old interrupted names must be explicitly reviewed"
    );
    let mut request = json!({"project_id":project,"plan_id":plan["plan_id"],"fingerprint":plan["fingerprint"],"idempotency_key":"terminal-approved-removal"});
    if plan["requires_approval"] == true {
        let consent = json!({"kind":"project_checkout_data_loss_consent","project_id":project,"plan_id":plan["plan_id"],"fingerprint":plan["fingerprint"],"effect":plan["effect"],"user_consent_source":"root-acceptance:terminal-checkout-retirement"});
        let decision=world.call("decision.record",json!({"repository_id":repository,"aspect":"data","title":"Remove the private terminal checkout fixture","body":"The fixture owner authorizes removing the exact stale checkout and generated terminal evidence.","technical_note":consent.to_string()}))?;
        let mut approval = request.clone();
        approval["consent_decision_id"] = data(&decision)?["decision_id"].clone();
        approval["idempotency_key"] = json!("terminal-checkout-approval");
        let approved = world.call("project.checkout.remove.approve", approval)?;
        request["approval_receipt_id"] = data(&approved)?["receipt_id"].clone();
    }
    let started = world.call("project.checkout.remove.start", request)?;
    let result = data(&started)?;
    let job = result["job"]["job_id"]
        .as_str()
        .ok_or("checkout removal job missing")?;
    let finished = wait_job(world, job)?;
    let readback = world.call(
        "project.checkout.remove.job",
        json!({"project_id":project,"job_id":job}),
    )?;
    ensure!(
        finished["state"] == "completed"
            && data(&readback)?["job"]["state"] == "completed"
            && !source.exists()
            && world.repo.join("source.txt").is_file(),
        "terminal checkout removal did not preserve the primary and retire its linked source: {}",
        bounded_json(&finished)
    );
    Ok(())
}

fn require_ready_cleanup_plan(plan: &Value, step: &str) -> Result<(), String> {
    let blockers = plan["items"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| item["blockers"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        })
        .take(16)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(",");
    ensure!(
        plan["ready"] == true,
        "cleanup prerequisite failed before {}: blockers=[{}]",
        step,
        blockers
    );
    Ok(())
}

#[test]
fn cleanup_readiness_diagnostic_omits_non_code_content() {
    let blocked = json!({"ready":false,"items":[{"name":"PRIVATE_NAME",
        "blockers":["docker_observation_incomplete","PRIVATE_VALUE","private path/value"]}]});
    assert_eq!(
        require_ready_cleanup_plan(&blocked, "backup mutation").unwrap_err(),
        "cleanup prerequisite failed before backup mutation: blockers=[docker_observation_incomplete]"
    );
    assert!(
        require_ready_cleanup_plan(&json!({"ready":true,"items":[]}), "backup mutation").is_ok()
    );
}

fn native_backup_retirement(world: &mut World, repo: &str) -> Result<(), String> {
    let cutover = world.state.join("cutover");
    fs::create_dir(&cutover).map_err(|e| e.to_string())?;
    fs::set_permissions(&cutover, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    // Historical snapshots stay SQLite fixtures; the current authority is
    // native PostgreSQL and is never opened through the legacy adapter.
    let authority = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
    authority
        .execute_batch(include_str!(
            "../../../../persistence/tests/fixtures/sqlite-schema-34/schema.sql"
        ))
        .map_err(|e| e.to_string())?;
    authority
        .execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('schema_version','34')",
            [],
        )
        .map_err(|e| e.to_string())?;
    let (root_path,name,registered,uid,last_seen):(String,String,String,i64,String)=world.authority_connection()?.query_row("SELECT root_path,display_name,registered_at,registered_by_uid,last_seen_at FROM repositories WHERE repository_id=$1",[repo],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).map_err(|e|e.to_string())?;
    authority.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES(?1,?2,?3,?4,?5,?6)",rusqlite::params![repo,root_path,name,registered,uid,last_seen]).map_err(|e|e.to_string())?;
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64;
    let generations = [
        ("native-pinned", "rolled_back"),
        ("native-active", "recovered"),
        ("native-old", "committed"),
        ("native-recent", "committed"),
        ("native-latest", "committed"),
        ("native-prepared", "prepared"),
        ("native-rolling-back", "rolling_back"),
        ("native-invalid", "committed"),
        ("native-extra", "committed"),
        ("native-nested", "committed"),
        ("native-link", "committed"),
        ("native-pending", "committed"),
    ];
    for (index, (name, status)) in generations.iter().enumerate() {
        let generation = cutover.join(name);
        fs::create_dir(&generation).map_err(|e| e.to_string())?;
        fs::set_permissions(&generation, fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        // Keep native-old as a historical schema-2 snapshot to exercise the
        // original retirement checks; the latest generations use real pg_dump.
        let postgres = matches!(*name, "native-recent" | "native-latest");
        let backup = generation.join(if postgres {
            "authority-before.pgdump"
        } else {
            "authority-before.sqlite3"
        });
        if postgres {
            world
                .authority()?
                .backup(backup.clone())
                .map_err(|e| e.to_string())?;
        } else {
            authority
                .backup(rusqlite::MAIN_DB, &backup, None)
                .map_err(|e| e.to_string())?;
        }
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        write_private_json(
            &generation.join("installation-snapshot.json"),
            &json!({"schema":if postgres {3} else {2},"status":status,"transaction_dir":generation,
                "entries":[],"backup_sha256":if *name == "native-invalid" {"0".repeat(64)} else {sha256_hex(&fs::read(&backup).map_err(|e|e.to_string())?)},
                "candidate_commit":"0".repeat(40)}),
        )?;
        File::open(generation.join("installation-snapshot.json"))
            .and_then(|file| {
                file.set_times(fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH
                        + Duration::from_millis(now - 20_000 + index as u64 * 1000),
                ))
            })
            .map_err(|e| e.to_string())?;
    }
    drop(authority);
    write_private_json(
        &cutover.join("native-pending/retirement-pending.json"),
        &json!({"status":"awaiting_acceptance"}),
    )?;
    fs::write(cutover.join("native-extra/.env"), "PRIVATE_EXTRA_FILE")
        .map_err(|e| e.to_string())?;
    fs::create_dir(cutover.join("native-nested/sessions")).map_err(|e| e.to_string())?;
    fs::write(
        cutover.join("native-nested/sessions/chat.jsonl"),
        "PRIVATE_CHAT_HISTORY",
    )
    .map_err(|e| e.to_string())?;
    fs::remove_file(cutover.join("native-link/authority-before.sqlite3"))
        .map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(
        cutover.join("native-recent/authority-before.pgdump"),
        cutover.join("native-link/authority-before.sqlite3"),
    )
    .map_err(|e| e.to_string())?;
    fs::create_dir(cutover.join("generic-disguise")).map_err(|e| e.to_string())?;
    fs::write(cutover.join("generic-disguise/backup-manifest.json"), "{}")
        .map_err(|e| e.to_string())?;
    for suffix in ["-wal", "-shm"] {
        fs::write(
            cutover.join(format!("native-old/authority-before.sqlite3{suffix}")),
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    for (path, kind) in [
        (world.state.clone(), "backup"),
        (world.state.join("deployments"), "backup"),
        (cutover.join("native-old"), "backup"),
        (cutover.clone(), "dependency_cache"),
    ] {
        let denied = world.call(
            "storage.roots.set",
            json!({"repository_id":repo,
            "expected_revision":0,"label":"Must remain protected","path":path,"kind":kind}),
        )?;
        ensure!(
            denied["ok"] == false && denied["error"]["message"] == "protected_system_data",
            "native backup exception admitted authority state or another root kind"
        );
    }
    let registered = world.call("storage.roots.set", json!({"repository_id":repo,
        "expected_revision":0,"label":"Native recovery generations","path":cutover,"kind":"backup"}))?;
    let registered = data(&registered)?;
    let selection =
        json!({"root_id":registered["root_id"],"expected_revision":registered["revision"]});
    // Registering a root also asks the ordinary scheduler for a scan.
    // Let existing scans finish before taking the independent-source baseline.
    wait_pending_scans(world)?;
    let before = world.call(
        "storage.inventory",
        json!({"repository_id":repo,"limit":100}),
    )?;
    let peer = data(&before)?["artifacts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["group_id"] != registered["root_id"])
        })
        .cloned()
        .ok_or("missing independent source fixture")?;
    let undiscovered = world
        .repo
        .join("outside-selected-storage-root")
        .join("node_modules");
    fs::create_dir_all(&undiscovered).map_err(|e| e.to_string())?;
    // An open file is real current use, even for a finalized old snapshot.
    let active = File::open(cutover.join("native-active/authority-before.sqlite3"))
        .map_err(|e| e.to_string())?;
    let admitted = world.call(
        "storage.scan",
        json!({"repository_id":repo,"root":selection,"idempotency_key":"native-backup-inventory"}),
    )?;
    let completed = wait_job(
        world,
        data(&admitted)?["job_id"]
            .as_str()
            .ok_or("missing root scan job")?,
    )?;
    ensure!(
        completed["state"] == "completed",
        "registered-root scan failed: {}",
        bounded_json(&completed)
    );
    let inventory = world.call(
        "storage.inventory",
        json!({"repository_id":repo,"limit":100}),
    )?;
    let inventory = data(&inventory)?;
    ensure!(
        inventory["artifacts"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|r| r["artifact_id"] == peer["artifact_id"]
                && r["revision"] == peer["revision"]
                && r["verified_at_ms"] == peer["verified_at_ms"])
            && !rows
                .iter()
                .any(|r| r["name"] == "outside-selected-storage-root/node_modules")),
        "scoped scan modified or discovered an independent source"
    );
    let selected_id = registered["root_id"]
        .as_str()
        .ok_or("missing registered root")?;
    let database = world.authority()?;
    let (observed,outside):(i64,i64)=database.read(|db|Ok(db.query_row(
        "WITH selected AS (SELECT (record_json->>'update_sequence')::bigint seq
          FROM storage_artifacts WHERE record_json#>>'{artifact,group_id}'=$1
            AND record_json#>>'{artifact,name}'='native-old' AND removed_at_ms IS NULL)
         SELECT count(*), count(*) FILTER(WHERE a.record_json#>>'{artifact,group_id}' IS DISTINCT FROM $1)
         FROM storage_artifacts a JOIN selected ON (a.record_json->>'update_sequence')::bigint=selected.seq",
        [selected_id],|row|Ok((row.get(0)?,row.get(1)?))
    )?)).map_err(|e|e.to_string())?;
    database.close().map_err(|e| e.to_string())?;
    ensure!(
        observed >= 13 && outside == 0,
        "registered-root transaction published unrelated catalogue rows"
    );
    fs::remove_dir(&undiscovered).map_err(|e| e.to_string())?;
    fs::remove_dir(undiscovered.parent().unwrap()).map_err(|e| e.to_string())?;
    let stale=world.call("storage.scan",json!({"repository_id":repo,"root":{"root_id":registered["root_id"],"expected_revision":0},"idempotency_key":"native-backup-stale-registration"}))?;
    let stale = wait_job(
        world,
        data(&stale)?["job_id"]
            .as_str()
            .ok_or("missing stale scan job")?,
    )?;
    ensure!(
        stale["state"] == "failed" && stale["error_code"] == "root_changed",
        "stale registered scan was accepted"
    );
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("native inventory missing")?;
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or_else(|| format!("native backup {name} missing"))
    };
    let old = row("native-old")?;
    let in_use = row("native-active")?;
    ensure!(
        in_use["deletable"] == false
            && in_use["reasons"]
                .as_array()
                .is_some_and(|v| v.contains(&json!("active_process"))),
        "open native backup protection was not verified: {}",
        bounded_json(&in_use)
    );
    for name in [
        "native-prepared",
        "native-rolling-back",
        "native-invalid",
        "native-extra",
        "native-nested",
        "native-link",
        "native-pending",
        "generic-disguise",
    ] {
        ensure!(
            row(name)?["deletable"] == false,
            "unverified native generation was removable: {name}"
        );
    }
    for name in ["native-recent", "native-latest"] {
        ensure!(
            row(name)?["reasons"]
                .as_array()
                .is_some_and(|v| v.contains(&json!("required_recovery"))),
            "incomplete or damaged snapshots displaced a verified recovery generation"
        );
    }
    let pin = mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":row("native-pinned")?["artifact_id"],
        "expected_revision":row("native-pinned")?["revision"],"protected":true}),
    )?;
    let protected_plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[pin["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        protected_plan["ready"] == false,
        "native recovery pin was bypassed"
    );
    drop(active);

    let expect_blocked =
        |world: &World, plan: &Value, key: &str, code: &str| -> Result<(), String> {
            require_ready_cleanup_plan(plan, key)?;
            let job = mcp(
                world,
                "storage_cleanup_start",
                json!({"plan_id":plan["plan_id"],"idempotency_key":key}),
            )?;
            let result = wait_job(
                world,
                job["job_id"]
                    .as_str()
                    .ok_or("blocked cleanup job missing")?,
            )?;
            ensure!(
                result["state"] == "failed"
                    && result["receipts"][0]["status"] == "blocked"
                    && result["receipts"][0]["code"] == code,
                "changed native backup was not blocked before removal: {}",
                bounded_json(&result)
            );
            Ok(())
        };

    // Changing the root must not make the original child inode eligible.
    let displaced = world.state.join("cutover-displaced");
    let replaced = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"]],"include_persistent_data":true}),
    )?;
    require_ready_cleanup_plan(&replaced, "native-root-replaced")?;
    fs::rename(&cutover, &displaced).map_err(|e| e.to_string())?;
    fs::create_dir(&cutover).map_err(|e| e.to_string())?;
    fs::rename(displaced.join("native-old"), cutover.join("native-old"))
        .map_err(|e| e.to_string())?;
    expect_blocked(
        world,
        &replaced,
        "native-root-replaced",
        "configured_root_identity_changed",
    )?;
    ensure!(
        cutover
            .join("native-old/authority-before.sqlite3")
            .is_file(),
        "changed root was mutated"
    );
    fs::rename(cutover.join("native-old"), displaced.join("native-old"))
        .map_err(|e| e.to_string())?;
    fs::remove_dir(&cutover).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(&displaced, &cutover).map_err(|e| e.to_string())?;
    let alias = world.call(
        "storage.roots.set",
        json!({"root_id":"native-alias", "repository_id":repo,
        "expected_revision":0,"label":"Forbidden native alias","path":cutover,"kind":"backup"}),
    )?;
    ensure!(alias["ok"] == false, "symlinked native root was registered");
    fs::remove_file(&cutover).map_err(|e| e.to_string())?;
    fs::rename(&displaced, &cutover).map_err(|e| e.to_string())?;
    scanned(world, repo, "native-root-restored")?;

    let generation = cutover.join("native-old");
    let displaced_generation = cutover.join("native-old-displaced");
    let replaced = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"]],"include_persistent_data":true}),
    )?;
    require_ready_cleanup_plan(&replaced, "native-generation-replaced")?;
    fs::rename(&generation, &displaced_generation).map_err(|e| e.to_string())?;
    fs::create_dir(&generation).map_err(|e| e.to_string())?;
    expect_blocked(
        world,
        &replaced,
        "native-generation-replaced",
        "identity_changed",
    )?;
    fs::remove_dir(&generation).map_err(|e| e.to_string())?;
    fs::rename(&displaced_generation, &generation).map_err(|e| e.to_string())?;

    scanned(world, repo, "native-generation-restored")?;
    let changed = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"]],"include_persistent_data":true}),
    )?;
    require_ready_cleanup_plan(&changed, "native-contents-changed")?;
    fs::write(generation.join(".env"), "PRIVATE_ADDED_AFTER_PLAN").map_err(|e| e.to_string())?;
    expect_blocked(
        world,
        &changed,
        "native-contents-changed",
        "native_backup_contents_changed",
    )?;
    ensure!(
        generation.join("authority-before.sqlite3").is_file(),
        "unexpected content allowed partial native removal"
    );
    fs::remove_file(generation.join(".env")).map_err(|e| e.to_string())?;

    scanned(world, repo, "native-contents-restored")?;
    let changed = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"]],"include_persistent_data":true}),
    )?;
    require_ready_cleanup_plan(&changed, "native-backup-bytes-changed")?;
    let backup_path = generation.join("authority-before.sqlite3");
    let header_path = generation.join("installation-snapshot.json");
    let backup_bytes = fs::read(&backup_path).map_err(|e| e.to_string())?;
    let header_bytes = fs::read(&header_path).map_err(|e| e.to_string())?;
    let header_time = fs::metadata(&header_path)
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?;
    let changed_backup = rusqlite::Connection::open(&backup_path).map_err(|e| e.to_string())?;
    changed_backup
        .execute("CREATE TABLE retirement_changed_fixture(value INTEGER)", [])
        .map_err(|e| e.to_string())?;
    drop(changed_backup);
    let mut header: Value = serde_json::from_slice(&header_bytes).map_err(|e| e.to_string())?;
    header["backup_sha256"] = json!(sha256_hex(
        &fs::read(&backup_path).map_err(|e| e.to_string())?
    ));
    write_private_json(&header_path, &header)?;
    expect_blocked(
        world,
        &changed,
        "native-backup-bytes-changed",
        "backup_changed",
    )?;
    fs::write(&backup_path, &backup_bytes).map_err(|e| e.to_string())?;
    fs::write(&header_path, &header_bytes).map_err(|e| e.to_string())?;
    File::open(&header_path)
        .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(header_time)))
        .map_err(|e| e.to_string())?;

    scanned(world, repo, "native-backup-bytes-restored")?;
    let floor = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"]],"include_persistent_data":true}),
    )?;
    require_ready_cleanup_plan(&floor, "native-retention-floor-changed")?;
    let retained = cutover.join("native-latest/authority-before.pgdump");
    let retained_bytes = fs::read(&retained).map_err(|e| e.to_string())?;
    fs::write(&retained, b"damaged after planning").map_err(|e| e.to_string())?;
    expect_blocked(
        world,
        &floor,
        "native-retention-floor-changed",
        "required_recovery",
    )?;
    fs::write(&retained, &retained_bytes).map_err(|e| e.to_string())?;

    let refreshed = scanned(world, repo, "native-backup-before-cleanup")?;
    let active = refreshed["artifacts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["name"] == "native-active"))
        .ok_or("released native backup missing")?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[old["artifact_id"], active["artifact_id"]],"include_persistent_data":true}),
    )?;
    ensure!(
        plan["ready"] == true,
        "native backup plan failed: {}",
        bounded_json(&plan)
    );
    let job = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"native-retirement"}),
    )?;
    let result = wait_job(
        world,
        job["job_id"].as_str().ok_or("native cleanup job missing")?,
    )?;
    ensure!(
        result["state"] == "completed",
        "native backup removal failed: {}",
        bounded_json(&result)
    );
    ensure!(
        !generation.exists() && !cutover.join("native-active").exists(),
        "obsolete native generations remained"
    );
    for (name, _) in generations {
        if name != "native-old" && name != "native-active" {
            ensure!(
                cutover.join(name).is_dir(),
                "native cleanup removed a retained generation: {name}"
            );
        }
    }
    ensure!(
        fs::read(cutover.join("native-extra/.env")).map_err(|e| e.to_string())?
            == b"PRIVATE_EXTRA_FILE"
            && fs::read(cutover.join("native-nested/sessions/chat.jsonl"))
                .map_err(|e| e.to_string())?
                == b"PRIVATE_CHAT_HISTORY",
        "native retirement changed credential or chat files"
    );
    data(&world.call("repository.list", json!({}))?)?;
    ensure!(
        world
            .authority_connection()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM repositories WHERE repository_id=$1)",
                [repo],
                |row| row.get::<_, bool>(0)
            )
            .map_err(|e| e.to_string())?,
        "native retirement removed authority state"
    );
    Ok(())
}

pub(super) fn real_files_and_protection(world: &mut World) -> Result<(), String> {
    world.write_config("schema = 2\n")?;
    world.write_owned(".gitignore", "cache/\n")?;
    world.write_owned("source.txt", "valuable tracked source\n")?;
    world.git(&["add", "."])?;
    world.git(&[
        "-c",
        "user.name=Storage fixture",
        "-c",
        "user.email=storage@example.invalid",
        "commit",
        "-qm",
        "storage fixture",
    ])?;
    let registration = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registration)?["repository_id"]
        .as_str()
        .ok_or("repository id missing")?
        .to_owned();
    world.write_owned("cache/disposable/output.bin", vec![73_u8; 16384])?;
    world.write_owned("cache/independent/output.bin", vec![84_u8; 16384])?;
    world.write_owned("cache/changed/output.bin", vec![91_u8; 16384])?;
    world.write_owned("cache/interrupted/output.bin", vec![33_u8; 16384])?;
    let root=world.call("storage.roots.set",json!({"repository_id":repo,"expected_revision":0,"label":"Isolated build cache","path":world.repo.join("cache"),"kind":"dependency_cache"}))?;
    data(&root)?;
    let began = Instant::now();
    let started = cli(
        world,
        "storage.scan",
        json!({"repository_id":repo,"idempotency_key":"storage-initial"}),
    )?;
    world
        .measurements
        .insert("scan_submission_ms".into(), began.elapsed().as_millis());
    let scan_id = data(&started)?["job_id"]
        .as_str()
        .ok_or("scan id missing")?
        .to_owned();
    let scan = wait_job(world, &scan_id)?;
    ensure!(
        scan["state"] == "completed",
        "scan did not complete: {}",
        bounded_json(&scan)
    );
    let began = Instant::now();
    let inventory = mcp(world, "storage_inventory", json!({"repository_id":repo}))?;
    world
        .measurements
        .insert("inventory_read_ms".into(), began.elapsed().as_millis());
    let rows = inventory["artifacts"]
        .as_array()
        .ok_or("artifact rows missing")?;
    let target = rows
        .iter()
        .find(|r| r["name"] == "disposable")
        .ok_or_else(|| format!("generated artifact missing: {}", bounded_json(&inventory)))?
        .clone();
    ensure!(
        target["safety"] == "safe",
        "unused isolated cache was not safe: {}",
        bounded_json(&target)
    );
    ensure!(
        target["allocated_bytes"].as_u64().unwrap_or(0) >= 16384,
        "size was not measured"
    );
    ensure!(
        target["automatic_eligible"] == false,
        "unknown historic activity skipped the observation period"
    );
    let id = target["artifact_id"]
        .as_str()
        .ok_or("artifact id missing")?;
    let protected = world.call(
        "storage.protection.set",
        json!({"artifact_id":id,"expected_revision":target["revision"],"protected":true}),
    )?;
    let protected = data(&protected)?;
    ensure!(
        protected["safety"] == "protected" && protected["deletable"] == false,
        "protection was not persisted"
    );
    let blocked = world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?;
    ensure!(
        data(&blocked)?["ready"] == false,
        "protected data acquired a ready plan"
    );
    let independent = rows
        .iter()
        .find(|row| row["name"] == "independent")
        .ok_or("independent generated output missing")?;
    let selection = json!([id, independent["artifact_id"]]);
    let all = world.call(
        "storage.cleanup.plan",
        json!({"artifact_ids":selection,"atomic":true}),
    )?;
    ensure!(
        data(&all)?["atomic"] == true
            && data(&all)?["ready"] == false
            && data(&all)?["reclaimable_bytes"] == 0,
        "a held atomic batch advertised executable items"
    );
    let mixed = cli(
        world,
        "storage.cleanup.plan",
        json!({"artifact_ids":selection}),
    )?;
    let mixed = data(&mixed)?;
    ensure!(
        mixed["atomic"] == false
            && mixed["ready"] == true
            && mixed["reclaimable_bytes"] == independent["allocated_bytes"],
        "an independent local output could not progress beside a pinned output"
    );
    let started = world.call(
        "storage.cleanup.start",
        json!({"plan_id":mixed["plan_id"],"idempotency_key":"independent-beside-pinned"}),
    )?;
    let partial = wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("partial cleanup id missing")?,
    )?;
    ensure!(
        partial["state"] == "partial"
            && partial["receipts"][0]["artifact_id"] == id
            && partial["receipts"][0]["status"] == "blocked"
            && partial["receipts"][0]["code"] == "explicitly_protected"
            && partial["receipts"][1]["artifact_id"] == independent["artifact_id"]
            && partial["receipts"][1]["status"] == "removed"
            && world.repo.join("cache/disposable/output.bin").is_file()
            && !world.repo.join("cache/independent").exists(),
        "partial cleanup lost a pin, an independent output or its receipt"
    );
    let released = world.call(
        "storage.protection.set",
        json!({"artifact_id":id,"expected_revision":protected["revision"],"protected":false}),
    )?;
    ensure!(
        data(&released)?["deletable"] == true,
        "removing a pin did not restore eligible cache state"
    );
    let plan = world.call("storage.cleanup.plan", json!({"artifact_ids":[id]}))?;
    let plan = data(&plan)?;
    ensure!(plan["ready"] == true, "cache cleanup plan was blocked");
    let plan_id = plan["plan_id"].as_str().ok_or("plan id missing")?;
    let started = cli(
        world,
        "storage.cleanup.start",
        json!({"plan_id":plan_id,"idempotency_key":"remove-cache"}),
    )?;
    let job_id = data(&started)?["job_id"]
        .as_str()
        .ok_or("cleanup id missing")?
        .to_owned();
    let completed = wait_job(world, &job_id)?;
    ensure!(
        completed["state"] == "completed",
        "cleanup did not complete: {}",
        bounded_json(&completed)
    );
    ensure!(
        !world.repo.join("cache/disposable").exists(),
        "cleanup did not remove the real files"
    );
    ensure!(
        fs::read_to_string(world.repo.join("source.txt")).map_err(|e| e.to_string())?
            == "valuable tracked source\n",
        "cleanup changed tracked source"
    );
    let retried = cli(
        world,
        "storage.cleanup.start",
        json!({"plan_id":plan_id,"idempotency_key":"remove-cache"}),
    )?;
    ensure!(
        data(&retried)?["job_id"] == job_id,
        "retry did not return the original receipt"
    );

    let changed = rows
        .iter()
        .find(|r| r["name"] == "changed")
        .ok_or("changed fixture missing")?;
    let changed_id = changed["artifact_id"]
        .as_str()
        .ok_or("changed id missing")?;
    let plan = world.call("storage.cleanup.plan", json!({"artifact_ids":[changed_id]}))?;
    let plan = data(&plan)?;
    ensure!(plan["ready"] == true, "unchanged fixture was blocked");
    fs::rename(
        world.repo.join("cache/changed"),
        world.repo.join("saved-original"),
    )
    .map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(
        world.repo.join("saved-original"),
        world.repo.join("cache/changed"),
    )
    .map_err(|e| e.to_string())?;
    let started = world.call(
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"reject-substitution"}),
    )?;
    let failed = wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("substitution job id missing")?,
    )?;
    ensure!(
        failed["state"] == "failed",
        "substituted target was not refused"
    );
    ensure!(
        world.repo.join("saved-original/output.bin").is_file(),
        "cleanup followed a substituted link"
    );
    let row = world.call("storage.artifact.get", json!({"artifact_id":changed_id}))?;
    ensure!(
        data(&row)?["deletable"] == false,
        "failed safety evidence remained labelled safe"
    );
    world.stop_daemon(false)?;
    world.start_daemon(None, None, None)?;
    let retained = world.call("storage.job.status", json!({"job_id":job_id}))?;
    ensure!(
        data(&retained)?["state"] == "completed",
        "cleanup receipt did not survive restart"
    );

    let interrupted = rows
        .iter()
        .find(|r| r["name"] == "interrupted")
        .ok_or("restart fixture missing")?;
    let plan = world.call(
        "storage.cleanup.plan",
        json!({"artifact_ids":[interrupted["artifact_id"]]}),
    )?;
    ensure!(
        data(&plan)?["ready"] == true,
        "restart fixture plan is not ready"
    );
    fs::write(
        world.state.join("storage-crash-after-remove"),
        b"isolated acceptance failpoint",
    )
    .map_err(|e| e.to_string())?;
    let started = world.call(
        "storage.cleanup.start",
        json!({"plan_id":data(&plan)?["plan_id"],"idempotency_key":"interrupted-real-removal"}),
    )?;
    let interrupted_id = data(&started)?["job_id"]
        .as_str()
        .ok_or("interrupted job missing")?
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if world
            .daemon
            .as_mut()
            .ok_or("fixture daemon missing")?
            .try_wait()
            .map_err(|e| e.to_string())?
            .is_some()
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "isolated cleanup did not reach crash boundary"
        );
        thread::sleep(Duration::from_millis(50));
    }
    world.daemon.take();
    ensure!(
        !world.repo.join("cache/interrupted").exists(),
        "crash happened before real removal"
    );
    world.start_daemon(None, None, None)?;
    let recovered = wait_job(world, &interrupted_id)?;
    ensure!(
        recovered["state"] == "completed",
        "interrupted cleanup did not reconcile: {}",
        bounded_json(&recovered)
    );
    ensure!(
        recovered["receipts"]
            .as_array()
            .is_some_and(|r| r.len() == 1),
        "restart duplicated the removal receipt"
    );
    ensure!(
        recovered["unmeasured_items"] == 1 && recovered["reclaimed_bytes"] == 0,
        "restart invented a reclaimed-space measurement"
    );
    stale_discovery_order(world, &repo)?;
    generated_output_safety(world, &repo)?;
    Ok(())
}

fn generated_output_safety(world: &World, repo: &str) -> Result<(), String> {
    world.write_owned(
        "program.c",
        "#include <unistd.h>\nint main(void) { for (;;) pause(); }\n",
    )?;
    world.write_owned("generated/compiler/.keep", "")?;
    for directory in ["generated", "generated/compiler"] {
        chown_path(
            &world.repo.join(directory),
            world.harness.caller_uid,
            world.harness.caller_gid,
        )?;
    }
    let metadata = [
        ".ssh/key",
        ".aws/credentials",
        ".gnupg/key",
        "sessions/chat",
        "archived_sessions/chat",
        ".env",
        ".netrc",
        ".npmrc",
        "auth.json",
        "credentials.json",
        "id_rsa",
        "id_ed25519",
    ];
    for (index, name) in metadata.iter().enumerate() {
        world.write_owned(
            &format!("generated/protected-{index}/{name}"),
            "fixture protected metadata",
        )?;
    }
    for name in [
        ".env.example",
        ".ssh-example/config",
        "credentials.md",
        "id_rsa.pub",
    ] {
        world.write_owned(
            &format!("generated/compiler/{name}"),
            "public generated example",
        )?;
    }
    world.write_owned("build/unclassified", "unknown historical output")?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &world.repo,
        "/usr/bin/cc",
        &["program.c", "-o", "generated/compiler/program"],
        &world.base,
    )?;
    data(&world.call("storage.roots.set", json!({"repository_id":repo,"expected_revision":0,"label":"Declared compiler outputs","path":world.repo.join("generated"),"kind":"build_output"}))?)?;
    struct RunningOutput(Child);
    impl Drop for RunningOutput {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let executable = world.repo.join("generated/compiler/program");
    let mut running = RunningOutput(
        Command::new("setpriv")
            .args([
                format!("--reuid={}", world.harness.caller_uid),
                format!("--regid={}", world.harness.caller_gid),
                "--clear-groups".into(),
                "--".into(),
            ])
            .arg(&executable)
            .current_dir(&world.repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_link(format!("/proc/{}/exe", running.0.id()))
        .ok()
        .as_ref()
        != Some(&executable)
    {
        ensure!(
            running.0.try_wait().map_err(|e| e.to_string())?.is_none() && Instant::now() < deadline,
            "compiled fixture did not start"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let active = scanned(world, repo, "generated-active")?;
    let rows = active["artifacts"]
        .as_array()
        .ok_or("generated rows missing")?;
    let find = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or_else(|| format!("generated {name} missing"))
    };
    let build = find("compiler")?;
    let unknown = find("build")?;
    let mut failures = Vec::new();
    if build["deletable"] != false
        || !build["reasons"]
            .as_array()
            .is_some_and(|r| r.contains(&json!("active_process")))
    {
        failures.push("a running generated executable was removable");
    }
    for (index, _) in metadata.iter().enumerate() {
        let protected = find(&format!("protected-{index}"))?;
        if protected["deletable"] != false
            || !protected["reasons"]
                .as_array()
                .is_some_and(|r| r.contains(&json!("protected_source_or_credentials")))
        {
            failures
                .push("declaring generated output made nested credentials or history removable");
        }
    }
    if unknown["deletable"] != false {
        failures.push("unrecognized output was removable without ownership evidence");
    }
    drop(running);
    scanned(world, repo, "generated-inactive")?;
    let request = cli(
        world,
        "storage.cleanup.plan",
        json!({"artifact_ids":[build["artifact_id"].as_str().ok_or("build id missing")?]}),
    )?;
    let plan = data(&request)?;
    ensure!(
        plan["ready"] == true,
        "unused compiled output did not become removable"
    );
    let started = cli(
        world,
        "storage.cleanup.start",
        json!({"plan_id":plan["plan_id"].as_str().ok_or("build plan missing")?,"idempotency_key":"remove-compiled-output"}),
    )?;
    let done = wait_job(
        world,
        data(&started)?["job_id"]
            .as_str()
            .ok_or("build job missing")?,
    )?;
    if done["state"] != "completed"
        || executable.exists()
        || !world.repo.join("program.c").is_file()
        || metadata.iter().enumerate().any(|(index, name)| {
            !world
                .repo
                .join(format!("generated/protected-{index}/{name}"))
                .is_file()
        })
        || !world.repo.join("build/unclassified").is_file()
    {
        failures.push("compiled output cleanup did not preserve source and unrelated data");
    }
    ensure!(
        failures.is_empty(),
        "generated output safety failures: {}",
        failures.join("; ")
    );
    Ok(())
}

fn stale_discovery_order(world: &World, repo: &str) -> Result<(), String> {
    for name in ["ordering-delete", "ordering-keep", "ordering-invalid"] {
        world.write_owned(&format!("cache/{name}/data"), vec![77_u8; 4096])?;
    }
    scanned(world, repo, "ordering-baseline")?;
    let barrier = world.state.join("storage-pause-scan");
    fs::write(&barrier, b"ordering-old-global").map_err(|e| e.to_string())?;
    let old = world.call(
        "storage.scan",
        json!({"idempotency_key":"ordering-old-global"}),
    )?;
    let old_id = data(&old)?["job_id"]
        .as_str()
        .ok_or("old scan id missing")?;
    let deadline = Instant::now() + ORDERING_SCAN_BUDGET;
    while !barrier.with_extension("ready").exists() {
        ensure!(
            Instant::now() < deadline,
            "old scan did not reach its observation barrier"
        );
        thread::sleep(Duration::from_millis(25));
    }
    set_clock(
        world,
        (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as u64 + 5000,
    )?;
    let fresh = scanned(world, repo, "ordering-new-project")?;
    let rows = fresh["artifacts"]
        .as_array()
        .ok_or("new scan rows missing")?;
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .cloned()
            .ok_or_else(|| format!("{name} missing"))
    };
    let removed = row("ordering-delete")?;
    let kept = row("ordering-keep")?;
    let invalid = row("ordering-invalid")?;
    mcp(
        world,
        "storage_protection_set",
        json!({"artifact_id":kept["artifact_id"],"expected_revision":kept["revision"],"protected":true}),
    )?;
    let plan = mcp(
        world,
        "storage_cleanup_plan",
        json!({"artifact_ids":[removed["artifact_id"],invalid["artifact_id"]]}),
    )?;
    ensure!(plan["ready"] == true, "ordering cleanup was not ready");
    fs::rename(
        world.repo.join("cache/ordering-invalid"),
        world.repo.join("ordering-saved"),
    )
    .map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(
        world.repo.join("ordering-saved"),
        world.repo.join("cache/ordering-invalid"),
    )
    .map_err(|e| e.to_string())?;
    let cleanup = mcp(
        world,
        "storage_cleanup_start",
        json!({"plan_id":plan["plan_id"],"idempotency_key":"ordering-cleanup"}),
    )?;
    let receipt = wait_job(
        world,
        cleanup["job_id"]
            .as_str()
            .ok_or("ordering cleanup id missing")?,
    )?;
    ensure!(
        receipt["state"] == "partial",
        "ordering cleanup did not preserve its partial result: {}",
        bounded_json(&receipt)
    );
    fs::remove_file(&barrier).map_err(|e| e.to_string())?;
    ensure!(
        wait_job(world, old_id)?["state"] == "completed",
        "older scan did not finish"
    );
    let mut failures = Vec::new();
    let removed_after = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":removed["artifact_id"]}),
    )?;
    if removed_after["removed_at_ms"].is_null() || world.repo.join("cache/ordering-delete").exists()
    {
        failures.push("older discovery resurrected removed data");
    }
    let kept_after = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":kept["artifact_id"]}),
    )?;
    if kept_after["verified_at_ms"] != kept["verified_at_ms"] || kept_after["protected"] != true {
        failures.push("older discovery replaced newer verification or protection");
    }
    let invalid_after = mcp(
        world,
        "storage_artifact_get",
        json!({"artifact_id":invalid["artifact_id"]}),
    )?;
    if invalid_after["deletable"] != false || !world.repo.join("ordering-saved/data").is_file() {
        failures.push("older discovery cleared a failed identity check");
    }
    // A genuinely later observation must still admit a replacement as a new
    // resource; the ordering guard must not permanently hide a reused path.
    world.write_owned("cache/ordering-delete/replacement", vec![88_u8; 4096])?;
    let replacement = scanned(world, repo, "ordering-legitimate-replacement")?;
    if !replacement["artifacts"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["name"] == "ordering-delete" && r["removed_at_ms"].is_null())
    }) {
        failures.push("new discovery could not observe a legitimate replacement");
    }
    ensure!(
        failures.is_empty(),
        "scan ordering failures: {}",
        failures.join("; ")
    );
    Ok(())
}

fn retire_empty_interrupted_fixture(world: &World, source: &Path, now: u64) -> Result<(), String> {
    use devcoordinator2_api::results::TestStatus;
    use devcoordinator2_control::test_state::{TestRunStore, terminal_status};
    let id = "t20260730T000000Z-abcdef";
    let store = TestRunStore;
    let mut row = store
        .read_current_summary(source)
        .map_err(|e| e.to_string())?
        .ok_or("missing fixture summary")?;
    row.run_id = id.into();
    row.started_at = "2026-07-30T00:00:00Z".into();
    terminal_status(
        &mut row,
        TestStatus::TimedOut,
        "2026-07-30T00:00:10Z".into(),
        10.0,
        None,
        None,
    );
    let uid = world.harness.caller_uid;
    let gid = world.harness.caller_gid;
    store
        .record_history(source, &row, uid, gid)
        .map_err(|e| e.to_string())?;
    let logs = source.join(".devcoordinator/test/logs");
    let runs = logs.join("runs");
    let run = runs.join(id);
    fs::create_dir_all(run.join("checks")).map_err(|e| e.to_string())?;
    for directory in [&logs, &runs] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o711))
            .map_err(|e| e.to_string())?;
    }
    chown_path(&run, uid, gid)?;
    chown_path(&run.join("checks"), uid, gid)?;
    let lease = run.join("active.lock");
    fs::write(&lease, []).map_err(|e| e.to_string())?;
    chown_path(&lease, uid, gid)?;
    store
        .prepare_log_metadata(source, &row, uid, gid)
        .map_err(|e| e.to_string())?;
    let manifest = run.join("run.json");
    let bytes = fs::read(&manifest).map_err(|e| e.to_string())?;
    let stat = run.metadata().map_err(|e| e.to_string())?;
    let request = json!({"path":source,"finished_before_ms":now,"runs":[{"run_id":id,"device":stat.dev(),"inode":stat.ino()}]});
    let retire = || -> Result<Value, String> {
        let result = world.call("test.log.retention.retire_aged", request.clone())?;
        Ok(data(&result)?["runs"][0]["status"].clone())
    };
    chown_path(&manifest, 0, 0)?;
    ensure!(
        retire()? == "unverified" && fs::read(&manifest).map_err(|e| e.to_string())? == bytes,
        "an interrupted manifest with the wrong owner changed"
    );
    chown_path(&manifest, uid, gid)?;
    ensure!(
        retire()? == "retired" && !logs.exists() && retire()? == "missing",
        "the exact interrupted run or its last empty root survived retirement"
    );
    let history = store
        .find_history(source, id)
        .map_err(|e| e.to_string())?
        .ok_or("lost terminal history")?;
    ensure!(
        history.status == TestStatus::TimedOut,
        "retiring an incomplete log changed terminal history"
    );
    // Two older native runs have only their original running manifests, locks,
    // and empty check directories. No retry evidence attests those check names.
    // Automatic retirement keeps them. The enclosing checkout journey reviews
    // and consents to the exact local loss, with both manifests in private custody.
    fs::create_dir_all(&runs).map_err(|e| e.to_string())?;
    for dir in [&logs, &runs] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o711)).map_err(|e| e.to_string())?;
    }
    let maintenance = logs.join("maintenance.lock");
    fs::write(&maintenance, []).map_err(|e| e.to_string())?;
    fs::set_permissions(&maintenance, fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    for (id, checks) in [
        (
            "t20260730T000001Z-aabbcc",
            &[
                "schema",
                "types",
                "selection-equivalence",
                "postgres-setup-37a8eec1ce19687d",
            ][..],
        ),
        (
            "t20260730T000002Z-aabbcc",
            &[
                "evidence-services",
                "types",
                "postgres-setup-37a8eec1ce19687d",
            ][..],
        ),
    ] {
        row.run_id = id.into();
        let run = runs.join(id);
        let check_root = run.join("checks");
        fs::create_dir_all(&check_root).map_err(|e| e.to_string())?;
        for dir in [run.clone(), check_root.clone()]
            .into_iter()
            .chain(checks.iter().map(|name| check_root.join(name)))
        {
            if !dir.exists() {
                fs::create_dir(&dir).map_err(|e| e.to_string())?;
            }
            chown_path(&dir, uid, gid)?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let lock = run.join("active.lock");
        fs::write(&lock, []).map_err(|e| e.to_string())?;
        chown_path(&lock, uid, gid)?;
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        store
            .record_history(source, &row, uid, gid)
            .map_err(|e| e.to_string())?;
        store
            .prepare_log_metadata(source, &row, uid, gid)
            .map_err(|e| e.to_string())?;
        let original = fs::read(run.join("run.json")).map_err(|e| e.to_string())?;
        let stat = run.metadata().map_err(|e| e.to_string())?;
        let response = world.call(
            "test.log.retention.retire_aged",
            json!({"path":source,"finished_before_ms":now,
            "runs":[{"run_id":id,"device":stat.dev(),"inode":stat.ino()}]}),
        )?;
        ensure!(
            data(&response)?["runs"][0]["status"] == "unverified"
                && fs::read(run.join("run.json")).map_err(|e| e.to_string())? == original,
            "automatic retirement lost an interrupted manifest without retry provenance"
        );
    }
    Ok(())
}
