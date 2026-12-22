//! Exercise the real CLI and system-manager boundary with synthetic, external
//! caller-owned files. No product input or installed daemon is involved.
use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;

const BYTES: &[u8] = b"opaque supervisor fixture bytes\0\xff";

fn private(world: &World, name: &str, bytes: &[u8], mode: u32) -> Result<PathBuf, String> {
    let path = world.base.join(name);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    chown_path(&path, world.harness.caller_uid, world.harness.caller_gid)?;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|e| e.to_string())?;
    Ok(path)
}

fn clean(bytes: &[u8]) -> Result<(), String> {
    for secret in [
        "opaque supervisor fixture bytes",
        "fixture-input.private",
        "fixture-approval.private",
        &sha256_hex(BYTES),
    ] {
        ensure!(
            !bytes
                .windows(secret.len())
                .any(|part| part == secret.as_bytes()),
            "private operator input leaked"
        );
    }
    Ok(())
}

fn start(world: &World, input: &Path, approval: &Path) -> Result<Value, String> {
    let reference = File::open(approval).map_err(|e| e.to_string())?;
    let fd = reference.as_raw_fd();
    let mut command = Command::new(&world.harness.daemon);
    command
        .uid(world.harness.caller_uid)
        .gid(world.harness.caller_gid)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &world.base)
        .env("DEVCOORDINATOR2_SOCKET", &world.socket)
        .env("DEVCOORDINATOR2_INSTANCE_ENV", "/nonexistent")
        .current_dir(&world.repo)
        .stdin(File::open(input).map_err(|e| e.to_string())?)
        .args([
            "call",
            "test.start",
            "--params",
            &json!({
                "path":world.repo,"test":"suite","supervised_check":"inspect","wait_for_slot":false
            })
            .to_string(),
            "--supervised-approval-fd",
            &fd.to_string(),
        ]);
    // SAFETY: only this fixture child inherits the open approval.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output().map_err(|e| e.to_string())?;
    clean(&output.stdout)?;
    clean(&output.stderr)?;
    serde_json::from_slice(&output.stdout)
        .map_err(|_| "no structured reply for supervised fixture".into())
}

pub(super) fn run(world: &mut World) -> Result<(), String> {
    let program = private(
        world,
        "approved-native-check",
        &fs::read(&world.harness.fixture).map_err(|e| e.to_string())?,
        0o500,
    )?;
    let (listener, gate) = database_case_gate(world)?;
    let config = format!(
        r#"
schema=2
[test.suite]
timeout_seconds=90
[[test.suite.check]]
name="build"
phase="build"
tier="release"
command=["/usr/bin/test","!","-f","/dev/stdin"]
[[test.suite.check]]
name="inspect"
requires=["build"]
tier="release"
command={}
[[test.suite.check]]
name="independent"
tier="release"
command=["/usr/bin/test","!","-f","/dev/stdin"]
"#,
        json!([program, "supervised-reader", gate])
    );
    world.write_config(&config)?;
    let input = private(world, "fixture-input.private", BYTES, 0o400)?;
    let other = private(world, "other-inode", BYTES, 0o400)?;
    let approval = private(
        world,
        "fixture-approval.private",
        format!(
            "{}\n{}\n{}\nsuite\ninspect\n{}\n{}\n",
            sha256_hex(BYTES),
            sha256_hex(&fs::read(&program).map_err(|e| e.to_string())?),
            sha256_hex(config.as_bytes()),
            program.display(),
            world.repo.display()
        )
        .as_bytes(),
        0o400,
    )?;
    let started = data(&start(world, &input, &approval)?)?.clone();
    let id = test_run_id(&started)?;
    ensure!(
        started["supervised_input_id"]
            .as_str()
            .is_some_and(|id| id.len() == 64),
        "missing input receipt"
    );
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut child = None;
    wait_for_value(
        "verified supervised child",
        Duration::from_secs(30),
        || match listener.accept() {
            Ok((socket, _)) => {
                child = Some(socket);
                Ok(Some(Value::Null))
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let reply = world.call("test.status", json!({"path":world.repo}))?;
                let row = data(&reply)?;
                ensure_test_run(row, id)?;
                ensure!(
                    row["status"] == "running",
                    "supervised check stopped before reading the file"
                );
                Ok(None)
            }
            Err(e) => Err(e.to_string()),
        },
    )?;
    let mut child = child.ok_or("fixture reader unavailable")?;
    child
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut ready = [0; 5];
    child.read_exact(&mut ready).map_err(|e| e.to_string())?;
    ensure!(&ready == b"ready", "wrong child");
    let again = start(world, &input, &approval)?;
    ensure!(
        data(&again)?["attached"] == true && data(&again)?["run_id"] == id,
        "same input did not attach"
    );
    let mismatch = start(world, &other, &approval)?;
    ensure!(
        error_code(&mismatch) == Some("worktree_busy"),
        "distinct input cross-attached"
    );
    child.write_all(b"1").map_err(|e| e.to_string())?;
    let status = world.wait_run_status(&started, &["passed", "failed"], Duration::from_secs(30))?;
    ensure!(
        status["status"] == "passed"
            && status["supervised_input_id"] == started["supervised_input_id"],
        "wrong terminal binding"
    );
    clean(status.to_string().as_bytes())?;
    for check in ["build", "inspect", "independent"] {
        for channel in ["stdout", "stderr"] {
            clean(world.log_tail(id, check, channel)?.to_string().as_bytes())?;
        }
    }
    world.stop_daemon(false)?;
    world.start_daemon(None, None, None)?;
    let recovered = world.call("test.status", json!({"path":world.repo}))?;
    ensure!(
        data(&recovered)?["run_id"] == id
            && data(&recovered)?["supervised_input_id"] == started["supervised_input_id"],
        "restart discarded binding"
    );
    ensure!(
        fs::read(&input).map_err(|e| e.to_string())? == BYTES
            && fs::read_to_string(world.repo.join(".devcoordinator.toml"))
                .map_err(|e| e.to_string())?
                == config,
        "supervision changed input or declaration"
    );
    Ok(())
}
