//! Real, marker-bound legacy recovery. No installed daemon, historical unit
//! body, invented lifecycle row, secret, persistent volume or mocked response.
use super::*;
use rustix::fs::{self as unix, AtFlags, Mode, OFlags, StatxFlags};

#[path = "legacy/persistent.rs"]
mod persistent;
#[path = "legacy/trace.rs"]
mod trace;

const CONFIG: &str = r#"schema=2
[deployment.web]
source="worktree"
components=["worker"]
[deployment.web.component.worker]
type="compose"
files=["compose.yml"]
services=["worker"]
build=true
timeout_seconds=30
"#;

fn pin(path: &Path) -> Result<Value, String> {
    // O_PATH observes the link itself and never opens detached payload bytes.
    let fd = File::from(
        unix::open(
            path,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| e.to_string())?,
    );
    let st = fd.metadata().map_err(|e| e.to_string())?;
    let sx = unix::statx(
        &fd,
        "",
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )
    .map_err(|e| e.to_string())?;
    ensure!(
        sx.stx_mask & StatxFlags::BTIME.bits() != 0,
        "fixture filesystem lacks birth times"
    );
    let target = if st.is_symlink() {
        Some(fs::read_link(path).map_err(|e| e.to_string())?)
    } else {
        None
    };
    Ok(
        json!({"path":path,"uid":st.uid(),"gid":st.gid(),"mode":st.mode(),
        "device":st.dev(),"inode":st.ino(),"birth_seconds":sx.stx_btime.tv_sec,
        "birth_nanoseconds":sx.stx_btime.tv_nsec,"target":target}),
    )
}

fn check_pin(expected: &Value, path: &Path) -> Result<(), String> {
    let mut actual = pin(path)?;
    actual["path"] = expected["path"].clone();
    ensure!(
        actual == *expected,
        "fixture identity changed: {}",
        path.display()
    );
    Ok(())
}

fn daemon_pid(world: &World) -> Result<u32, String> {
    let pid = command_stdout(
        "systemctl",
        &["show", "-P", "MainPID", &world.sandbox_unit_name()],
    )?
    .parse::<u32>()
    .map_err(|e| e.to_string())?;
    ensure!(
        pid > 1
            && identity(Path::new(&format!("/proc/{pid}/exe")))?
                == identity(&world.harness.daemon)?,
        "not the isolated candidate daemon"
    );
    ensure!(
        fs::read(world.base.join(OWNERSHIP_MARKER)).is_ok_and(|b| b == b"schema=1\n"),
        "fixture marker changed"
    );
    Ok(pid)
}

// The current daemon creates a genuinely failed first apply. The harness then
// executes the old removal's real disable/unlink and rename operations. This
// reconstructs that legacy disk boundary; it does not claim to run the old
// daemon or possess its deleted unit body. Only this fixture's journal is read.
fn detach(world: &World, rt: &Runtime) -> Result<(String, String, String), String> {
    rt.check_mount()?;
    let recipe = format!(
        "[Unit]\nDescription=DevCoordinator deployment storage\nRequiresMountsFor={}\n[Mount]\nWhat={}\nWhere={}\nType=none\nOptions=bind,nosuid\n[Install]\nWantedBy=local-fs.target\n",
        rt.backing.display(),
        rt.backing.display(),
        rt.native.display()
    );
    run_status("systemctl", &["disable", "--now", &rt.unit])?;
    ensure!(
        !rt.mounted()? && rt.links().iter().all(|p| absent(p)),
        "fixture mount still active"
    );
    ensure!(
        rt.fragment.canonicalize().is_ok_and(|p| p == rt.fragment)
            && fs::symlink_metadata(&rt.fragment).is_ok_and(|s| s.is_file() && s.uid() == 0),
        "fixture fragment identity changed"
    );
    // Do not read or retain an original unit body; use the verified recipe above.
    fs::remove_file(&rt.fragment).map_err(|e| e.to_string())?;
    File::open(rt.fragment.parent().unwrap())
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    run_status("systemctl", &["daemon-reload"])?;
    ensure!(
        command_stdout("systemctl", &["show", "-P", "LoadState", &rt.unit])? == "not-found",
        "removed fixture mount unit is still loaded"
    );
    run_status("journalctl", &["--sync"])?;
    let journal = Command::new("journalctl")
        .args([
            "--boot",
            "--unit",
            &rt.unit,
            "--output=json",
            "--no-pager",
            "--lines=128",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    ensure!(
        journal.status.success()
            && !journal.stdout.is_empty()
            && journal.stdout.len() <= 512 * 1024,
        "real removed-unit journal evidence is unavailable or oversized"
    );
    ensure!(
        std::str::from_utf8(&journal.stdout)
            .map_err(|e| e.to_string())?
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).is_ok()),
        "removed-unit journal evidence is not JSON"
    );
    let native = pin(&rt.native)?;
    let backing = pin(&rt.backing)?;
    let exdev = rename_exdev(world, rt)?;
    check_pin(&native, &rt.native)?;
    check_pin(&backing, &rt.backing)?;
    Ok((
        sha256_hex(recipe.as_bytes()),
        sha256_hex(&journal.stdout),
        exdev,
    ))
}

fn rename_exdev(world: &World, rt: &Runtime) -> Result<String, String> {
    let pid = daemon_pid(world)?;
    let namespace = File::open(format!("/proc/{pid}/ns/mnt")).map_err(|e| e.to_string())?;
    let from =
        CString::new(rt.backing.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let to = CString::new(rt.native.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    // Only the child joins this exact marker-owned daemon's namespace. Between
    // fork and _exit it uses only async-signal-safe syscalls and prebuilt data.
    let child = unsafe { libc::fork() };
    ensure!(child >= 0, "cannot fork real EXDEV probe");
    if child == 0 {
        unsafe {
            if libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNS) != 0 {
                libc::_exit(250);
            }
            let result = libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_EXCHANGE,
            );
            let errno = if result == -1 {
                *libc::__errno_location()
            } else {
                0
            };
            libc::_exit(errno);
        }
    }
    let mut status = 0;
    loop {
        let waited = unsafe { libc::waitpid(child, &mut status, 0) };
        if waited == child {
            break;
        }
        ensure!(
            waited == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted,
            "cannot reap real EXDEV probe"
        );
    }
    ensure!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == libc::EXDEV,
        "legacy rename did not produce real EXDEV (wait status {status})"
    );
    Ok(sha256_hex(
        serde_json::to_string(&json!({"syscall":"renameat2",
        "flags":libc::RENAME_EXCHANGE,"errno":libc::WEXITSTATUS(status),
        "from":rt.backing,"to":rt.native}))
        .map_err(|e| e.to_string())?
        .as_bytes(),
    ))
}

fn write_review(directory: &Path, id: &str, request: &Value) -> Result<String, String> {
    // Each negative case installs a new immutable request, never edits bytes
    // through an existing inode. These paths belong only to the new test world.
    for suffix in ["json", "sha256"] {
        let path = directory.join(format!("{id}.{suffix}"));
        if !absent(&path) {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
    }
    let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let digest = sha256_hex(&bytes);
    for (suffix, body) in [
        ("json", bytes),
        ("sha256", format!("{digest}\n").into_bytes()),
    ] {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join(format!("{id}.{suffix}")))
            .map_err(|e| e.to_string())?;
        file.write_all(&body)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
    }
    File::open(directory)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(digest)
}

fn source_head(world: &World) -> Result<String, String> {
    command_stdout_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &world.repo,
        "/usr/bin/git",
        &["rev-parse", "HEAD"],
        &world.base,
    )
}

fn check_source(world: &World, expected: &Value, commit: &str) -> Result<(), String> {
    check_pin(expected, &world.repo)?;
    ensure!(source_head(world)? == commit, "source HEAD changed");
    ensure!(
        command_stdout_as(
            world.harness.caller_uid,
            world.harness.caller_gid,
            &world.repo,
            "/usr/bin/git",
            &["status", "--porcelain", "--untracked-files=normal"],
            &world.base,
        )?
        .is_empty(),
        "source worktree is no longer clean"
    );
    Ok(())
}

fn cleared_deployment(world: &World, id: &str) -> Result<(), String> {
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    let no_source_origins = database
        .read(|c| {
            c.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM generation_source_origins WHERE deployment_id=$1)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(Into::into)
        })
        .map_err(|e| e.to_string())?;
    ensure!(
        store.get(id).map_err(|e| e.message)?.is_none()
            && store.components(id).map_err(|e| e.message)?.is_empty()
            && store.generations(id).map_err(|e| e.message)?.is_empty()
            && no_source_origins,
        "removal did not clear the exact deployment rows and source origins"
    );
    drop(store);
    database.close().map_err(|e| e.to_string())
}

fn unchanged(world: &World, rt: &Runtime, reviewed: &Value) -> Result<(), String> {
    for (key, path) in [
        ("native", &rt.native),
        ("backing", &rt.backing),
        ("shortcut", &rt.lookup),
    ] {
        check_pin(&reviewed[key], path)?;
    }
    ensure!(
        !rt.mounted()? && absent(&rt.fragment) && rt.links().iter().all(|p| absent(p)),
        "refused legacy removal changed the mount lifecycle"
    );
    let source_pin = reviewed["parents"]
        .as_array()
        .and_then(|pins| pins.iter().find(|p| p["path"] == json!(world.repo)))
        .ok_or("review lacks the source worktree pin")?;
    check_source(
        world,
        source_pin,
        reviewed["evidence"]["failed_generation_commit"]
            .as_str()
            .ok_or("review lacks the failed generation commit")?,
    )?;
    Ok(())
}

fn refuse(
    world: &World,
    rt: &Runtime,
    reviewed: &Value,
    params: Value,
    label: &str,
) -> Result<(), String> {
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    let id = reviewed["deployment_id"]
        .as_str()
        .ok_or("missing deployment id")?;
    let generations = store.generations(id).map_err(|e| e.message)?;
    let response = world.call("deployment.remove", params)?;
    ensure!(
        error_code(&response) == Some("configuration_conflict"),
        "{label}: expected configuration_conflict, got {:?}",
        error_code(&response)
    );
    ensure!(
        store.generations(id).map_err(|e| e.message)? == generations,
        "{label}: refused removal changed the failed generation"
    );
    drop(store);
    database.close().map_err(|e| e.to_string())?;
    unchanged(world, rt, reviewed).map_err(|error| format!("{label}: {error}"))
}

fn check_live_canary(unit: &str, expected_pid: u32, checkpoint: &str) -> Result<(), String> {
    let state = command_stdout(
        "systemctl",
        &[
            "show",
            "--no-pager",
            "--property=LoadState,ActiveState,SubState,MainPID,NRestarts,Result,ExecMainCode,ExecMainStatus",
            unit,
        ],
    )
    .map_err(|error| {
        format!("{checkpoint}: cannot inspect canary {unit} (expected PID {expected_pid}): {error}")
    })?;
    let property = |name: &str| {
        state
            .lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(key, value)| (key == name).then_some(value))
    };
    let actual_pid = property("MainPID").and_then(|value| value.parse::<u32>().ok());
    ensure!(
        expected_pid > 1
            && actual_pid == Some(expected_pid)
            && property("LoadState") == Some("loaded")
            && property("ActiveState") == Some("active")
            && property("SubState") == Some("running"),
        "{checkpoint}: legacy recovery interrupted the separate live canary {unit}; expected active/running PID {expected_pid}, observed {state:?}"
    );
    Ok(())
}

/// Exercise the historical failure after a successful private process has
/// served a real generation. All deployments and mounts are fixture-owned.
pub(super) fn process_retirement(world: &mut World, with_data: bool) -> Result<(), String> {
    const DATA: &str = "var/private/retained.db";
    start_cross_mount(world)?;
    let projects = world.state.join("projects");
    let project = projects.join(SLUG);
    fs::create_dir(&project).map_err(|e| e.to_string())?;
    fs::set_permissions(&projects, fs::Permissions::from_mode(0o751)).map_err(|e| e.to_string())?;
    chown_path(&project, world.harness.caller_uid, world.harness.caller_gid)?;
    let mounts = check_storage_mounts(world)?;
    let command = command_json(&fixture_command(world, &["sleep", "3600"]))?;
    let persistent = if with_data {
        world.write_owned(".gitignore", format!("/{DATA}\n/var/cache/\n"))?;
        format!("persistent_paths=[\"{DATA}\"]")
    } else {
        String::new()
    };
    world.write_config(&format!(
        r#"schema=2
[deployment.web]
source="worktree"
components=["owner"]
[deployment.web.component.owner]
type="process"
command={command}
{persistent}
[deployment.middle]
source="worktree"
components=["owner"]
[deployment.middle.component.owner]
type="process"
command={command}
{persistent}
[deployment.next]
source="worktree"
components=["owner"]
[deployment.next.component.owner]
type="process"
command={command}
{persistent}
"#
    ))?;
    world.git(&["add", "."])?;
    world.git(&["commit", "-qm", "isolated process handover"])?;
    let commit = source_head(world)?;
    let next = world.base.join("successor-source");
    fs::create_dir(&next).map_err(|e| e.to_string())?;
    chown_path(&next, world.harness.caller_uid, world.harness.caller_gid)?;
    world.git(&[
        "worktree",
        "add",
        "--detach",
        next.to_str().ok_or("invalid worktree")?,
        "HEAD",
    ])?;
    let middle = world.base.join("intermediate-source");
    let mut retained = Vec::new();
    let intermediate = if with_data {
        fs::create_dir(&middle).map_err(|e| e.to_string())?;
        chown_path(&middle, world.harness.caller_uid, world.harness.caller_gid)?;
        world.git(&[
            "worktree",
            "add",
            "--detach",
            middle.to_str().ok_or("invalid intermediate path")?,
            "HEAD",
        ])?;
        for (root, contents) in [
            (&world.repo, "predecessor state"),
            (&middle, "intermediate state"),
            (&next, "successor state"),
        ] {
            let path = persistent::seed(world, root, DATA, contents)?;
            retained.push((pin(&path)?, path, contents));
        }
        let registered = world.call("repository.register", json!({"path":middle}))?;
        let wid = data(&registered)?["worktree_id"]
            .as_str()
            .ok_or("missing intermediate checkout")?;
        Some(DeploymentStore::deployment_id(wid, "middle", "worktree"))
    } else {
        None
    };
    let old = data(&world.call("repository.register", json!({"path":world.repo}))?)?.clone();
    let new = data(&world.call("repository.register", json!({"path":next}))?)?.clone();
    let configured = data(&world.call("project.configure", json!({"expected_revision":0,
        "name":"Handover fixture","slug":SLUG,"roots":[{"kind":"source","label":"Primary","path":project}],
        "repositories":[{"name":"Fixture","repository_id":old["repository_id"],
            "physical_repository_ids":[old["repository_id"]]}]}))?)?.clone();
    let project_id = configured.get("project").unwrap_or(&configured)["project_id"]
        .as_str()
        .ok_or("missing fixture project")?;
    let id = DeploymentStore::deployment_id(
        old["worktree_id"].as_str().ok_or("missing old worktree")?,
        "web",
        "worktree",
    );
    let successor = DeploymentStore::deployment_id(
        new["worktree_id"].as_str().ok_or("missing successor")?,
        "next",
        "worktree",
    );
    world.project_runtime = Some(Runtime::new(world, &id)?);
    world.successor_runtime = Some(Runtime::named(world, &successor, "next")?);
    if let Some(owner) = &intermediate {
        world.intermediate_runtime = Some(Runtime::named(world, owner, "middle")?);
    }
    let rt = world.project_runtime.as_ref().unwrap();
    let next_rt = world.successor_runtime.as_ref().unwrap();
    let mut deployments = vec![(&world.repo, "web@worktree")];
    if with_data {
        deployments.push((&middle, "middle@worktree"));
    }
    deployments.push((&next, "next@worktree"));
    for (path, name) in deployments {
        let response = world.call("deployment.apply", json!({"path":path,"name":name}))?;
        ensure!(
            data(&response)?["state"] == "running",
            "private process did not start"
        );
    }
    let next_identity = next_rt.check_mount()?;
    let request = json!({"deployment_id":id,"delete_data":false,"retire_superseded":{
        "expected_generation":1,"successor_deployment_id":successor,"successor_generation":1}});
    ensure!(
        error_code(&world.call("deployment.remove", request.clone())?)
            == Some("configuration_conflict"),
        "guarded retirement stopped a live predecessor"
    );
    rt.check_mount()?;
    let stopped = data(&world.call("deployment.stop", json!({"deployment_id":id}))?)?.clone();
    let serving =
        data(&world.call("deployment.status", json!({"deployment_id":successor}))?)?.clone();
    ensure!(
        stopped["state"] == "stopped" && serving["state"] == "running",
        "fixture handover did not stop the old owner and retain a serving successor"
    );
    let mut transitions = Vec::new();
    let mut previous_status = stopped;
    if let Some(owner) = &intermediate {
        let handoff = world.call("deployment.status", json!({"deployment_id":owner}))?;
        ensure!(
            data(&handoff)?["state"] == "running",
            "missing live intermediate owner"
        );
        transitions.push((
            owner,
            sha256_hex(
                &serde_json::to_vec(&(previous_status, data(&handoff)?))
                    .map_err(|e| e.to_string())?,
            ),
        ));
        previous_status =
            data(&world.call("deployment.stop", json!({"deployment_id":owner}))?)?.clone();
        ensure!(
            previous_status["state"] == "stopped",
            "intermediate owner did not stop"
        );
    }
    transitions.push((
        &successor,
        sha256_hex(&serde_json::to_vec(&(previous_status, serving)).map_err(|e| e.to_string())?),
    ));
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    let mut successors = Vec::new();
    for (owner, transition) in transitions {
        let mut hop = json!({"deployment_id":owner,"generation":1,"commit":commit,"transition_sha256":transition});
        if with_data {
            let saved = store
                .get(owner)
                .map_err(|e| e.message)?
                .ok_or("missing handover owner")?;
            hop["deployment_spec_sha256"] = json!(sha256_hex(saved.spec_json.as_bytes()));
        }
        successors.push(hop);
    }
    let row = store
        .get(&id)
        .map_err(|e| e.message)?
        .ok_or("missing old owner")?;
    let previous = store
        .generation(&id, 1)
        .map_err(|e| e.message)?
        .ok_or("missing old generation")?;
    let next_unit = store.components(&successor).map_err(|e| e.message)?[0]
        .binding_identity
        .clone()
        .ok_or("missing successor binding")?;
    let next_pid = command_stdout("systemctl", &["show", "-P", "MainPID", &next_unit])?
        .parse::<u32>()
        .map_err(|e| e.to_string())?;
    ensure!(next_pid > 1, "successor has no serving process");
    drop(store);
    database.close().map_err(|e| e.to_string())?;
    if with_data {
        ensure!(
            error_code(&world.call("deployment.remove", request.clone())?)
                == Some("configuration_conflict"),
            "retirement without a detached-data review was accepted"
        );
        rt.check_mount()?;
    }
    let (unit_sha, lifecycle_sha, exdev_sha) = detach(world, rt)?;
    let payload = rt.backing.join("retained-package");
    fs::write(&payload, b"retained package and activation history").map_err(|e| e.to_string())?;
    let payload_pin = pin(&payload)?;
    let review_dir = world.state.join("deployments/.legacy-removal");
    fs::create_dir(&review_dir).map_err(|e| e.to_string())?;
    fs::set_permissions(&review_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let mut parents = BTreeSet::new();
    for path in [&rt.native, &rt.backing, &rt.lookup] {
        parents.extend(path.ancestors().skip(1).map(Path::to_path_buf));
    }
    parents.extend(world.repo.ancestors().map(Path::to_path_buf));
    if with_data {
        parents.extend(retained[0].1.ancestors().skip(1).map(Path::to_path_buf));
    }
    let mut reviewed = json!({"version":2,"deployment_id":id,"project_id":project_id,
        "repository_id":row.repository_id,"worktree_id":row.worktree_id,"name":"web","component":"owner",
        "source_revision":devcoordinator2_control::SOURCE_COMMIT,
        "deployment_spec_sha256":sha256_hex(row.spec_json.as_bytes()),
        "handover":{"predecessor_generation":1,"successors":successors},
        "evidence":{"failed_source_revision":devcoordinator2_control::SOURCE_COMMIT,
            "failed_generation_commit":previous.commit_hash,"failed_generation_fingerprint":previous.fingerprint,
            "mount_unit":rt.unit,"mount_unit_sha256":unit_sha,"removed_unit_lifecycle_sha256":lifecycle_sha,"exdev_sha256":exdev_sha},
        "parents":parents.iter().map(|p| pin(p)).collect::<Result<Vec<_>, _>>()?,
        "native":pin(&rt.native)?,"backing":pin(&rt.backing)?,"shortcut":pin(&rt.lookup)?});
    refuse(world, rt, &reviewed, request.clone(), "missing review")?;
    if with_data {
        persistent::review(
            world,
            rt,
            &review_dir,
            &request,
            &mut reviewed,
            &retained[0].1,
        )?;
    }
    let mut incorrect = reviewed.clone();
    incorrect["handover"]["successors"][0]["commit"] = json!("f".repeat(40));
    write_review(&review_dir, &id, &incorrect)?;
    refuse(
        world,
        rt,
        &reviewed,
        request.clone(),
        "mismatched successor",
    )?;
    let digest = write_review(&review_dir, &id, &reviewed)?;
    refuse(
        world,
        rt,
        &reviewed,
        json!({"deployment_id":id,"delete_data":false}),
        "ordinary unguarded removal",
    )?;
    let mut changed = request.clone();
    changed["retire_superseded"]["expected_generation"] = json!(2);
    refuse(world, rt, &reviewed, changed, "changed owner generation")?;
    let mut deleting = request.clone();
    deleting["delete_data"] = json!(true);
    refuse(world, rt, &reviewed, deleting, "delete-data request")?;
    let response = world.call("deployment.remove", request.clone())?;
    let removed = data(&response)?;
    ensure!(
        removed["removed"] == true && removed["data_deleted"] == false,
        "verified predecessor was not retired with data retained"
    );
    cleared_deployment(world, &id)?;
    let saved = rt
        .backing
        .with_file_name(format!(".dc2-preserved-{id}-{digest}"));
    let link = rt
        .lookup
        .with_file_name(format!(".dc2-quarantined-{id}-{digest}"));
    check_pin(&reviewed["backing"], &saved)?;
    check_pin(&reviewed["shortcut"], &link)?;
    check_pin(&payload_pin, &saved.join("retained-package"))?;
    ensure!(
        absent(&rt.native)
            && absent(&rt.backing)
            && absent(&rt.lookup)
            && fs::read(saved.join("retained-package"))
                .is_ok_and(|bytes| bytes == b"retained package and activation history"),
        "retirement lost retained data or left an active lookup"
    );
    let replay = world.call("deployment.remove", request)?;
    ensure!(
        data(&replay)?["removed"] == false,
        "retirement replay was not idempotent"
    );
    check_live_canary(&next_unit, next_pid, "after process retirement and replay")?;
    if with_data {
        persistent::remove_sibling_cache(world, &row.repository_id)?;
        persistent::check_protection(world, project_id, &row.worktree_id, &id, &digest, DATA)?;
    }
    for (expected, path, contents) in &retained {
        check_pin(expected, path)?;
        ensure!(
            fs::read(path).is_ok_and(|bytes| bytes == contents.as_bytes()),
            "retirement changed declared checkout data"
        );
    }
    ensure!(
        next_rt.check_mount()? == next_identity && check_storage_mounts(world)? == mounts,
        "retirement changed the serving runtime or unrelated mounts"
    );
    data(&world.call(
        "deployment.remove",
        json!({"deployment_id":successor,"delete_data":false}),
    )?)?;
    next_rt.check_absent()?;
    if let Some(owner) = &intermediate {
        data(&world.call(
            "deployment.remove",
            json!({"deployment_id":owner,"delete_data":false}),
        )?)?;
        world
            .intermediate_runtime
            .as_ref()
            .unwrap()
            .check_absent()?;
    }
    Ok(())
}

pub(super) fn first_apply_preservation(world: &mut World) -> Result<(), String> {
    let mut stage = "fixture setup";
    first_apply_preservation_at_stage(world, &mut stage)
        .map_err(|error| format!("legacy first-apply preservation [{stage}]: {error}"))
}

fn first_apply_preservation_at_stage(
    world: &mut World,
    stage: &mut &'static str,
) -> Result<(), String> {
    start_cross_mount(world)?;
    let projects = world.state.join("projects");
    let project = projects.join(SLUG);
    fs::create_dir(&project).map_err(|e| e.to_string())?;
    fs::set_permissions(&projects, fs::Permissions::from_mode(0o751)).map_err(|e| e.to_string())?;
    chown_path(&project, world.harness.caller_uid, world.harness.caller_gid)?;
    let mounts = check_storage_mounts(world)?;
    // Startup recovery owns every <unit_prefix>-*.service. An unrelated
    // canary must stay outside that prefix, but inside the reserved acceptance
    // namespace, like the separate builder fixture. Retain its exact cleanup
    // allowlist entry before starting it, including on an assertion failure.
    let fixture_id = world
        .unit_prefix
        .strip_prefix("devcoordinator2-rustint-")
        .and_then(|value| value.strip_suffix("-test"))
        .ok_or("unexpected legacy canary fixture namespace")?;
    let canary_unit = format!("devcoordinator2-rustint-legacy-canary-{fixture_id}.service");
    ensure!(
        fs::read(world.base.join(OWNERSHIP_MARKER)).is_ok_and(|b| b == b"schema=1\n")
            && !canary_unit.starts_with(&format!("{}-", world.unit_prefix))
            && !canary_unit.starts_with(&format!(
                "{}-deploy",
                world.unit_prefix.replace("-test", "")
            )),
        "legacy canary is not an unrelated marker-owned fixture: {canary_unit}"
    );
    world.cleanup_fixture_units.push(canary_unit.clone());
    let uid = world.harness.caller_uid.to_string();
    let gid = world.harness.caller_gid.to_string();
    run_status(
        "systemd-run",
        &[
            "--quiet",
            "--collect",
            "--property=Type=exec",
            "--unit",
            &canary_unit,
            "--uid",
            &uid,
            "--gid",
            &gid,
            "/usr/bin/sleep",
            "3600",
        ],
    )?;
    let canary_pid = wait_for_value("live guarded canary", Duration::from_secs(5), || {
        let pid = command_stdout("systemctl", &["show", "-P", "MainPID", &canary_unit])?
            .parse::<u32>()
            .map_err(|e| format!("invalid MainPID for canary {canary_unit}: {e}"))?;
        Ok((pid > 1).then_some(json!(pid)))
    })?
    .as_u64()
    .and_then(|pid| u32::try_from(pid).ok())
    .filter(|pid| *pid > 1)
    .ok_or("canary readiness did not return a valid numeric PID")?;
    check_live_canary(&canary_unit, canary_pid, "initial canary readiness")?;
    world.write_config(CONFIG)?;
    world.write_owned(
        "compose.yml",
        compose_fixture(
            "services:\n  worker:\n    build: .\n",
            world.harness.compose_subnet,
        ),
    )?;
    // A real, immediate builder failure: no image pull, store, volume or secret.
    world.write_owned(
        "Dockerfile",
        "FROM scratch\nRUN [\"/nonexistent-legacy-fixture-program\"]\n",
    )?;
    world.git(&["add", "."])?;
    world.git(&["commit", "-qm", "isolated legacy first apply"])?;
    let source_pin = pin(&world.repo)?;
    let commit = source_head(world)?;
    let registered = data(&world.call("repository.register", json!({"path":world.repo}))?)?.clone();
    let configured = data(&world.call("project.configure", json!({"expected_revision":0,
        "name":"Runtime fixture","slug":SLUG,"roots":[{"kind":"source","label":"Primary","path":project}],
        "repositories":[{"name":"Fixture","repository_id":registered["repository_id"],
            "physical_repository_ids":[registered["repository_id"]]}]}))?)?.clone();
    let project_id = configured.get("project").unwrap_or(&configured)["project_id"]
        .as_str()
        .ok_or("missing project")?;
    let id = DeploymentStore::deployment_id(
        registered["worktree_id"]
            .as_str()
            .ok_or("missing worktree")?,
        "web",
        "worktree",
    );
    world.project_runtime = Some(Runtime::new(world, &id)?);
    let target = json!({"path":world.repo,"name":"web@worktree"});
    *stage = "real failed first apply";
    ensure!(
        error_code(&world.call("deployment.apply", target.clone())?)
            == Some("deployment_apply_failed"),
        "legacy fixture did not fail its real first apply"
    );
    data(&world.call("deployment.stop", json!({"deployment_id":id}))?)?;
    *stage = "stopped first-apply preconditions";
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    let row = store
        .get(&id)
        .map_err(|e| e.message)?
        .ok_or("missing first-apply row")?;
    let components = store.components(&id).map_err(|e| e.message)?;
    let generations = store.generations(&id).map_err(|e| e.message)?;
    ensure!(
        generations.len() == 1,
        "expected exactly one retained failed generation, got {}",
        generations.len()
    );
    let failed_generation = &generations[0];
    let no_source_origins = database
        .read(|c| {
            c.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM generation_source_origins WHERE deployment_id=$1)",
                [&id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(Into::into)
        })
        .map_err(|e| e.to_string())?;
    ensure!(
        failed_generation.deployment_id == id
            && failed_generation.number == 1
            && failed_generation.state == "failed"
            && !failed_generation.dirty
            && failed_generation.path == world.repo
            && failed_generation.commit_hash.as_deref() == Some(commit.as_str())
            && commit.len() == 40
            && commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && failed_generation.fingerprint.len() == 24
            && failed_generation
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && no_source_origins,
        "retained generation is not the exact clean failed first attempt at current HEAD without source origins"
    );
    let expected_compose = devcoordinator2_control::docker::compose_project(&id, "worker");
    ensure!(
        row.state == "stopped"
            && row.source == "worktree"
            && !row.public
            && row.domain.is_none()
            && row.domain_override.is_none()
            && row.current_generation.is_none()
            && row.previous_generation.is_none()
            && components.len() == 1
            && components[0].state == "stopped"
            && components[0].desired_state == "stopped"
            && components[0].name == "worker"
            && components[0].kind == "compose"
            && components[0].generation == Some(1)
            && components[0].binding_kind.as_deref() == Some("compose")
            && components[0].binding_identity.as_deref() == Some(expected_compose.as_str())
            && components[0].restarts == 0,
        "fixture is not the supported stopped first-apply state"
    );
    drop(store);
    database.close().map_err(|e| e.to_string())?;
    check_source(world, &source_pin, &commit)?;
    *stage = "detached legacy mount evidence";
    let rt = world.project_runtime.as_ref().unwrap();
    let (unit_sha, lifecycle_sha, exdev_sha) = detach(world, rt)?;
    ensure!(
        fs::read_dir(&rt.native)
            .map_err(|e| e.to_string())?
            .next()
            .is_none(),
        "legacy native mountpoint is not empty"
    );
    let payload = rt.backing.join("preservation-canary");
    fs::write(&payload, b"owned test bytes must survive unchanged\n").map_err(|e| e.to_string())?;
    let payload_pin = pin(&payload)?;
    let canary = rt.backing.with_file_name("unrelated-canary");
    fs::create_dir(&canary).map_err(|e| e.to_string())?;
    fs::write(canary.join("marker"), b"unrelated fixture\n").map_err(|e| e.to_string())?;
    let canary_pin = pin(&canary)?;
    let review_dir = world.state.join("deployments/.legacy-removal");
    fs::create_dir(&review_dir).map_err(|e| e.to_string())?;
    fs::set_permissions(&review_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let mut parents = BTreeSet::new();
    for p in [&rt.native, &rt.backing, &rt.lookup] {
        parents.extend(p.ancestors().skip(1).map(Path::to_path_buf));
    }
    parents.extend(world.repo.ancestors().map(Path::to_path_buf));
    let reviewed = json!({"version":1,"deployment_id":id,"project_id":project_id,
        "repository_id":row.repository_id,"worktree_id":row.worktree_id,"name":"web","component":"worker",
        "source_revision":devcoordinator2_control::SOURCE_COMMIT,
        "deployment_spec_sha256":sha256_hex(row.spec_json.as_bytes()),
        "evidence":{"failed_source_revision":devcoordinator2_control::SOURCE_COMMIT,
            "failed_generation_commit":failed_generation.commit_hash.as_deref().ok_or("missing failed commit")?,
            "failed_generation_fingerprint":failed_generation.fingerprint,"mount_unit":rt.unit,
            "mount_unit_sha256":unit_sha,"removed_unit_lifecycle_sha256":lifecycle_sha,"exdev_sha256":exdev_sha},
        "parents":parents.iter().map(|p| pin(p)).collect::<Result<Vec<_>, _>>()?,
        "native":pin(&rt.native)?,"backing":pin(&rt.backing)?,"shortcut":pin(&rt.lookup)?});
    check_source(world, &source_pin, &commit)?;
    *stage = "operator request refusals";
    let exact = json!({"deployment_id":id,"delete_data":false});
    refuse(world, rt, &reviewed, exact.clone(), "no operator request")?;
    for (label, pointer, value) in [
        (
            "wrong deployment",
            "/deployment_id",
            json!("d0000000000000000"),
        ),
        ("wrong project", "/project_id", json!("p0000000000000000")),
        (
            "wrong repository",
            "/repository_id",
            json!("r0000000000000000"),
        ),
        ("wrong worktree", "/worktree_id", json!("w0000000000000000")),
        ("wrong component", "/component", json!("other")),
        ("wrong source", "/source_revision", json!("0".repeat(40))),
        (
            "changed failed generation commit",
            "/evidence/failed_generation_commit",
            json!(if commit == "0".repeat(40) {
                "1".repeat(40)
            } else {
                "0".repeat(40)
            }),
        ),
        (
            "changed failed generation fingerprint",
            "/evidence/failed_generation_fingerprint",
            json!(if failed_generation.fingerprint == "0".repeat(24) {
                "1".repeat(24)
            } else {
                "0".repeat(24)
            }),
        ),
        (
            "non-lowercase failed commit",
            "/evidence/failed_generation_commit",
            json!("A".repeat(40)),
        ),
        (
            "wrong failed fingerprint length",
            "/evidence/failed_generation_fingerprint",
            json!("0".repeat(64)),
        ),
        (
            "non-lowercase failed fingerprint",
            "/evidence/failed_generation_fingerprint",
            json!("A".repeat(24)),
        ),
        ("wrong inode", "/backing/inode", json!(0)),
        (
            "wrong derived recipe",
            "/evidence/mount_unit_sha256",
            json!("0".repeat(64)),
        ),
    ] {
        let mut wrong = reviewed.clone();
        *wrong
            .pointer_mut(pointer)
            .ok_or("invalid request test pointer")? = value;
        write_review(&review_dir, &id, &wrong)?;
        refuse(world, rt, &reviewed, exact.clone(), label)?;
    }
    for field in ["failed_generation_commit", "failed_generation_fingerprint"] {
        let mut missing = reviewed.clone();
        missing["evidence"]
            .as_object_mut()
            .ok_or("missing evidence object")?
            .remove(field);
        write_review(&review_dir, &id, &missing)?;
        refuse(
            world,
            rt,
            &reviewed,
            exact.clone(),
            &format!("missing {field}"),
        )?;
    }
    let mut unknown = reviewed.clone();
    unknown["adopt"] = json!(true);
    write_review(&review_dir, &id, &unknown)?;
    refuse(world, rt, &reviewed, exact.clone(), "unknown request field")?;
    let digest = write_review(&review_dir, &id, &reviewed)?;
    let sidecar = review_dir.join(format!("{id}.sha256"));
    fs::remove_file(&sidecar).map_err(|e| e.to_string())?;
    let mut bad_digest = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&sidecar)
        .map_err(|e| e.to_string())?;
    bad_digest
        .write_all(format!("{}\n", "0".repeat(64)).as_bytes())
        .and_then(|_| bad_digest.sync_all())
        .map_err(|e| e.to_string())?;
    drop(bad_digest);
    refuse(world, rt, &reviewed, exact.clone(), "wrong sidecar digest")?;
    ensure!(
        write_review(&review_dir, &id, &reviewed)? == digest,
        "review bytes are not deterministic"
    );
    refuse(
        world,
        rt,
        &reviewed,
        json!({"path":world.repo,"name":"web@worktree","delete_data":false}),
        "non-exact selector",
    )?;
    refuse(
        world,
        rt,
        &reviewed,
        json!({"deployment_id":id,"delete_data":true}),
        "destructive request",
    )?;
    let json_path = review_dir.join(format!("{id}.json"));
    let request_copy = review_dir.join("fixture-request-copy");
    fs::rename(&json_path, &request_copy).map_err(|e| e.to_string())?;
    std::os::unix::fs::symlink(&request_copy, &json_path).map_err(|e| e.to_string())?;
    refuse(
        world,
        rt,
        &reviewed,
        exact.clone(),
        "symlinked operator request",
    )?;
    fs::remove_file(&json_path).map_err(|e| e.to_string())?;
    fs::rename(&request_copy, &json_path).map_err(|e| e.to_string())?;
    fs::hard_link(&json_path, &request_copy).map_err(|e| e.to_string())?;
    refuse(
        world,
        rt,
        &reviewed,
        exact.clone(),
        "multiply linked operator request",
    )?;
    fs::remove_file(&request_copy).map_err(|e| e.to_string())?;
    fs::set_permissions(&json_path, fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;
    refuse(world, rt, &reviewed, exact.clone(), "non-private request")?;
    fs::set_permissions(&json_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    let unexpected = rt.native.join("native-canary");
    fs::write(&unexpected, b"must not be concealed\n").map_err(|e| e.to_string())?;
    refuse(
        world,
        rt,
        &reviewed,
        exact.clone(),
        "occupied native directory",
    )?;
    ensure!(
        fs::read(&unexpected).is_ok_and(|b| b == b"must not be concealed\n"),
        "native bytes changed"
    );
    fs::remove_file(&unexpected).map_err(|e| e.to_string())?;
    let saved_backing = rt
        .backing
        .with_file_name(format!(".dc2-preserved-{id}-{digest}"));
    let saved_shortcut = rt
        .lookup
        .with_file_name(format!(".dc2-quarantined-{id}-{digest}"));
    fs::create_dir(&saved_backing).map_err(|e| e.to_string())?;
    let collision_pin = pin(&saved_backing)?;
    refuse(
        world,
        rt,
        &reviewed,
        exact.clone(),
        "preserved-name collision",
    )?;
    check_pin(&collision_pin, &saved_backing)?;
    fs::remove_dir(&saved_backing).map_err(|e| e.to_string())?;
    world.route_consumer = Some(
        Command::new("/usr/bin/sleep")
            .arg("30")
            .current_dir(&rt.backing)
            .spawn()
            .map_err(|e| e.to_string())?,
    );
    refuse(
        world,
        rt,
        &reviewed,
        exact.clone(),
        "open directory consumer",
    )?;
    let mut consumer = world.route_consumer.take().ok_or("consumer missing")?;
    consumer
        .kill()
        .and_then(|_| consumer.wait())
        .map_err(|e| e.to_string())?;
    // Stop at the actual successful rename syscall exit, before userspace can
    // quarantine the link. Killing this fixture is a real interrupted request.
    *stage = "interrupted backing preservation";
    let proof_pins = [pin(&json_path)?, pin(&sidecar)?];
    let interrupted_pid = daemon_pid(world)?;
    check_live_canary(&canary_unit, canary_pid, "before real interruption")?;
    trace::interrupt_after_backing(
        world,
        interrupted_pid,
        &rt.backing,
        &saved_backing,
        &saved_shortcut,
        exact.clone(),
    )?;
    check_live_canary(&canary_unit, canary_pid, "after real interruption")?;
    ensure!(
        absent(&rt.backing) && absent(&saved_shortcut),
        "interruption missed the one-rename boundary"
    );
    check_pin(&reviewed["backing"], &saved_backing)?;
    check_pin(&reviewed["shortcut"], &rt.lookup)?;
    check_pin(&reviewed["native"], &rt.native)?;
    check_source(world, &source_pin, &commit)?;
    *stage = "restart and removal replay";
    world.stop_daemon(true)?;
    check_live_canary(&canary_unit, canary_pid, "before daemon restart")?;
    world.start_daemon(None, None, None)?;
    check_live_canary(&canary_unit, canary_pid, "after daemon restart")?;
    let resumed_pid = daemon_pid(world)?;
    let resumed_mounts = check_storage_mounts(world)?;
    ensure!(
        resumed_mounts.device == mounts.device,
        "restart changed the runtime filesystem"
    );
    ensure!(
        resumed_pid != interrupted_pid,
        "fixture daemon did not restart"
    );
    let database = world.authority()?;
    let store = DeploymentStore::new(database.clone());
    ensure!(
        store.generations(&id).map_err(|e| e.message)? == generations,
        "interruption or restart changed the retained failed generation"
    );
    drop(store);
    database.close().map_err(|e| e.to_string())?;
    data(&world.call("deployment.remove", exact)?)?;
    cleared_deployment(world, &id)?;
    check_source(world, &source_pin, &commit)?;
    let rt = world.project_runtime.as_ref().unwrap();
    rt.check_absent()?;
    check_pin(&reviewed["backing"], &saved_backing)?;
    check_pin(&reviewed["shortcut"], &saved_shortcut)?;
    check_pin(&payload_pin, &saved_backing.join("preservation-canary"))?;
    ensure!(
        fs::read(saved_backing.join("preservation-canary"))
            .is_ok_and(|b| b == b"owned test bytes must survive unchanged\n"),
        "preserved backing bytes changed"
    );
    ensure!(
        sha256_hex(&fs::read(&json_path).map_err(|e| e.to_string())?) == digest
            && fs::read_to_string(review_dir.join(format!("{id}.sha256")))
                .is_ok_and(|s| s == format!("{digest}\n")),
        "immutable operator proof changed"
    );
    check_pin(&proof_pins[0], &json_path)?;
    check_pin(&proof_pins[1], &sidecar)?;
    // An ordinary later first apply can reuse the logical name without touching
    // either quarantined entry. It must still really fail its Docker build.
    *stage = "later ordinary first apply";
    ensure!(
        error_code(&world.call("deployment.apply", target)?) == Some("deployment_apply_failed"),
        "preserved legacy shortcut still blocks a later ordinary first apply"
    );
    rt.check_mount()?;
    ensure!(
        identity(&rt.backing)? != identity(&saved_backing)?,
        "later apply adopted preserved backing"
    );
    data(&world.call("deployment.stop", json!({"deployment_id":id}))?)?;
    // The ordinary named selector cannot invoke the legacy exception. Retain
    // the immutable review while removing this freshly authenticated runtime.
    *stage = "later ordinary removal";
    data(&world.call(
        "deployment.remove",
        json!({"path":world.repo,"name":"web@worktree","delete_data":false}),
    )?)?;
    rt.check_absent()?;
    check_pin(&reviewed["backing"], &saved_backing)?;
    check_pin(&reviewed["shortcut"], &saved_shortcut)?;
    ensure!(
        sha256_hex(&fs::read(&json_path).map_err(|e| e.to_string())?) == digest,
        "later ordinary removal changed the retained operator proof"
    );
    cleared_deployment(world, &id)?;
    check_source(world, &source_pin, &commit)?;
    *stage = "unrelated canary and daemon preservation";
    check_pin(&canary_pin, &canary)?;
    check_live_canary(
        &canary_unit,
        canary_pid,
        "after recovery and ordinary removal",
    )?;
    ensure!(
        fs::read(canary.join("marker")).is_ok_and(|b| b == b"unrelated fixture\n")
            && daemon_pid(world)? == resumed_pid
            && check_storage_mounts(world)? == resumed_mounts,
        "recovery changed the unrelated canary, daemon or service mount layout"
    );
    for (name, value) in [
        ("legacy_original_unit_body_available", 0),
        ("legacy_derived_unit_recipe", 1),
        ("legacy_real_exdev", libc::EXDEV as u128),
        ("legacy_interrupted_after_backing", 1),
    ] {
        world.measurements.insert(name.into(), value);
    }
    Ok(())
}
