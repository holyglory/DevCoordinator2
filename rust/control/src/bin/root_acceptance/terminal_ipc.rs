//! Real accepted runs leave actual stale sockets/FIFOs; no replacement run is started.
use super::*;
#[path = "terminal_ipc/next_output.rs"]
mod next_output;
#[path = "terminal_ipc/retention.rs"]
mod retention;

struct Holder {
    child: Child,
    _control: UnixStream,
}
impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn holder(world: &World, mode: &str, network: &str, endpoint: &Path) -> Result<Holder, String> {
    static NEXT_HOLDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nonce = NEXT_HOLDER.fetch_add(1, Ordering::Relaxed);
    let gate_path = world
        .base
        .join(format!("ipc-{mode}-{network}-{nonce}.sock"));
    let gate = std::os::unix::net::UnixListener::bind(&gate_path).map_err(|e| e.to_string())?;
    chown_path(
        &gate_path,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let child = Command::new(&world.harness.fixture)
        .args(["hold-terminal-ipc", mode])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("FIXTURE_IPC_UID", world.harness.caller_uid.to_string())
        .env("FIXTURE_IPC_GID", world.harness.caller_gid.to_string())
        .env("FIXTURE_IPC_NETWORK", network)
        .env("FIXTURE_IPC_ENDPOINT", endpoint)
        .env("FIXTURE_IPC_GATE", &gate_path)
        .current_dir(&world.base)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            File::create(world.base.join(format!("ipc-{mode}-{network}.log")))
                .map_err(|e| e.to_string())?,
        )
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut held = Holder {
        child,
        _control: UnixStream::pair().map_err(|e| e.to_string())?.0,
    };
    held._control = await_database_case(&gate)?;
    Ok(held)
}

fn refused(world: &World, request: &Value, reason: &str) -> Result<(), String> {
    let reply = world.call("project.checkout.relocate.prepare", request.clone())?;
    ensure!(
        reply["ok"] == false
            && reply["error"]["code"] == "configuration_conflict"
            && reply["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains(reason)),
        "terminal runtime refusal did not preserve its expected guard: {}",
        bounded_json(&reply)
    );
    Ok(())
}

fn same_mtime(path: &Path, metadata: &fs::Metadata) -> Result<(), String> {
    let name =
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let times = [
        libc::timespec {
            tv_sec: metadata.atime(),
            tv_nsec: metadata.atime_nsec(),
        },
        libc::timespec {
            tv_sec: metadata.mtime(),
            tv_nsec: metadata.mtime_nsec(),
        },
    ];
    ensure!(
        unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                name.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0,
        "cannot restore fixture endpoint timestamp"
    );
    Ok(())
}

fn retained_state(root: &Path) -> Result<BTreeMap<PathBuf, Value>, String> {
    let mut pending = vec![root.to_owned()];
    let mut state = BTreeMap::new();
    while let Some(path) = pending.pop() {
        ensure!(
            state.len() < 4096,
            "fixture run tree exceeded its review bound"
        );
        let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let content = if metadata.is_file() {
            sha256_hex(&fs::read(&path).map_err(|e| e.to_string())?)
        } else if metadata.file_type().is_symlink() {
            sha256_hex(
                fs::read_link(&path)
                    .map_err(|e| e.to_string())?
                    .as_os_str()
                    .as_encoded_bytes(),
            )
        } else {
            String::new()
        };
        state.insert(path.strip_prefix(root).map_err(|e|e.to_string())?.to_owned(),json!({"dev":metadata.dev(),"ino":metadata.ino(),"mode":metadata.mode(),"uid":metadata.uid(),"gid":metadata.gid(),"links":metadata.nlink(),"sha256":content}));
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).map_err(|e| e.to_string())? {
                pending.push(entry.map_err(|e| e.to_string())?.path());
            }
        }
    }
    Ok(state)
}

fn negative_guards(
    world: &mut World,
    request: &Value,
    endpoints: &[PathBuf],
) -> Result<(), String> {
    let socket = endpoints
        .iter()
        .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_socket()))
        .ok_or("fixture socket missing")?;
    let fifo = endpoints
        .iter()
        .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_fifo()))
        .ok_or("fixture FIFO missing")?;
    let source = Path::new(
        request["old_path"]
            .as_str()
            .ok_or("fixture source missing")?,
    );
    let summary: Value = serde_json::from_slice(
        &fs::read(source.join(".devcoordinator/test/current/summary.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let run = source
        .join(".devcoordinator/test/logs/runs")
        .join(summary["run_id"].as_str().ok_or("fixture run missing")?);
    let pending = run.join("finalization.pending");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending)
        .map_err(|e| e.to_string())?;
    chown_path(&pending, world.harness.caller_uid, world.harness.caller_gid)?;
    let finalizing = refused(world, request, "log finalization is still pending");
    fs::remove_file(&pending).map_err(|e| e.to_string())?;
    finalizing?;
    {
        let _lease = holder(world, "run-lease", "", &run.join("active.lock"))?;
        refused(world, request, "log lease is still active")?;
    }
    for network in ["private", "detached"] {
        let original = fs::symlink_metadata(socket).map_err(|e| e.to_string())?;
        let saved = world.base.join(format!("saved-{network}-socket"));
        fs::rename(socket, &saved).map_err(|e| e.to_string())?;
        let test = (|| {
            let _live = holder(world, "socket", network, socket)?;
            same_mtime(socket, &original)?;
            refused(world, request, "UNIX socket")
        })();
        if socket.exists() {
            fs::remove_file(socket).map_err(|e| e.to_string())?;
        }
        fs::rename(&saved, socket).map_err(|e| e.to_string())?;
        test?;
    }
    let alias = world.base.join("terminal-fifo-alias");
    fs::hard_link(fifo, &alias).map_err(|e| e.to_string())?;
    let test = (|| {
        let _held = holder(world, "fifo", "", &alias)?;
        fs::remove_file(&alias).map_err(|e| e.to_string())?;
        ensure!(
            fs::symlink_metadata(fifo)
                .map_err(|e| e.to_string())?
                .nlink()
                == 1,
            "fixture did not unlink its external alias"
        );
        refused(world, request, "open descriptor or deleted alias")
    })();
    if alias.exists() {
        fs::remove_file(&alias).map_err(|e| e.to_string())?;
    }
    test?;
    chown_path(fifo, 0, 0)?;
    let changed_owner = refused(world, request, "ownership or state");
    chown_path(fifo, world.harness.caller_uid, world.harness.caller_gid)?;
    changed_owner?;
    fs::hard_link(fifo, &alias).map_err(|e| e.to_string())?;
    let linked = refused(world, request, "ownership or state");
    fs::remove_file(&alias).map_err(|e| e.to_string())?;
    linked?;
    let unrelated = fifo.parent().unwrap().join("ordinary-user-pipe");
    run_status("mkfifo", &[unrelated.to_str().ok_or("invalid FIFO path")?])?;
    chown_path(
        &unrelated,
        world.harness.caller_uid,
        world.harness.caller_gid,
    )?;
    let unknown = refused(world, request, "special file");
    fs::remove_file(unrelated).map_err(|e| e.to_string())?;
    unknown?;
    world
        .measurements
        .insert("terminal_runtime_refusal_guards".into(), 8);
    Ok(())
}

pub(super) fn passed(world: &mut World) -> Result<(), String> {
    journey(world, "passed")
}
pub(super) fn failed(world: &mut World) -> Result<(), String> {
    journey(world, "failed")
}
pub(super) fn replaced(world: &mut World) -> Result<(), String> {
    journey(world, "replaced")
}

pub(super) fn expired(world: &mut World) -> Result<(), String> {
    journey(world, "expired")
}

pub(super) fn expired_failed(world: &mut World) -> Result<(), String> {
    journey(world, "expired_failed")
}

pub(super) fn expired_pairs(world: &mut World) -> Result<(), String> {
    journey(world, "expired_pairs")
}

pub(super) fn expired_idle_fifo(world: &mut World) -> Result<(), String> {
    journey(world, "expired_idle_fifo")
}

pub(super) fn expired_long_pairs(world: &mut World) -> Result<(), String> {
    journey(world, "expired_long_pairs")
}

pub(super) fn expired_current_prefix(world: &mut World) -> Result<(), String> {
    journey(world, "expired_current_prefix")
}

pub(super) fn expired_scratch_prefix(world: &mut World) -> Result<(), String> {
    journey(world, "expired_scratch_prefix")
}

pub(super) fn expired_replaced(world: &mut World) -> Result<(), String> {
    journey(world, "expired_replaced")
}

fn expire_actual_run(world: &mut World, run: &Path) -> Result<(), String> {
    // Keep the private background worker quiescent while this fixture runs
    // its same native maintenance service with an advanced expiry clock.
    world.stop_daemon(false)?;
    struct ExpiryClock(time::OffsetDateTime);
    impl devcoordinator2_control::platform::Clock for ExpiryClock {
        fn now_utc(&self) -> time::OffsetDateTime {
            self.0
        }
    }
    let database = world.authority()?;
    let service = devcoordinator2_control::test_logs::TestLogService::with_clock(
        database.clone(),
        devcoordinator2_control::repository::Registry::new(database.clone()),
        std::sync::Arc::new(ExpiryClock(
            time::OffsetDateTime::now_utc() + time::Duration::days(2),
        )),
    );
    let mut cursor = None;
    let mut complete = false;
    for _ in 0..256 {
        let step = service
            .run_maintenance_step(cursor, 1, Duration::from_secs(2))
            .map_err(|e| e.message)?;
        if !step.report.errors.is_empty() {
            let errors = step
                .report
                .errors
                .iter()
                .map(|e| json!({"repository_id":e.repository_id,"code":e.code}))
                .collect::<Vec<_>>();
            write_private_json(
                &world.base.join("retention-maintenance-errors.json"),
                &json!({"errors":errors,"complete":step.complete,"cursor":step.next_worktree_id,"visited_entries":step.visited_entries,"processed_bytes":step.processed_bytes}),
            )?;
            return Err(format!("real run retention failed: {}", json!(errors)));
        }
        cursor = step.next_worktree_id;
        if step.complete {
            complete = true;
            break;
        }
    }
    ensure!(
        complete,
        "real run retention did not finish bounded maintenance"
    );
    ensure!(
        fs::symlink_metadata(run).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "real retention did not remove the selected raw run"
    );
    let rows=database.read(|c|c.prepare("SELECT job_json::text FROM storage_jobs WHERE kind='retention' ORDER BY created_at_ms DESC LIMIT 2")?.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>().map_err(devcoordinator2_control::database::DatabaseError::from)).map_err(|e|e.to_string())?;
    ensure!(
        rows.len() == 1,
        "the actual expiry did not produce its one native retention job"
    );
    let job: Value = serde_json::from_str(&rows[0]).map_err(|e| e.to_string())?;
    let removed = job["receipts"]
        .as_array()
        .ok_or("native retention receipts missing")?
        .iter()
        .filter(|r| r["status"] == "removed")
        .count();
    ensure!(
        job["kind"] == "retention"
            && job["state"] == "completed"
            && job["error_code"].is_null()
            && removed > 0,
        "actual expiry lacked a completed removal receipt"
    );
    write_private_json(
        &world.base.join("real-terminal-log-retention-job.json"),
        &job,
    )?;
    world
        .measurements
        .insert("actual_retention_removed_receipts".into(), removed as u128);
    world
        .measurements
        .insert("raw_terminal_run_absent_after_native_retention".into(), 1);
    drop(service);
    world.start_daemon(None, None, None)?;
    Ok(())
}

fn journey(world: &mut World, profile: &str) -> Result<(), String> {
    let outcome = if profile == "failed" || profile == "expired_failed" {
        "failed"
    } else {
        "passed"
    };
    // Both the repository and the retained evidence move by rename. Keep
    // the short socket paths on the same mount, including on hosts where
    // /tmp is a separate tmpfs or the work root uses a bind mount.
    let mount = project_runtime::mount_id(&world.repo)?;
    let parent = [Path::new("/var/tmp"), Path::new("/tmp")]
        .into_iter()
        .find(|path| project_runtime::mount_id(path).is_ok_and(|id| id == mount))
        .unwrap_or(&world.harness.work_root);
    let short = tempfile::Builder::new()
        .prefix("i6-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    fs::set_permissions(short.path(), fs::Permissions::from_mode(0o711))
        .map_err(|e| e.to_string())?;
    let fifo_only = matches!(
        profile,
        "expired_pairs"
            | "expired_idle_fifo"
            | "expired_long_pairs"
            | "expired_current_prefix"
            | "expired_scratch_prefix"
    );
    let source_bytes = match profile {
        "expired_current_prefix" => 107 - "/.devcoordinator/test/current/".len(),
        "expired_scratch_prefix" => 107 - "/.devcoordinator/test/current/scratch".len(),
        "expired_long_pairs" => 80,
        _ => 31,
    };
    let padding = source_bytes
        .saturating_sub(short.path().as_os_str().as_encoded_bytes().len() + 1)
        .max(1);
    let source = short.path().join("s".repeat(padding));
    if outcome == "failed" {
        let common = short.path().join("common");
        fs::rename(&world.repo, &common).map_err(|e| e.to_string())?;
        run_as(
            world.harness.caller_uid,
            world.harness.caller_gid,
            &common,
            "/usr/bin/git",
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture base",
            ],
            &world.base,
        )?;
        fs::create_dir(&source).map_err(|e| e.to_string())?;
        chown_path(&source, world.harness.caller_uid, world.harness.caller_gid)?;
        run_as(
            world.harness.caller_uid,
            world.harness.caller_gid,
            &common,
            "/usr/bin/git",
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ipc-linked",
                source.to_str().ok_or("fixture source path invalid")?,
            ],
            &world.base,
        )?;
    } else {
        fs::rename(&world.repo, &source).map_err(|e| e.to_string())?;
    }
    world.repo = source.clone();
    let target = short.path().join("moved");
    let result = (|| {
        let mut command = vec![
            world.harness.fixture.to_string_lossy().into_owned(),
            "terminal-dotnet-ipc".into(),
            if fifo_only {
                format!("{outcome}-fifo-only")
            } else {
                outcome.into()
            },
        ];
        let producer_gate = if profile == "passed" {
            let (gate, path) = database_case_gate(world)?;
            command.push(path.to_string_lossy().into_owned());
            Some(gate)
        } else {
            None
        };
        world.write_config(&format!("schema=2\n[test.ipc]\ntimeout_seconds=60\n[[test.ipc.check]]\nname=\"runtime\"\ntier=\"development\"\ncommand={}\n",command_json(&command)?))?;
        if profile == "expired_pairs" {
            world.write_owned(
                ".gitignore",
                ".devcoordinator/\nnode_modules/\n.next-*/\n.next/\n",
            )?;
            next_output::source_inputs(world)?;
            world.write_owned("package.json", "{}\n")?;
            world.write_owned("package-lock.json", "{}\n")?;
            world.write_owned("node_modules/.package-lock.json", "{}\n")?;
            chown_path(
                &source.join("node_modules"),
                world.harness.caller_uid,
                world.harness.caller_gid,
            )?;
            world.git(&["add", ".gitignore", "package.json", "package-lock.json"])?;
            world.git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "-qm",
                "dependency inputs",
            ])?;
        } else {
            world.write_owned(".gitignore", ".devcoordinator/\n")?;
        }
        let registered = data(&world.call("repository.register", json!({"path":source}))?)?.clone();
        let project=data(&world.call("project.configure",json!({"expected_revision":0,"name":"Terminal runtime fixture","slug":"terminal-runtime-fixture","roots":[{"kind":"source","label":"Source","path":short.path()}],"repositories":[{"repository_id":registered["repository_id"],"name":"Fixture","physical_repository_ids":[registered["repository_id"]]}]}))?)?.clone();
        let project_id = project
            .get("project_id")
            .or_else(|| project.get("project").and_then(|p| p.get("project_id")))
            .and_then(Value::as_str)
            .ok_or("fixture project ID missing")?;
        let started = world.start_fresh(
            json!({"path":source,"test":"ipc","tier":"development"}),
            None,
        )?;
        let producer = if let Some(gate) = producer_gate {
            let mut emitting = await_database_case(&gate)?;
            let live = holder(world, "producer", "", &world.base)?;
            let stat = fs::read_to_string(format!("/proc/{}/stat", live.child.id()))
                .map_err(|e| e.to_string())?;
            let ticks = stat
                .rsplit_once(')')
                .and_then(|(_, s)| s.split_whitespace().nth(19))
                .ok_or("producer start ticks missing")?
                .parse::<u64>()
                .map_err(|e| e.to_string())?;
            writeln!(
                emitting,
                "{}",
                serde_json::to_string(&(live.child.id(), ticks)).map_err(|e| e.to_string())?
            )
            .map_err(|e| e.to_string())?;
            Some(live)
        } else {
            None
        };
        let finished = world.wait_run_status(&started, &[outcome], Duration::from_secs(90))?;
        ensure!(
            finished["status"] == outcome,
            "real governed runtime did not finish with its expected outcome"
        );
        let run_path = source.join(".devcoordinator/test/logs/runs").join(
            finished["run_id"]
                .as_str()
                .ok_or("fixture run ID missing")?,
        );
        wait_for_value(
            "actual governed run log finalization",
            Duration::from_secs(90),
            || {
                let status = data(&world.call("test.status", json!({"path":source}))?)?.clone();
                Ok((status["run_id"] == finished["run_id"]
                    && !run_path.join("finalization.pending").exists())
                .then_some(status))
            },
        )?;
        let current = source.join(".devcoordinator/test/current");
        let scratch = current.join("scratch");
        let mut endpoint_paths = fs::read_dir(&scratch)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("dotnet-diagnostic-")
                    || e.file_name()
                        .to_string_lossy()
                        .starts_with("clr-debug-pipe-")
            })
            .map(|e| e.path())
            .collect::<Vec<_>>();
        ensure!(
            endpoint_paths.len() == if fifo_only { 2 } else { 3 },
            "fixture did not create its real runtime triplet"
        );
        let peer_holder = if profile == "expired_idle_fifo" {
            let at = endpoint_paths
                .iter()
                .position(|p| p.file_name().unwrap().as_encoded_bytes().ends_with(b"-out"))
                .ok_or("missing fixture peer")?;
            let peer = endpoint_paths.remove(at);
            let held = holder(world, "fifo", "", &peer)?;
            fs::remove_file(&peer).map_err(|e| e.to_string())?;
            Some(held)
        } else {
            None
        };
        let copy = data(&world.call(
            "project.checkout.get",
            json!({"project_id":project_id,"worktree_id":registered["worktree_id"]}),
        )?)?
        .clone();
        let mut request = json!({"project_id":project_id,"repository_id":registered["repository_id"],"worktree_id":registered["worktree_id"],"old_path":source,"new_path":target,"expected_checkout_revision":copy["revision"],"idempotency_key":"preserve-terminal-runtime"});
        if producer.is_some() {
            refused(world, &request, "producer is still active")?;
            world
                .measurements
                .insert("active_producer_refusals".into(), 1);
        }
        drop(producer);
        let _unrelated = if profile == "passed" {
            Some(holder(world, "unbound", "", &world.base)?)
        } else {
            None
        };
        if profile == "passed" {
            negative_guards(world, &request, &endpoint_paths)?;
        }
        let mut replayed = None;
        let mut dependency_cache = None;
        if profile.starts_with("expired") {
            if profile == "expired_pairs" {
                let scan = world.call(
                    "storage.scan",
                    json!({
                        "repository_id":registered["repository_id"],
                        "idempotency_key":"observe-evidence-before-real-retention"
                    }),
                )?;
                let job_id = data(&scan)?["job_id"].as_str().ok_or("scan job missing")?;
                let job = super::storage_cases::wait_job(world, job_id)?;
                ensure!(job["state"] == "completed", "fixture evidence scan failed");
                super::storage_cases::wait_pending_scans(world)?;
                let found = data(&world.call(
                    "storage.inventory",
                    json!({
                        "repository_id":registered["repository_id"], "kind":"dependency_cache",
                        "query":"node_modules", "limit":2
                    }),
                )?)?
                .clone();
                let caches = found["artifacts"]
                    .as_array()
                    .ok_or("missing dependency inventory")?;
                ensure!(caches.len() == 1, "expected one exact dependency cache");
                let cache = &caches[0];
                dependency_cache = Some(data(&world.call("storage.register", json!({
                    "artifact_id":cache["artifact_id"], "expected_revision":cache["revision"],
                    "repository_id":registered["repository_id"], "effect":"rebuildable",
                    "reason":"Disposable dependency tree in relocation fixture"
                }))?)?.clone());
            }
            expire_actual_run(world, &run_path)?;
            if profile == "expired_idle_fifo" {
                request["preserve_idle_test_fifos"] = json!(true);
                let held = world.call("project.checkout.relocate.prepare", request.clone())?;
                let reason = held["error"]["message"].as_str().unwrap_or("");
                ensure!(
                    held["ok"] == false
                        && (reason == "active_process"
                            || reason.contains("missing terminal FIFO peer")),
                    "an open missing peer was not retained: {}",
                    bounded_json(&held)
                );
                drop(peer_holder);
                let mut ordinary = request.clone();
                ordinary
                    .as_object_mut()
                    .unwrap()
                    .remove("preserve_idle_test_fifos");
                refused(
                    world,
                    &ordinary,
                    "terminal test runtime IPC ownership or state cannot be proven",
                )?;
            }
            retention::before_prepare(world, &request, &run_path, &endpoint_paths)?;
            if profile == "expired_pairs" {
                replayed = Some(retention::replay_observation(world, &request, &run_path)?);
            }
        }
        // Materialize the existing log service's empty advisory-lock file
        // before independently snapshotting the run. Its first background
        // creation is bookkeeping, not a lost or rewritten retained log.
        if !profile.starts_with("expired") || source.join(".devcoordinator/test/logs").is_dir() {
            drop(
                devcoordinator2_executor_core::log_query::lock_retention(&source)
                    .map_err(|e| e.to_string())?,
            );
        }
        let identities = endpoint_paths
            .iter()
            .map(|p| {
                fs::symlink_metadata(p).map(|m| {
                    (
                        p.file_name().unwrap().to_owned(),
                        m.dev(),
                        m.ino(),
                        m.mode(),
                        m.uid(),
                        m.gid(),
                        m.nlink(),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let summary = fs::read(current.join("summary.json")).map_err(|e| e.to_string())?;
        let report = fs::read(current.join("check-report.json")).map_err(|e| e.to_string())?;
        let original =
            fs::read(scratch.join("retained-user-output.txt")).map_err(|e| e.to_string())?;
        let retained = retained_state(&source.join(".devcoordinator/test"))?;
        write_private_json(
            &world.base.join("retained-state-before.json"),
            &json!(retained),
        )?;
        let mut cohort_request = request.clone();
        cohort_request["module_member_moves"] = json!([]);
        refused(
            world,
            &cohort_request,
            "without bind, copy or terminal-IPC composition",
        )?;
        ensure!(
            retained_state(&source.join(".devcoordinator/test"))? == retained,
            "refused module composition changed the retained test data"
        );
        world
            .measurements
            .insert("module_cohort_composition_refusals".into(), 1);
        let prepared =
            data(&world.call("project.checkout.relocate.prepare", request.clone())?)?.clone();
        if let Some((rowid, artifact, stamp)) = replayed {
            retention::assert_original_removal(world, rowid, &artifact, stamp)?;
        }
        let version:u32=world.authority()?.read(|connection|connection.query_row("SELECT (native_json->>'fingerprint_version')::integer FROM repository_relocations WHERE relocation_id=$1",[prepared["relocation_id"].as_str().unwrap()],|row|row.get(0)).map_err(devcoordinator2_control::database::DatabaseError::from)).map_err(|e|e.to_string())?;
        ensure!(
            version == if profile.starts_with("expired") { 8 } else { 6 },
            "terminal runtime did not select its explicit proof version"
        );
        fs::rename(&source, &target).map_err(|e| e.to_string())?;
        world.repo = target.clone();
        run_status(
            "git",
            &["-C", target.to_str().unwrap(), "worktree", "repair"],
        )?;
        let mut reference = json!({"relocation_id":prepared["relocation_id"],"expected_fingerprint":prepared["fingerprint"]});
        if profile == "replaced" || profile == "expired_replaced" {
            let fifo = target.join(".devcoordinator/test/current/scratch").join(
                identities
                    .iter()
                    .find(|(_, _, _, mode, _, _, _)| mode & libc::S_IFMT == libc::S_IFIFO)
                    .ok_or("fixture FIFO missing")?
                    .0
                    .clone(),
            );
            let original = fs::symlink_metadata(&fifo).map_err(|e| e.to_string())?;
            let preserved = world.base.join("preserved-original-ipc-fifo");
            fs::rename(&fifo, &preserved).map_err(|e| e.to_string())?;
            run_status(
                "mkfifo",
                &[
                    "-m",
                    "700",
                    fifo.to_str().ok_or("fixture FIFO path invalid")?,
                ],
            )?;
            chown_path(&fifo, original.uid(), original.gid())?;
            same_mtime(&fifo, &original)?;
            // Live runs are checked against the saved IPC identity before
            // the destination fingerprint. Expired runs use the fingerprint.
            let expected = if profile == "replaced" {
                "the terminal run or its IPC proof changed during relocation"
            } else {
                "destination files, dirty work, ignored data, index or Git refs do not match the prepared source"
            };
            for operation in [
                "project.checkout.relocate.verify",
                "project.checkout.relocate.commit",
            ] {
                let reply = world.call(operation, reference.clone())?;
                ensure!(
                    reply["ok"] == false
                        && reply["error"]["code"] == "configuration_conflict"
                        && reply["error"]["message"] == expected,
                    "{operation} did not reject the replaced endpoint for the expected reason: {}",
                    bounded_json(&reply)
                );
            }
            ensure!(
                fs::symlink_metadata(&preserved)
                    .map_err(|e| e.to_string())?
                    .ino()
                    == original.ino(),
                "original runtime FIFO was not retained"
            );
            world
                .measurements
                .insert("replaced_runtime_verify_and_commit_refusals".into(), 2);
            return Ok(());
        }
        if profile.starts_with("expired") {
            retention::after_move(world, &request, &reference, &target)?;
        }
        data(&world.call("project.checkout.relocate.verify", reference.clone())?)?;
        if profile == "failed" || profile == "expired_failed" {
            world.stop_daemon(false)?;
            world.start_daemon(None, None, None)?;
            data(&world.call("project.checkout.relocate.verify", reference.clone())?)?;
            fs::rename(&target, &source).map_err(|e| e.to_string())?;
            world.repo = source.clone();
            run_status(
                "git",
                &["-C", source.to_str().unwrap(), "worktree", "repair"],
            )?;
            let cancelled =
                data(&world.call("project.checkout.relocate.cancel", reference.clone())?)?.clone();
            ensure!(
                cancelled["state"] == "cancelled" && !target.exists(),
                "restored terminal-run move did not cancel"
            );
            ensure!(
                retained_state(&source.join(".devcoordinator/test"))? == retained,
                "restoring the source changed its retained run"
            );
            let restored = data(&world.call("test.status", json!({"path":source}))?)?.clone();
            ensure!(
                restored["run_id"] == finished["run_id"] && restored["status"] == outcome,
                "restored test evidence became unavailable"
            );
            request["idempotency_key"] = json!("terminal-runtime-after-restoration");
            let refreshed = data(&world.call(
                "project.checkout.get",
                json!({"project_id":project_id,"worktree_id":registered["worktree_id"]}),
            )?)?
            .clone();
            request["expected_checkout_revision"] = refreshed["revision"].clone();
            let retry =
                data(&world.call("project.checkout.relocate.prepare", request.clone())?)?.clone();
            fs::rename(&source, &target).map_err(|e| e.to_string())?;
            world.repo = target.clone();
            run_status(
                "git",
                &["-C", target.to_str().unwrap(), "worktree", "repair"],
            )?;
            reference = json!({"relocation_id":retry["relocation_id"],"expected_fingerprint":retry["fingerprint"]});
            data(&world.call("project.checkout.relocate.verify", reference.clone())?)?;
            world
                .measurements
                .insert("same_run_restore_cancel_retry".into(), 1);
        }
        let committed = data(&world.call("project.checkout.relocate.commit", reference)?)?.clone();
        ensure!(
            committed["state"] == "committed",
            "terminal runtime relocation did not commit"
        );
        if let Some(cache) = dependency_cache {
            let (job, fresh) =
                super::storage_cases::refreshed_target(world, &cache, "moved-dependency-cache")?;
            ensure!(
                job["state"] == "completed"
                    && job["receipts"][0]["status"] == "revalidated"
                    && fresh["artifact_id"] == cache["artifact_id"]
                    && fresh["deletable"] == true,
                "fresh observation of relocated generated cache failed: {}",
                bounded_json(&job)
            );
            let plan = data(&world.call(
                "storage.cleanup.plan",
                json!({"artifact_ids":[cache["artifact_id"]]}),
            )?)?
            .clone();
            ensure!(
                plan["ready"] == true && plan["items"][0]["blockers"] == json!([]),
                "relocated cache plan failed"
            );
            let removal = data(&world.call(
                "storage.cleanup.start",
                json!({
                    "plan_id":plan["plan_id"], "idempotency_key":"remove-relocated-dependency-cache"
                }),
            )?)?
            .clone();
            let removed = super::storage_cases::wait_job(
                world,
                removal["job_id"].as_str().ok_or("missing cleanup job")?,
            )?;
            ensure!(
                removed["state"] == "completed"
                    && removed["receipts"][0]["removed_at_ms"].is_number()
                    && !target.join("node_modules").exists()
                    && target.join("package-lock.json").is_file(),
                "native removal did not retire only the relocated dependencies: {}",
                bounded_json(&removed)
            );
        }
        if profile == "expired_pairs" {
            next_output::standard_retirement(world, &registered)?;
            next_output::governed_retirement(world, &registered)?;
        }
        let moved = target.join(".devcoordinator/test/current");
        let after_state = retained_state(&target.join(".devcoordinator/test"))?;
        write_private_json(
            &world.base.join("retained-state-after.json"),
            &json!(after_state),
        )?;
        let changed = retained
            .iter()
            .filter(|(key, value)| after_state.get(*key) != Some(*value))
            .map(|(key, _)| key)
            .take(8)
            .collect::<Vec<_>>();
        ensure!(
            after_state == retained,
            "retained run files, logs, history or native identities changed: {:?}",
            changed
        );
        world
            .measurements
            .insert("preserved_run_tree_entries".into(), retained.len() as u128);
        ensure!(
            fs::read(moved.join("summary.json")).map_err(|e| e.to_string())? == summary
                && fs::read(moved.join("check-report.json")).map_err(|e| e.to_string())? == report
                && fs::read(moved.join("scratch/retained-user-output.txt"))
                    .map_err(|e| e.to_string())?
                    == original,
            "a retained run or ordinary file changed during relocation"
        );
        for (name, dev, ino, mode, uid, gid, links) in identities {
            let m = fs::symlink_metadata(moved.join("scratch").join(name))
                .map_err(|e| e.to_string())?;
            ensure!(
                (m.dev(), m.ino(), m.mode(), m.uid(), m.gid(), m.nlink())
                    == (dev, ino, mode, uid, gid, links),
                "runtime endpoint was recreated or removed"
            );
        }
        let after = data(&world.call("test.status", json!({"path":target}))?)?.clone();
        ensure!(
            after["run_id"] == finished["run_id"] && after["status"] == outcome,
            "moved real test history became unavailable"
        );
        if profile == "passed" {
            // These are fresh authorizations after commit, including a return
            // to the original plan path. Keep every byte and endpoint inode.
            let next = short.path().join("moved-again");
            for (key, from, to) in [
                ("terminal-second-move", &target, &next),
                ("terminal-return-move", &next, &source),
            ] {
                let checkout = data(&world.call(
                    "project.checkout.get",
                    json!({"project_id":project_id,"worktree_id":registered["worktree_id"]}),
                )?)?
                .clone();
                request["old_path"] = json!(from);
                request["new_path"] = json!(to);
                request["expected_checkout_revision"] = checkout["revision"].clone();
                request["idempotency_key"] = json!(key);
                let prepared =
                    data(&world.call("project.checkout.relocate.prepare", request.clone())?)?
                        .clone();
                fs::rename(from, to).map_err(|e| e.to_string())?;
                world.repo = to.clone();
                run_status("git", &["-C", to.to_str().unwrap(), "worktree", "repair"])?;
                let reference = json!({"relocation_id":prepared["relocation_id"],"expected_fingerprint":prepared["fingerprint"]});
                data(&world.call("project.checkout.relocate.verify", reference.clone())?)?;
                let committed =
                    data(&world.call("project.checkout.relocate.commit", reference)?)?.clone();
                let status = data(&world.call("test.status", json!({"path":to}))?)?.clone();
                ensure!(
                    committed["state"] == "committed"
                        && committed["worktree_id"] == registered["worktree_id"]
                        && status["run_id"] == finished["run_id"]
                        && status["status"] == outcome
                        && retained_state(&to.join(".devcoordinator/test"))? == retained,
                    "repeated move changed the checkout, terminal evidence, logs or runtime endpoints"
                );
            }
            world
                .measurements
                .insert("terminal_committed_moves".into(), 3);
        }
        world.measurements.insert(
            "preserved_runtime_endpoints".into(),
            if fifo_only { 2 } else { 3 },
        );
        Ok(())
    })();
    // Keep failure evidence under the harness's exact marker-owned case root.
    let retained = world.base.join("terminal-runtime-source");
    let active = world
        .repo
        .strip_prefix(short.path())
        .map_err(|e| e.to_string())?
        .to_owned();
    fs::rename(short.path(), &retained).map_err(|e| e.to_string())?;
    world.repo = retained.join(active);
    result
}
