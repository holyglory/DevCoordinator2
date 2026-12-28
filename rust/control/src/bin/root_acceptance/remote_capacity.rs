//! A private instance with one occupied local slot. The remote wrappers
//! exercise real systemd processes and never contact any external machine.

use super::*;

fn check<'a>(status: &'a Value, name: &str) -> Option<&'a Value> {
    status["checks"]
        .as_array()?
        .iter()
        .find(|row| row["name"] == name)
}

fn wait_until(
    world: &World,
    path: &Path,
    predicate: impl Fn(&Value) -> bool,
    failure: &str,
) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let response = world.call("test.status", json!({"path":path}))?;
        let status = data(&response)?;
        if predicate(status) {
            return Ok(status.clone());
        }
        ensure!(
            status["status"] == "running" && Instant::now() < deadline,
            failure
        );
        thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn under_load(world: &mut World) -> Result<(), String> {
    // Seed only this stopped, marker-owned database. An administrator cap
    // would be a hard limit on *all* work and cannot model a learned limit.
    world.stop_daemon(false)?;
    let authority = world.authority()?;
    authority
        .transaction(|tx| {
            tx.execute(
                "UPDATE test_capacity_state SET learned_capacity=1 WHERE singleton=1",
                [],
            )?;
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    authority.close().map_err(|error| error.to_string())?;
    let policy = world.base.join("remote-capacity.json");
    write_private_json(&policy, &json!({"schema":1,"authorizations":[]}))?;
    world.start_daemon(None, None, None)?;
    let (listener, gate) = database_case_gate(world)?;
    let command = command_json(&fixture_command(
        world,
        &["hold-socket", gate.to_str().ok_or("invalid gate")?],
    ))?;
    let wrapper = "test -n \"$DEVCOORDINATOR_CHECK_NAME\" && test \"$ROLE\" = collect\n";
    world.write_owned("dispatch.sh", wrapper)?;
    let foreign = world.base.join("unbound-policy.json");
    // Neither a repository .env nor a check's own process environment is
    // the daemon's policy authority, even when it points at a valid file.
    world.write_owned(
        ".env",
        format!(
            "DEVCOORDINATOR2_REMOTE_TEST_CAPACITY_FILE={}\n",
            foreign.display()
        ),
    )?;
    let mut config = format!(
        r#"
schema=2
[test.build]
timeout_seconds=120
[[test.build.check]]
name="compile"
tier="release"
phase="build"
resources=[{{kind="port",id="31247",access="exclusive"}}]
command={command}
[test.remote]
timeout_seconds=120
env={{ROLE="collect",DEVCOORDINATOR2_REMOTE_TEST_CAPACITY_FILE="{}"}}
"#,
        foreign.display()
    );
    for name in ["collect", "browser", "conflict", "other-collect"] {
        config.push_str(&format!(
            r#"
[[test.remote.check]]
name="{name}"
tier="release"
command=["/bin/sh","dispatch.sh"]
"#
        ));
        if name == "conflict" {
            config.push_str("resources=[{kind=\"port\",id=\"31247\",access=\"exclusive\"}]\n");
        }
    }
    world.write_config(&config)?;
    world.git(&["add", "."])?;
    world.git(&["commit", "-qm", "approved dispatch fixture"])?;
    let other = world.base.join("remote");
    fs::create_dir(&other).map_err(|error| error.to_string())?;
    chown_path(&other, world.harness.caller_uid, world.harness.caller_gid)?;
    world.git(&[
        "worktree",
        "add",
        "--detach",
        other.to_str().ok_or("invalid path")?,
        "HEAD",
    ])?;
    data(&world.call("repository.register", json!({"path":other}))?)?;
    let mut approved = Vec::new();
    for (name, host, role) in [
        ("collect", 1, "collect"),
        ("browser", 2, "execute"),
        ("conflict", 3, "collect"),
    ] {
        let params = json!({"path":other,"test":"remote","check":name});
        let preview = world.call("test.capacity.preview", params.clone())?;
        let binding = data(&preview)?;
        ensure!(
            binding["check"] == name
                && binding["uid"] == world.harness.caller_uid
                && binding == data(&world.call("test.capacity.preview", params)?)?,
            "preview must be stable and exact"
        );
        approved.push(json!({"binding":binding,"host":host,"role":role}));
    }
    ensure!(
        !other.join(".devcoordinator/test/current").exists(),
        "preview started a run"
    );
    write_private_json(&policy, &json!({"schema":1,"authorizations":approved}))?;
    let conflict = world.call(
        "test.start",
        json!({"path":other,"test":"remote","timed_checks":["browser"]}),
    )?;
    ensure!(
        error_code(&conflict) == Some("params_invalid")
            && !other.join(".devcoordinator/test/current").exists(),
        "a remote route accepted a local CPU reservation"
    );
    data(&world.call("test.start", json!({"path":world.repo,"test":"build"}))?)?;
    let mut build = await_database_case(&listener)?;
    let started = world.call("test.start", json!({"path":other,"test":"remote"}))?;
    let started = data(&started)?;
    let status = wait_until(
        world,
        &other,
        |status| {
            ["collect", "browser"]
                .iter()
                .all(|name| check(status, name).is_some_and(|row| row["status"] == "passed"))
                && check(status, "other-collect")
                    .is_some_and(|row| row["execution"]["waiting"] == 1)
                && check(status, "conflict").is_some_and(|row| row["resource_waiting"] == true)
        },
        "approved work did not finish under local saturation",
    )?;
    for (name, role) in [("collect", "collect"), ("browser", "execute")] {
        let admission = &check(&status, name).ok_or("missing approved check")?["admission"];
        ensure!(
            admission["location"] == "remote" && admission["role"] == role,
            "approved location missing"
        );
    }
    let local = check(&status, "other-collect").ok_or("missing ordinary check")?;
    ensure!(
        local["admission"]["location"] == "local"
            && local["admission"]["reason"] == "local_capacity"
            && local["admission"]["queue_position"]
                .as_u64()
                .is_some_and(|n| n > 0)
            && local["execution"]["started_at_epoch_ms"].is_null(),
        "unapproved identical command escaped local capacity"
    );
    ensure!(
        check(&status, "conflict").ok_or("missing conflicted check")?["admission"]["reason"]
            == "resource_conflict",
        "authorization bypassed a resource conflict"
    );
    // Withdraw the authorization while its resource is held. A stale
    // decision cannot be reused when the resource finally becomes available.
    write_private_json(&policy, &json!({"schema":1,"authorizations":[]}))?;
    build.write_all(b"1").map_err(|e| e.to_string())?;
    let built = world.wait_status(&["passed"], Duration::from_secs(30))?;
    let complete = world.wait_status_for(
        &other,
        Some(test_run_id(started)?),
        &["passed"],
        Duration::from_secs(30),
    )?;
    ensure!(
        check(&complete, "conflict").ok_or("missing terminal check")?["admission"]["location"]
            == "local",
        "a deleted approval survived resource wait"
    );
    ensure!(
        check(&complete, "collect").ok_or("missing terminal collection")?["admission"]["location"]
            == "remote",
        "terminal evidence lost the actual resource location"
    );
    // The same reviewed inputs can be used on another launch. Hold an
    // administrator ceiling over the one local slot, edit an entrypoint
    // while the request waits, then restore Auto. The old review must not
    // accelerate changed work, nor turn it into passing release proof.
    write_private_json(&policy, &json!({"schema":1,"authorizations":approved}))?;
    data(&world.call("test.capacity.set", json!({"cap":1}))?)?;
    let build_start = world.start_fresh(
        json!({"path":world.repo,"test":"build"}),
        Some(test_run_id(&built)?),
    )?;
    let mut build = await_database_case(&listener)?;
    let second = world.start_fresh(
        json!({"path":other,"test":"remote"}),
        Some(test_run_id(started)?),
    )?;
    let capped = wait_until(
        world,
        &other,
        |status| {
            ["collect", "browser"].iter().all(|name| {
                check(status, name).is_some_and(|row| {
                    row["admission"]["location"] == "remote"
                        && row["admission"]["reason"] == "administrator_cap"
                        && row["execution"]["waiting"] == 1
                })
            })
        },
        "remote work bypassed the hard cap or lost its approved binding",
    )?;
    ensure!(
        capped["capacity"]["active"] == 1,
        "administrator cap was exceeded"
    );
    fs::write(
        other.join("dispatch.sh"),
        "test -n \"$DEVCOORDINATOR_RUN_ID\"\n",
    )
    .map_err(|error| error.to_string())?;
    data(&world.call("test.capacity.set", json!({"cap":null}))?)?;
    wait_until(
        world,
        &other,
        |status| {
            ["collect", "browser"].iter().all(|name| {
                check(status, name).is_some_and(|row| {
                    row["admission"]["location"] == "local"
                        && row["admission"]["reason"] == "local_capacity"
                        && row["execution"]["waiting"] == 1
                })
            })
        },
        "edited wrappers retained an approval or escaped the saturated build budget",
    )?;
    build.write_all(b"1").map_err(|e| e.to_string())?;
    world.wait_run_status(&build_start, &["passed"], Duration::from_secs(30))?;
    let changed = world.wait_status_for(
        &other,
        Some(test_run_id(&second)?),
        &["failed"],
        Duration::from_secs(30),
    )?;
    // Eligibility describes the requested scope. The result and the source
    // diagnostic disqualify an otherwise complete release selection.
    ensure!(
        changed["status"] == "failed"
            && changed["source_changed"] == true
            && changed["failure_index"][0]["error_category"] == "source_changed"
            && ["collect", "browser", "conflict", "other-collect"]
                .iter()
                .all(|name| {
                    check(&changed, name).is_some_and(|row| row["admission"]["location"] == "local")
                }),
        "edited wrappers received an extra slot or supplied passing proof"
    );

    fs::write(other.join("dispatch.sh"), wrapper).map_err(|error| error.to_string())?;
    let reviewed = json!({"schema":1,"authorizations":approved});
    write_private_json(&foreign, &reviewed)?;
    let ordinary = |world: &World, previous: &Value| -> Result<Value, String> {
        let next = world.start_fresh(
            json!({"path":other,"test":"remote"}),
            Some(test_run_id(previous)?),
        )?;
        let terminal = world.wait_status_for(
            &other,
            Some(test_run_id(&next)?),
            &["passed"],
            Duration::from_secs(30),
        )?;
        ensure!(
            ["collect", "browser", "conflict", "other-collect"]
                .iter()
                .all(|name| {
                    check(&terminal, name)
                        .is_some_and(|row| row["admission"]["location"] == "local")
                }),
            "an untrusted or unbound policy granted remote admission"
        );
        Ok(next)
    };
    // Verify that these are exact matches again before checking policy
    // ownership, ambiguous declarations, and the explicit opt-in.
    let restored = world.call(
        "test.capacity.preview",
        json!({"path":other,"test":"remote","check":"collect"}),
    )?;
    ensure!(
        data(&restored)? == &approved[0]["binding"],
        "restored wrapper binding changed"
    );
    fs::set_permissions(&policy, fs::Permissions::from_mode(0o640))
        .map_err(|error| error.to_string())?;
    let loose = ordinary(world, &second)?;
    let mut invalid = reviewed.clone();
    invalid["authorizations"]
        .as_array_mut()
        .ok_or("invalid fixture")?
        .push(approved[0].clone());
    write_private_json(&policy, &invalid)?;
    let duplicate = ordinary(world, &loose)?;
    world.stop_daemon(false)?;
    fs::remove_file(&policy).map_err(|error| error.to_string())?;
    world.start_daemon(None, None, None)?;
    write_private_json(&policy, &reviewed)?;
    ordinary(world, &duplicate)?;
    Ok(())
}
