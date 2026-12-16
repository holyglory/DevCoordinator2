//! Run against the two current native binaries before the separate source move.
use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};

struct Probe {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Probe {
    fn start(fixture: &Fixture) -> Result<Self, String> {
        fixture.verify_service_isolation()?;
        let pid = fixture
            .systemctl(&[
                "show",
                "--property=MainPID",
                "--value",
                &fixture.layout.edge_unit,
            ])?
            .stdout
            .trim()
            .parse::<u32>()
            .map_err(|_| "fixture edge PID is unavailable")?;
        let network = std::fs::read_link(format!("/proc/{pid}/ns/net"))
            .map_err(|_| "fixture edge namespace is unavailable")?;
        if network
            == std::fs::read_link("/proc/self/ns/net")
                .map_err(|_| "fixture network is unavailable")?
        {
            return Err("refusing to start a route fixture in the host network".into());
        }
        let secret = fixture.input.work_root.join("etc/edge/session.secret");
        let meta = secret
            .symlink_metadata()
            .map_err(|_| "fixture edge credential missing")?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o777 != 0o600 || meta.len() != 64 {
            return Err("fixture edge credential is not the expected private file".into());
        }
        let secret =
            std::fs::read_to_string(secret).map_err(|_| "fixture edge credential unavailable")?;
        // Never put cookies or the generated fixture secret in a command or log.
        let mut child = Command::new("/usr/bin/nsenter")
            .args([
                "--target",
                &pid.to_string(),
                "--net",
                "--",
                "/usr/bin/setpriv",
            ])
            .arg(format!("--reuid={}", fixture.input.caller_uid))
            .arg(format!("--regid={}", fixture.input.caller_gid))
            .args([
                "--clear-groups",
                "--no-new-privs",
                "--",
                "/usr/bin/node",
                "--input-type=module",
                "--eval",
            ])
            .arg(concat!(
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../edge/lib/session.mjs"
                )),
                "\n",
                include_str!("edge_probe.mjs")
            ))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "cannot start the isolated protected-route fixture")?;
        let output = BufReader::new(child.stdout.take().ok_or("missing route fixture output")?);
        let mut probe = Self { child, output };
        let config = serde_json::json!({"secret":secret,"revision":format!("git:{}",fixture.prior.source_commit),"network":network});
        writeln!(
            probe
                .child
                .stdin
                .as_mut()
                .ok_or("missing route fixture input")?,
            "{config}"
        )
        .map_err(|_| "cannot initialize the isolated route fixture")?;
        if probe.line()?.trim() != "ready" {
            return Err("the prior protected route did not serve its authorized session, denial, sign-in or pinned Console".into());
        }
        Ok(probe)
    }

    fn line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        (&mut self.output)
            .take(4096)
            .read_line(&mut line)
            .map_err(|_| "route fixture output is unavailable")?;
        Ok(line)
    }

    fn finish(mut self, evidence: &Path, delayed: bool) -> Result<(), String> {
        drop(self.child.stdin.take());
        let line = self.line()?;
        let status = self
            .child
            .wait()
            .map_err(|_| "route fixture did not exit")?;
        let result: Value = serde_json::from_str(&line).map_err(
            |_| "protected route, authorization or prior source failed during native verification",
        )?;
        if !status.success()
            || result["samples"].as_u64().unwrap_or_default() == 0
            || result["authorized"] != 200
            || result["noGrant"] != 403
            || result["anonymous"] != 302
            || delayed
                && (result["samples"].as_u64().unwrap_or_default() < 5
                    || result["elapsedMs"].as_u64().unwrap_or_default() < 3000
                    || result["longestGapMs"].as_u64().is_none_or(|ms| ms >= 1500))
        {
            return Err("insufficient protected requests during the delayed backup check".into());
        }
        write(evidence, line.as_bytes(), 0o600)
    }
}

/// All commands still reach the real host adapter and retain their real output.
/// Hold the source verifier's reply inside the frozen window, then simulate
/// one lost property reply while the old gateway continues serving traffic.
struct Monitored {
    runner: Arc<Recorder>,
    transaction: PathBuf,
    evidence: PathBuf,
    probe: Mutex<Option<Probe>>,
    cancel: bool,
    delayed: AtomicBool,
    guard_timeout: AtomicBool,
}

impl Monitored {
    fn finish(&self) -> Result<(), String> {
        self.probe
            .lock()
            .map_err(|_| "route probe not available")?
            .take()
            .ok_or("route probe already ended")?
            .finish(&self.evidence, true)
    }
}

impl CommandRunner for Monitored {
    fn run(&self, command: &CommandRequest) -> Result<install::CommandOutput, String> {
        let response = self.runner.run(command)?;
        if !self.cancel
            && self.delayed.load(Ordering::SeqCst)
            && command.program == Path::new("/usr/bin/busctl")
            && command
                .args
                .get(1)
                .is_some_and(|verb| verb == "get-property")
            && command
                .args
                .last()
                .is_some_and(|name| name == "DropInPaths")
            && response.success
            && !response.stdout_truncated
            && !response.stderr_truncated
            && !self.guard_timeout.swap(true, Ordering::SeqCst)
        {
            return Ok(install::CommandOutput {
                success: false,
                stdout: String::new(),
                stderr: "Failed to get property DropInPaths on interface org.freedesktop.systemd1.Unit: Connection timed out\n".into(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }
        if response.success && command.args.first().is_some_and(|arg| arg == "--mode") {
            let report = |name: &str| {
                command.args.windows(2).any(|pair| {
                    pair[0] == "--report" && Path::new(&pair[1]) == self.transaction.join(name)
                })
            };
            if report("source-native-backup-verified.json") {
                std::thread::sleep(Duration::from_secs(3));
                self.delayed.store(true, Ordering::SeqCst);
                if self.cancel {
                    let dir =
                        File::open(&self.transaction).map_err(|_| "fixture transaction missing")?;
                    unix_fs::renameat_with(
                        &dir,
                        native_window::AVAILABLE,
                        &dir,
                        native_window::REQUESTED,
                        unix_fs::RenameFlags::NOREPLACE,
                    )
                    .map_err(|_| "the native cancellation window was unavailable")?;
                }
            } else if report("native-candidate-restart-verified.json") {
                self.finish()?;
            }
        }
        Ok(response)
    }

    fn source_catalog(&self, command: &CommandRequest) -> Result<install::CommandOutput, String> {
        self.runner.source_catalog(command)
    }
}

impl Fixture {
    fn publish_probe_route(&self, install_route: bool) -> Result<(), String> {
        let db =
            devcoordinator2_control::database::Database::connect_existing(&self.native_config()?)
                .map_err(|_| "cannot open the synthetic route authority")?;
        let repository = self.repository_id.clone();
        db.transaction(|tx| {
            if install_route {
                tx.execute("INSERT INTO observed_deployments(observed_deployment_id,repository_id,name,native_project,state,health,source,evidence_json,observed_at,imported_at) VALUES('ofrozenfixture',$1,'Protected test','native-fixture','running','healthy','fixture','{}','t','t')",[&repository])?;
                tx.execute("INSERT INTO observed_routes(domain,observed_deployment_id,component,port,public,evidence_json,observed_at) VALUES('protected','ofrozenfixture','web',39127,0,'{}','t')",[])?;
                tx.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES ('ufrozenfixture','viewer@fixture.invalid',0,'t','fixture')",[])?;
                tx.execute("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('ufrozenfixture','ofrozenfixture','viewer','t','fixture')",[])?;
            } else {
                tx.execute("DELETE FROM grants WHERE user_id='ufrozenfixture' AND deployment_id='ofrozenfixture'",[])?;
                tx.execute("DELETE FROM observed_routes WHERE observed_deployment_id='ofrozenfixture'",[])?;
                tx.execute("DELETE FROM observed_deployments WHERE observed_deployment_id='ofrozenfixture' AND repository_id=$1",[&repository])?;
                tx.execute("DELETE FROM users WHERE user_id='ufrozenfixture' AND email='viewer@fixture.invalid'",[])?;
            }
            Ok(())
        }).map_err(|_|"cannot configure the synthetic protected route")?;
        let publisher = devcoordinator2_control::routes::RouteFilePublisher::new(
            db,
            self.input.work_root.join("state/public/routes.json"),
            "fixture.invalid".into(),
        );
        publisher.publish_current().map_err(|e| e.message)?;
        publisher
            .wait_for_edge(&self.layout.edge_state_dir)
            .map_err(|e| e.message)
    }

    pub(super) fn exercise_native_availability(&self, report: &mut Report) -> Result<(), String> {
        self.publish_probe_route(true)?;
        let prior = self.native_state()?;
        let history = self.decision_history()?;
        for (cancel, name) in [(true, "native-cancel"), (false, "native-guarded-switch")] {
            let mut config = self.layout.clone();
            config.transaction_dir = self.input.work_root.join("cutover").join(name);
            let watched = Arc::new(Monitored {
                runner: self.runner.clone(),
                transaction: config.transaction_dir.clone(),
                evidence: self.artifacts.join(format!("{name}-requests.json")),
                probe: Mutex::new(Some(Probe::start(self)?)),
                cancel,
                delayed: AtomicBool::new(false),
                guard_timeout: AtomicBool::new(false),
            });
            let mut host =
                HostCutover::new_owned_checked(config.clone(), watched.clone(), (0, 0), true)?;
            host.rehearsal_fail_edge_start = !cancel;
            let edge_before = self.native_edge_log()?;
            let refusal = activate(&mut host)
                .err()
                .ok_or("expected a safe native refusal")?;
            if !watched.delayed.load(Ordering::SeqCst) {
                return Err(format!(
                    "native upgrade did not reach protected backup verification: {refusal}"
                ));
            }
            let snapshot = read_snapshot(&config.transaction_dir, 0)?;
            if cancel {
                watched.finish()?;
                if !refusal.contains("cancelled before migration")
                    || snapshot.status != "recovered"
                    || !snapshot.backup_sha256.is_empty()
                    || config
                        .transaction_dir
                        .join("native-candidate-restored.json")
                        .exists()
                {
                    return Err(format!(
                        "native cancellation passed the safe recovery boundary: {refusal}"
                    ));
                }
            } else {
                self.verify_native_edge_failure(&edge_before, &refusal)?;
                let rollback = finalize::private(
                    &config
                        .transaction_dir
                        .join("native-source-rollback-verified.json"),
                    0,
                )?;
                if !watched.guard_timeout.load(Ordering::SeqCst)
                    || snapshot.status != "rolled_back"
                    || !watched.evidence.is_file()
                    || rollback["verified"] != true
                {
                    return Err(format!(
                        "protected native rollback did not reach the injected switch failure: {refusal}"
                    ));
                }
            }
            self.wait_ping(3, &self.prior.source_commit)?;
            self.edge_ping(3, &self.prior.source_commit)?;
            Probe::start(self)?
                .finish(&self.artifacts.join(format!("{name}-restored.json")), false)?;
            if self.native_state()? != prior || self.decision_history()? != history {
                return Err("native cancellation or rollback changed the original authority, source or accepted history".into());
            }
        }
        self.publish_probe_route(false)?;
        report.checks.push("protected_routes_serve_during_native_backup_verification_cancellation_and_guarded_retry".into());
        report.checks.push(
            "native_guard_recovers_one_lost_systemd_read_while_protected_routes_serve".into(),
        );
        Ok(())
    }
}
