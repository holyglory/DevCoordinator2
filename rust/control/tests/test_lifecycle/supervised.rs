//! Real CLI, authenticated Unix endpoints, capacity, executor, child, reports
//! and retry state. Only the system manager is simulated by LifecycleWorld.
use super::*;
use devcoordinator2_executor_core::{
    Cancellation, Executor, PermitProvider, PermitRequest, UnixPermitProvider,
};
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;

const SAMPLE: &str = "independent synthetic operator bytes\n";

fn digest(bytes: impl AsRef<[u8]>) -> String {
    lower_hex(&Sha256::digest(bytes))
}

fn private(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
}

struct Subject {
    world: LifecycleWorld,
    program: PathBuf,
    approval: PathBuf,
    input: PathBuf,
    fixed: PathBuf,
    config: String,
}

impl Subject {
    fn new() -> Self {
        let world = LifecycleWorld::with_executor(
            Arc::new(FixtureDocker),
            Arc::new(FixtureClock),
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw(),
            Some(std::env::current_exe().unwrap()),
        );
        let base = world._temporary.path();
        let program = base.join("native-check");
        fs::copy("/usr/bin/cmp", &program).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o500)).unwrap();
        let fixed = base.join("repaired");
        let input = base.join("not-for-logs");
        let approval = base.join("independent-approval");
        let build = base.join("build");
        fs::write(
            &build,
            "#!/bin/sh\ntest ! -f /dev/stdin || exit 2\nexec \"$1\" --version\n",
        )
        .unwrap();
        fs::set_permissions(&build, fs::Permissions::from_mode(0o500)).unwrap();
        let config = format!(
            r#"
schema=2
[test.suite]
[[test.suite.check]]
name="prepare"
tier="release"
phase="build"
command={}
[[test.suite.check]]
name="reader"
tier="release"
requires=["prepare"]
resources=[{{kind="directory",id="private-result",access="exclusive"}}]
command=["{}","-s","-","{}"]
[[test.suite.check]]
name="other"
tier="release"
command=["/usr/bin/test","!","-f","/dev/stdin"]
"#,
            json!([build, env!("CARGO")]),
            program.display(),
            fixed.display()
        );
        fs::write(world.worktree.join(".devcoordinator.toml"), &config).unwrap();
        private(&input, SAMPLE);
        private(
            &approval,
            format!(
                "{}\n{}\n{}\nsuite\nreader\n{}\n{}\n",
                digest(SAMPLE),
                digest(fs::read(&program).unwrap()),
                digest(&config),
                program.display(),
                world.worktree.display()
            ),
        );
        Self {
            world,
            program,
            input,
            approval,
            fixed,
            config,
        }
    }

    fn spawn(
        &self,
        input: File,
        approval: &Path,
        operation: &str,
        mut params: Value,
    ) -> std::process::Child {
        params["path"] = json!(self.world.worktree);
        params["test"] = json!("suite");
        params["supervised_check"] = json!("reader");
        if params["wait_for_slot"].is_null() {
            params["wait_for_slot"] = json!(false);
        }
        let mut cmd = command(&self.world);
        let reference = File::open(approval).unwrap();
        let fd = reference.as_raw_fd();
        cmd.args([
            "call",
            operation,
            "--params",
            &params.to_string(),
            "--supervised-approval-fd",
            &fd.to_string(),
        ])
        .stdin(input);
        // SAFETY: only this fixture child inherits the open approval.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn().unwrap()
    }

    fn call(&self, input: &Path, approval: &Path, operation: &str, params: Value) -> Value {
        let output = self
            .spawn(File::open(input).unwrap(), approval, operation, params)
            .wait_with_output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            self.no_disclosure(bytes);
        }
        serde_json::from_slice(&output.stdout).expect("structured supervisor response")
    }

    fn no_disclosure(&self, bytes: &[u8]) {
        for protected in [
            SAMPLE.trim(),
            &digest(SAMPLE),
            self.input.to_str().unwrap(),
            self.approval.to_str().unwrap(),
        ] {
            assert!(
                !bytes
                    .windows(protected.len())
                    .any(|part| part == protected.as_bytes()),
                "private material disclosed"
            );
        }
    }

    fn launch(&self) -> Value {
        let response = self.call(&self.input, &self.approval, "test.start", json!({}));
        assert!(response["error"].is_null(), "{response}");
        let result = response["data"].clone();
        assert_eq!(result["supervised_input_id"].as_str().unwrap().len(), 64);
        result
    }

    fn execute(&self, probe: &Probe, started: &Value, mutate: impl FnOnce(), pass: bool) -> Value {
        let broker = &self.world.capacity;
        broker.set_cap(Some(1), "fixture").unwrap();
        broker
            .register_run("holder", self.world.caller.uid)
            .unwrap();
        let current = self.world.worktree.join(".devcoordinator/test/current");
        let raw = fs::read(current.join("check-plan.json")).unwrap();
        self.no_disclosure(&raw);
        let plan = ExecutionPlan::from_json(&raw).unwrap();
        assert_eq!(plan.run_id, started["run_id"].as_str().unwrap());
        let env = BTreeMap::from([
            ("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()),
            (
                "DEVCOORDINATOR_CAPACITY_SOCKET".into(),
                broker.socket_path().display().to_string(),
            ),
        ]);
        probe.runtime.block_on(async {
            let provider = UnixPermitProvider::new(broker.socket_path()).unwrap();
            let held = provider
                .acquire(PermitRequest {
                    run_id: "holder".into(),
                    leaf_id: "compile".into(),
                })
                .await
                .unwrap();
            let executor = Executor::new(
                plan.clone(),
                Arc::new(provider.with_plan(&plan, &env)),
                Cancellation::default(),
            )
            .unwrap();
            let running = tokio::spawn(executor.run());
            tokio::time::timeout(Duration::from_secs(8), async {
                while broker.snapshot().unwrap().waiting == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            mutate();
            drop(held);
            let report = tokio::time::timeout(Duration::from_secs(20), running)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(
                report.status,
                if pass {
                    RunStatus::Passed
                } else {
                    RunStatus::Failed
                },
                "{:?}",
                report.failure_index
            );
            assert_eq!(report.supervised_input, plan.supervised_input);
            for check in &report.checks {
                if check.name != "reader" {
                    assert_eq!(check.status, LeafStatus::Passed);
                }
                let dir = Path::new(&plan.log_dir)
                    .join("checks")
                    .join(&check.name)
                    .join("check");
                for stream in ["stdout.log", "stderr.log"] {
                    if let Ok(bytes) = fs::read(dir.join(stream)) {
                        self.no_disclosure(&bytes);
                    }
                }
                if check.name == "prepare" {
                    let version = fs::read(dir.join("stdout.log")).unwrap();
                    assert!(version.starts_with(b"cargo "));
                }
            }
        });
        broker.unregister_run("holder").unwrap();
        self.world.systemd.finish(started["unit"].as_str().unwrap());
        let status = self.world.wait_status(if pass {
            TestStatus::Passed
        } else {
            TestStatus::Failed
        });
        for name in [
            "check-report.json",
            "summary.json",
            "../evidence.json",
            "../history.json",
            "env",
        ] {
            self.no_disclosure(&fs::read(current.join(name)).unwrap());
        }
        assert_eq!(
            fs::read_to_string(self.world.worktree.join(".devcoordinator.toml")).unwrap(),
            self.config
        );
        serde_json::to_value(status).unwrap()
    }
}

fn exercise(f: impl FnOnce(&Subject, &Probe)) {
    let subject = Subject::new();
    let probe = Probe::new(&subject.world);
    let (stop, endpoint) = probe.serve(&subject.world);
    let broker = subject.world.capacity.clone();
    let (halt, receive) = tokio::sync::watch::channel(false);
    let (ready, ready_wait) = tokio::sync::oneshot::channel();
    let server = probe
        .runtime
        .spawn(async move { broker.serve_with_readiness(receive, Some(ready)).await });
    probe.runtime.block_on(ready_wait).unwrap();
    f(&subject, &probe);
    stop.send(true).unwrap();
    halt.send(true).unwrap();
    probe.runtime.block_on(server).unwrap().unwrap();
    probe.runtime.block_on(endpoint).unwrap().unwrap();
}

#[test]
fn same_binding_survives_capacity_and_retry_but_never_cross_attaches() {
    exercise(|s, probe| {
        let different = s.input.with_file_name("new-inode");
        private(&different, SAMPLE);
        s.world.systemd.next_exit.store(1, Ordering::SeqCst);
        let refused = s.call(
            &s.input,
            &s.approval,
            "test.start",
            json!({"timed_checks":["reader"]}),
        );
        assert_eq!(refused["error"]["code"], "params_invalid");
        assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 0);
        let started = s.launch();
        assert!(started["run_id"].as_str().unwrap().ends_with("-si"));
        let same = s.launch();
        assert_eq!(same["attached"], true);
        assert_eq!(same["run_id"], started["run_id"]);
        assert_eq!(
            s.call(&different, &s.approval, "test.start", json!({}))["error"]["code"],
            "worktree_busy"
        );
        let regular = cli(
            &s.world,
            "test.start",
            json!({"test":"suite","wait_for_slot":false}),
        )
        .wait_with_output()
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&regular.stdout).unwrap()["error"]["code"],
            "worktree_busy"
        );
        let status = s.execute(probe, &started, || {}, false);
        assert_eq!(
            status["supervised_input_id"],
            started["supervised_input_id"]
        );
        let retry = json!({"run_id":started["run_id"],"check":"reader","wait_for_slot":false});
        let unbound = cli(&s.world, "test.retry", retry.clone())
            .wait_with_output()
            .unwrap();
        assert!(!unbound.status.success());
        let crossed = s.call(&different, &s.approval, "test.retry", retry.clone());
        assert_eq!(crossed["error"]["code"], "permission_denied");
        let evidence = s.world.worktree.join(".devcoordinator/test/evidence.json");
        let current = evidence.with_file_name("current");
        // A retained receipt cannot overrule conflicting records still
        // available for this run, even if the original files are supplied.
        for name in ["check-report.json", "check-plan.json", "summary.json"] {
            let file = current.join(name);
            let original = fs::read(&file).unwrap();
            let mut damaged: Value = serde_json::from_slice(&original).unwrap();
            if name == "summary.json" {
                damaged
                    .as_object_mut()
                    .unwrap()
                    .remove("supervised_input_id")
                    .unwrap();
            } else {
                damaged["supervised_input"]["binding_id"] = json!("0".repeat(64));
            }
            fs::write(&file, damaged.to_string()).unwrap();
            let refused = s.call(&s.input, &s.approval, "test.retry", retry.clone());
            assert_eq!(refused["error"]["code"], "permission_denied", "{name}");
            assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 1);
            fs::write(file, original).unwrap();
        }
        let bytes = fs::read(&evidence).unwrap();
        let mut damaged: Value = serde_json::from_slice(&bytes).unwrap();
        damaged["runs"][0]
            .as_object_mut()
            .unwrap()
            .remove("supervised_input")
            .unwrap();
        fs::write(&evidence, damaged.to_string()).unwrap();
        let unbound = cli(&s.world, "test.retry", retry.clone())
            .wait_with_output()
            .unwrap();
        assert!(
            !unbound.status.success(),
            "a removed marker cannot authorize an unbound retry"
        );
        let history = evidence.with_file_name("history.json");
        let history_bytes = fs::read(&history).unwrap();
        // With every corroborating copy gone, the original run ID still
        // prevents this damaged receipt from being treated as an old run.
        let retained = current.with_file_name("withheld");
        fs::rename(&current, &retained).unwrap();
        fs::remove_file(&history).unwrap();
        let unbound = cli(&s.world, "test.retry", retry.clone())
            .wait_with_output()
            .unwrap();
        assert!(!unbound.status.success());
        fs::rename(retained, current).unwrap();
        fs::write(history, history_bytes).unwrap();
        fs::write(evidence, bytes).unwrap();
        assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 1);
        private(&s.fixed, SAMPLE);
        let retried = s.call(&s.input, &s.approval, "test.retry", retry);
        let data = &retried["data"];
        assert_eq!(
            data["supervised_input_id"], started["supervised_input_id"],
            "{retried}"
        );
        assert_eq!(data["proof"], "retry");
        assert_eq!(data["readiness_eligible"], false);
        let final_status = s.execute(probe, data, || {}, true);
        assert_eq!(final_status["origin_run_id"], started["run_id"]);
        assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 2);
        // A later run owns the current directory and has a different binding.
        // Retrying the first one must still use its own retained identity.
        let other = s.call(&different, &s.approval, "test.start", json!({}));
        let other = &other["data"];
        assert_ne!(other["supervised_input_id"], started["supervised_input_id"]);
        s.execute(probe, other, || {}, true);
        fs::write(s.world.worktree.join("NOTES.md"), "source edit").unwrap();
        let retry = json!({"run_id":started["run_id"],"check":"reader"});
        let fresh = s.call(&s.input, &s.approval, "test.retry", retry);
        let data = &fresh["data"];
        assert_eq!(
            data["supervised_input_id"], started["supervised_input_id"],
            "{fresh}"
        );
        assert_eq!(data["fresh_from_run_id"], started["run_id"]);
        assert_eq!(data["proof"], "selected");
        assert_eq!(data["readiness_eligible"], false);
        s.execute(probe, data, || {}, true);
        let history = s
            .world
            .lifecycle
            .history(
                serde_json::from_value(json!({"path":s.world.worktree,"limit":5})).unwrap(),
                &s.world.caller,
            )
            .unwrap();
        assert_eq!(history.runs.len(), 4);
        for row in &history.runs {
            let expected = if row.run_id == other["run_id"] {
                other
            } else {
                &started
            };
            assert_eq!(
                row.supervised_input_id.as_deref(),
                expected["supervised_input_id"].as_str()
            );
        }
    })
}

#[test]
fn operator_proof_cannot_be_a_json_assertion_a_repository_file_or_a_writable_handle() {
    exercise(|s, _| {
        let absent = cli(
            &s.world,
            "test.start",
            json!({"test":"suite","supervised_check":"reader","wait_for_slot":false}),
        )
        .wait_with_output()
        .unwrap();
        assert!(!absent.status.success());
        let unauthenticated = s
            .world
            .start_selection(
                json!({"test":"suite","supervised_check":"reader","wait_for_slot":false}),
            )
            .unwrap_err();
        assert_eq!(
            unauthenticated.code,
            devcoordinator2_api::ErrorCode::PermissionDenied
        );
        let unrelated = s.call(
            &s.input,
            &s.approval,
            "test.start",
            json!({"checks":["other"]}),
        );
        assert_eq!(unrelated["error"]["code"], "permission_denied");
        let stale = s.approval.with_file_name("stale");
        let text = fs::read_to_string(&s.approval).unwrap();
        private(
            &stale,
            text.replace(&digest(&s.config), &digest("another configuration")),
        );
        assert_eq!(
            s.call(&s.input, &stale, "test.start", json!({}))["error"]["code"],
            "permission_denied"
        );
        for launcher in ["cargo", "devcoordinator2-tooling"] {
            let cargo = s.program.with_file_name(launcher);
            fs::copy(&s.program, &cargo).unwrap();
            let wrapper = s.approval.with_file_name(format!("wrapper-{launcher}"));
            private(
                &wrapper,
                text.replace(s.program.to_str().unwrap(), cargo.to_str().unwrap()),
            );
            assert_eq!(
                s.call(&s.input, &wrapper, "test.start", json!({}))["error"]["code"],
                "permission_denied"
            );
        }
        let local = s.world.worktree.join("project-input");
        let project_grant = s.world.worktree.join("project-approval");
        private(&local, SAMPLE);
        private(&project_grant, fs::read(&s.approval).unwrap());
        for (input, approval) in [
            (&local, &s.approval),
            (&s.input, &project_grant),
            (&s.approval, &s.input),
            (&PathBuf::from("/dev/null"), &s.approval),
        ] {
            let reply = s.call(input, approval, "test.start", json!({}));
            assert_eq!(reply["error"]["code"], "permission_denied");
        }
        let other = s.input.with_file_name("different");
        private(&other, "wrong bytes");
        assert_eq!(
            s.call(&other, &s.approval, "test.start", json!({}))["error"]["code"],
            "permission_denied"
        );
        fs::set_permissions(&s.input, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            s.call(&s.input, &s.approval, "test.start", json!({}))["error"]["code"],
            "permission_denied"
        );
        let writable = File::options()
            .read(true)
            .write(true)
            .open(&s.input)
            .unwrap();
        fs::set_permissions(&s.input, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(
            !s.spawn(writable, &s.approval, "test.start", json!({}))
                .wait_with_output()
                .unwrap()
                .status
                .success()
        );
        let extra = s.input.with_file_name("alias");
        fs::hard_link(&s.input, extra).unwrap();
        assert_eq!(
            s.call(&s.input, &s.approval, "test.start", json!({}))["error"]["code"],
            "permission_denied"
        );
        assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 0);
        assert!(
            !s.world
                .worktree
                .join(".devcoordinator/test/current")
                .exists()
        );
    })
}

#[test]
fn lost_or_substituted_input_or_program_cannot_cross_the_capacity_wait() {
    for changed in ["input", "program", "approval", "environment"] {
        exercise(|s, probe| {
            private(&s.fixed, SAMPLE);
            let start = s.launch();
            let terminal = s.execute(
                probe,
                &start,
                || {
                    let target = match changed {
                        "input" => &s.input,
                        "program" => &s.program,
                        "approval" => &s.approval,
                        _ => {
                            let env = s.world.worktree.join(".devcoordinator/test/current/env");
                            fs::write(env, "PATH=/usr/bin\n").unwrap();
                            return;
                        }
                    };
                    let replacement = target.with_file_name("same-content");
                    fs::copy(target, &replacement).unwrap();
                    fs::rename(replacement, target).unwrap();
                },
                false,
            );
            let checks = terminal["checks"].as_array().unwrap();
            let reader = checks.iter().find(|row| row["name"] == "reader").unwrap();
            assert_ne!(reader["status"], "passed");
            assert!(reader["execution"]["started_at_epoch_ms"].is_null());
            assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 1);
        })
    }
}

#[test]
fn reconnect_keeps_the_original_descriptors_and_rejects_loss_before_admission() {
    for lose in [false, true] {
        let s = Subject::new();
        let probe = Probe::new(&s.world);
        let (stop, endpoint) = probe.serve(&s.world);
        let owner = s
            .world
            .start_selection(json!({"test":"suite","checks":["other"]}))
            .unwrap();
        let child = s.spawn(
            File::open(&s.input).unwrap(),
            &s.approval,
            "test.start",
            json!({"wait_for_slot":true,"deadline_at":deadline_after(time::Duration::seconds(60))}),
        );
        assert_eq!(probe.next("test.start")["supervised_check"], "reader");
        let wait = probe.next("test.wait");
        assert_eq!(wait["run_id"], owner.run_id);
        stop.send(true).unwrap();
        probe.runtime.block_on(endpoint).unwrap().unwrap();
        let (stop, endpoint) = probe.serve(&s.world);
        assert_eq!(probe.next("test.wait"), wait);
        if lose {
            fs::remove_file(&s.input).unwrap();
            private(&s.input, SAMPLE);
        }
        s.world.systemd.finish(&owner.unit);
        let output = child.wait_with_output().unwrap();
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        if lose {
            assert!(!output.status.success());
            assert_eq!(s.world.systemd.starts.load(Ordering::SeqCst), 1);
        } else {
            assert!(output.status.success(), "{response}");
            let launched = &response["data"];
            assert_ne!(launched["run_id"], owner.run_id);
            assert!(launched["supervised_input_id"].is_string());
            assert_eq!(s.launch()["run_id"], launched["run_id"]);
            s.world.systemd.finish(launched["unit"].as_str().unwrap());
            s.world.wait_status(TestStatus::Failed);
        }
        stop.send(true).unwrap();
        probe.runtime.block_on(endpoint).unwrap().unwrap();
    }
}
