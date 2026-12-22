//! The real v3 endpoint, native CLI, executor, project editor and PostgreSQL.
//! No copy, save or reopen ever targets a host user's profile.
use super::*;
use clap::Parser;
use devcoordinator2_control::{
    cli::{Cli, Invocation},
    control_plane::ControlPlane,
    daemon::{App, DaemonEndpoint},
    platform::HostClock,
    repository_config::load_test_spec,
    test_state::terminal_status,
};
use devcoordinator2_executor_core::{Cancellation, Executor, LocalPermitProvider, source_digest};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::block_in_place;

const CLI: &str = env!("CARGO_BIN_EXE_devcoordinator2");
const EDITOR: &str = env!("CARGO_BIN_EXE_devcoordinator2-local-project-fixture");
const RUN: &str = "t20261218T083303Z-8cb451";
const TARGET: &str = "dc2-disposable-notebook";
const RELEASE: &str = "v189ad23feb384a44";

#[path = "local_project/versioned.rs"]
mod versioned;

fn permissions(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Project {
    world: LifecycleWorld,
    home: PathBuf,
    project: PathBuf,
    editor: PathBuf,
    profile: PathBuf,
    out: PathBuf,
    plan: ExecutionPlan,
}

impl Project {
    // Opaque test inputs. None is a working program or a real credential.
    fn add_inputs(project: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let hidden = project.join(".design");
        fs::create_dir(&hidden).unwrap();
        permissions(&hidden, 0o700);
        for (name, data) in [
            (b"step.py".as_slice(), b"#!private-material\n".as_slice()),
            (b"checks.py", b"private-material"),
            (b".design/source.rs", b"private-material"),
            (b".design/.env", b""),
            (b".design/\xff.key", b"MZprivate-material"),
            (b"payload.exe", b"\x7fELFprivate-material"),
            (b"credentials.json", b"private-material"),
        ] {
            let path = project.join(std::ffi::OsStr::from_bytes(name));
            fs::write(&path, data).unwrap();
            permissions(&path, if name == b"step.py" { 0o700 } else { 0o600 });
        }
    }

    fn new() -> Self {
        Self::with_invocation(&["local-project", "observe"])
    }

    fn with_invocation(arguments: &[&str]) -> Self {
        let world = LifecycleWorld::new();
        let base = world._temporary.path();
        let home = base.join("disposable-owner");
        let project = home.join("private-material");
        let editor = base.join("verified-product");
        let profile = home.join(format!(
            ".config/devcoordinator2/local-project/{TARGET}.json"
        ));
        let out = world.worktree.join("public-proof");
        fs::create_dir_all(&project).unwrap();
        permissions(&project, 0o700);
        fs::write(
            project.join("notebook.txt"),
            b"dc2 disposable blank notebook\n",
        )
        .unwrap();
        permissions(&project.join("notebook.txt"), 0o600);
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        fs::copy(EDITOR, &editor).unwrap();
        permissions(&editor, 0o700);
        fs::create_dir(&out).unwrap();
        fs::write(world.worktree.join(".gitignore"), "public-proof/\n").unwrap();
        let mut command = vec![CLI];
        command.extend_from_slice(arguments);
        command.extend_from_slice(&["--target", TARGET, "--output", "public-proof"]);
        let parsed = Cli::try_parse_from(&command);
        if arguments.contains(&"--help") {
            assert_eq!(
                parsed.unwrap_err().kind(),
                clap::error::ErrorKind::DisplayHelp
            );
        } else {
            assert!(matches!(
                parsed.unwrap().into_invocation(),
                Ok(Invocation::ObserveProject { .. })
            ));
        }
        let command = serde_json::to_string(&command).unwrap();
        let definition = format!(
            r#"
schema = 2
[test.book]
[[test.book.check]]
name = "owner-open"
tier = "release"
command = {command}
retained_artifacts = [{{ name="book-proof", path="public-proof", max_bytes=65536 }}]
"#
        );
        fs::write(world.worktree.join(".devcoordinator.toml"), &definition).unwrap();
        let spec = load_test_spec(&world.worktree, Some("book")).unwrap();
        let mut checks = spec.checks;
        checks[0].cwd = ".".into();
        checks[0]
            .env
            .insert("HOME".into(), home.to_str().unwrap().into());
        checks[0]
            .env
            .insert("TOKIO_WORKER_THREADS".into(), "2".into());
        let registry = Registry::new(world.database.clone());
        let uid = world.caller.uid;
        let gid = world.caller.gid;
        let repo = registry.register(&world.worktree, uid, gid).unwrap();
        world.database.transaction(|tx| {
            tx.execute("INSERT INTO releases(release_id,repository_id,seq,name,kind,status,created_at,created_by,updated_at)
                VALUES($1,$2,1,'Book','preview','planned','2026-01-03T00:00:00Z','fixture','2026-01-03T00:00:00Z')",
                [RELEASE,&repo.repository_id])?;
            Ok(())
        }).unwrap();
        let prepared = TestRunStore
            .prepare(&world.worktree, RUN, uid, gid)
            .unwrap();
        let plan = ExecutionPlan {
            supervised_input: None,
            schema: Schema2,
            run_id: RUN.into(),
            test: "book".into(),
            worktree_root: world.worktree.to_string_lossy().into(),
            current_dir: prepared.current_path.to_string_lossy().into(),
            log_dir: prepared.log_path.to_string_lossy().into(),
            requested_tier: ValidationTier::Release,
            readiness_eligible: true,
            proof: ProofKind::Complete,
            selection: vec![],
            origin_run_id: None,
            reused: BTreeMap::new(),
            source_digest: source_digest(&world.worktree).unwrap(),
            config_digest: spec.config_digest,
            checks,
            case_selection: BTreeMap::new(),
            fixture_program: None,
            reused_qualifications: Default::default(),
            environment_files: BTreeMap::new(),
            postgres_databases: BTreeMap::new(),
            database_checks: Default::default(),
        };
        let row = initial_summary(
            RUN,
            "book",
            "2026-01-03T00:00:00Z",
            uid,
            "fixture",
            ProofKind::Complete,
            vec![],
            None,
            ValidationTier::Release,
        );
        TestRunStore
            .write_plan(&prepared.current, &plan, uid, gid)
            .unwrap();
        TestRunStore
            .write_summary(&prepared.current, &row, uid, gid)
            .unwrap();
        fs::write(out.join("completion.json"), serde_json::to_vec(&json!({
            "schema_version":1, "claim":"complete", "source_sha256":plan.source_digest, "config_sha256":plan.config_digest,
            "capabilities":[{"id":"owner-open","scope":"product","state":"real_e2e",
                "expected_result":"The owner opens the same saved notebook in a new product process",
                "evidence_refs":[format!("run/{RUN}/owner-open")]}]
        })).unwrap()).unwrap();
        let fixture = Self {
            world,
            home,
            project,
            editor,
            profile,
            out,
            plan,
        };
        fixture.set_profile(&fixture.project, &fixture.editor, RELEASE);
        fixture
    }

    fn set_profile(&self, project: &Path, client: &Path, release: &str) {
        fs::write(
            &self.profile,
            serde_json::to_vec(&json!({
                "version":1,"release_id":release,"project":project,"client":client,
                "source_root":self.world.worktree,
                "limitations":["owner-only","in-place","no-transfer","requires-local-client"]
            }))
            .unwrap(),
        )
        .unwrap();
        permissions(&self.profile, 0o600);
    }

    fn log_dir(&self) -> PathBuf {
        Path::new(&self.plan.log_dir).join("checks/owner-open/check")
    }

    async fn execute(&self, expect_save: bool) {
        self.observe(expect_save, expect_save).await;
    }

    async fn observe(&self, expect_pass: bool, expect_save: bool) {
        let report = Executor::new(
            self.plan.clone(),
            Arc::new(LocalPermitProvider::unbounded()),
            Cancellation::default(),
        )
        .unwrap()
        .run()
        .await
        .unwrap();
        if !expect_pass {
            assert!(report.checks[0].retained_artifacts.is_empty());
        }
        assert_eq!(
            report.status,
            if expect_pass {
                RunStatus::Passed
            } else {
                RunStatus::Failed
            },
            "governed observer exited with {:?}",
            report.checks[0].exit
        );
        assert_eq!(self.project.join("chapter.txt").exists(), expect_save);
        let mut summary = TestRunStore
            .read_current_summary(&self.world.worktree)
            .unwrap()
            .unwrap();
        summary.source_changed = Some(report.source_changed);
        terminal_status(
            &mut summary,
            if expect_pass {
                TestStatus::Passed
            } else {
                TestStatus::Failed
            },
            report.finished_at.clone().unwrap(),
            report.duration_seconds,
            report.checks[0].exit.code,
            None,
        );
        let current = TestRunStore
            .open_current(&self.world.worktree)
            .unwrap()
            .unwrap();
        TestRunStore
            .write_summary(
                &current,
                &summary,
                self.world.caller.uid,
                self.world.caller.gid,
            )
            .unwrap();
        TestRunStore
            .finish_log_finalization(&self.world.worktree, RUN)
            .unwrap();
    }

    async fn serve_project(
        &self,
    ) -> (
        Value,
        watch::Sender<bool>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let world = &self.world;
        let plane = block_in_place(|| {
            ControlPlane::with_adapters(
                world.config.clone(),
                world.database.clone(),
                Arc::new(|_: &devcoordinator2_control::access::RouteAccessSection| Ok(())),
                Arc::new(HostClock),
            )
            .unwrap()
        });
        let endpoint = DaemonEndpoint::bind(&world.config.socket_path)
            .await
            .unwrap();
        let app = Arc::new(
            App::with_executor(None, Arc::new(plane)).with_fixture_verifier(Path::new(CLI)),
        );
        let (stop, mut shutdown) = watch::channel(false);
        let server = tokio::spawn(async move { endpoint.serve(&mut shutdown, app).await });
        (self.request(), stop, server)
    }

    fn request(&self) -> Value {
        let manifest = fs::read(self.log_dir().join("evidence/retained-artifacts.json")).unwrap();
        json!({
            "release_id":RELEASE, "path":self.world.worktree, "run_id":RUN, "check":"owner-open",
            "artifact":"book-proof","manifest_sha256":lower_hex(&Sha256::digest(manifest)),
            "source_sha256":self.plan.source_digest,"kind":"local-project","target":TARGET,
            "completion_file":"completion.json","verification_file":"delivery.json"
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(CLI);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TOKIO_WORKER_THREADS", "2")
            .env("HOME", &self.home)
            .env("DEVCOORDINATOR2_SOCKET", &self.world.config.socket_path)
            .env("DEVCOORDINATOR2_INSTANCE_ENV", self.home.join("absent.env"))
            .current_dir(&self.world.worktree);
        cmd
    }

    async fn submit(&self, params: &Value, accepted: bool) -> Value {
        let request = self.home.join("request.json");
        fs::write(&request, serde_json::to_vec(params).unwrap()).unwrap();
        let out = self
            .command()
            .env(
                "DEVCOORDINATOR_WORK_CONTEXT",
                json!({
                    "version":1,"native_project_id":"fixture","thread_id":"fixture",
                    "operation_id":"deliver-owner-project"
                })
                .to_string(),
            )
            .args(["local-project", "deliver", "--params-file"])
            .arg(request)
            .output()
            .await
            .unwrap();
        assert!(
            out.stderr.is_empty(),
            "the verifier must not disclose product diagnostics"
        );
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            out.status.success(),
            accepted,
            "private verifier result code {:?}",
            data["error"]["code"]
        );
        assert_eq!(data["ok"], accepted);
        Self::assert_private(&out.stdout);
        data
    }

    fn assert_private(bytes: &[u8]) {
        let output = String::from_utf8_lossy(bytes);
        for secret in [
            "private-material",
            "disposable-owner",
            "notebook.txt",
            "chapter.txt",
            "square =",
            "verified-product",
            "dc2 disposable blank",
            "runtime-session",
            "private-branch",
            ".gitignore",
            "state.db",
            "session.log",
            "editor-workspace",
            "step.py",
            ".variant",
            ".session.py",
            ".design",
            "checks.py",
            "credentials.json",
            "payload.exe",
            "file_id",
            "nodes/item",
            "layout.bin",
            "uid:",
        ] {
            assert!(!output.contains(secret), "private input entered output");
        }
    }

    // Rewrite every public hash after inventing a different, internally
    // consistent challenge. The live owner must still refuse it.
    async fn forged_step_with_recomputed_hashes(&self) {
        let evidence = self.log_dir().join("evidence");
        let retained = evidence.join("retained/book-proof");
        let paths = [
            retained.join("project.json"),
            retained.join("delivery.json"),
            evidence.join("retained-artifacts.json"),
            Path::new(&self.plan.current_dir).join("check-report.json"),
        ];
        let original = paths.each_ref().map(|path| fs::read(path).unwrap());
        let [mut proof, mut verification, mut manifest, mut report] = original
            .each_ref()
            .map(|bytes| serde_json::from_slice::<Value>(bytes).unwrap());
        let version = proof["version"].as_u64().unwrap();
        let step = &mut proof["steps"][0];
        let challenge = "e".repeat(64);
        step["challenge"] = json!(challenge);
        step["response_sha256"] = json!(lower_hex(&Sha256::digest(format!(
            "devcoordinator2-open-v{version}\0save\0{challenge}{}",
            step["generation_sha256"].as_str().unwrap()
        ))));
        let bytes = serde_json::to_vec(&proof).unwrap();
        verification["observed_sha256"] = json!(lower_hex(&Sha256::digest(&bytes)));
        fs::write(&paths[0], bytes).unwrap();
        fs::write(&paths[1], serde_json::to_vec(&verification).unwrap()).unwrap();
        let tree = &mut manifest["artifacts"][0];
        let mut digest = Sha256::new();
        digest.update(b"devcoordinator2-retained-artifact-tree-v1\0");
        let mut total = 0;
        for entry in tree["entries"].as_array_mut().unwrap() {
            let name = entry["path"].as_str().unwrap().to_owned();
            let bytes = fs::read(retained.join(&name)).unwrap();
            let hash = lower_hex(&Sha256::digest(&bytes));
            digest.update(format!("{name}\0{}\0{hash}\0", bytes.len()));
            entry["size"] = json!(bytes.len());
            entry["sha256"] = json!(hash);
            total += bytes.len();
        }
        tree["size"] = json!(total);
        tree["sha256"] = json!(lower_hex(&digest.finalize()));
        for key in ["size", "sha256"] {
            report["checks"][0]["retained_artifacts"][0][key] = tree[key].clone();
        }
        fs::write(&paths[2], serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(&paths[3], serde_json::to_vec(&report).unwrap()).unwrap();
        self.submit(&self.request(), false).await;
        for (path, bytes) in paths.iter().zip(original) {
            fs::write(path, bytes).unwrap();
        }
    }

    fn count(&self) -> i64 {
        block_in_place(|| {
            self.world
                .database
                .read(|c| {
                    Ok(
                        c.query_row("SELECT count(*) FROM release_evidence", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    )
                })
                .unwrap()
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_saves_and_reopens_one_generation_before_qualified_delivery() {
    let fixture = block_in_place(Project::new);
    Project::add_inputs(&fixture.project);
    fixture.execute(true).await;
    let world = &fixture.world;
    let (params, stop, server) = fixture.serve_project().await;
    let retained = fixture.log_dir().join("evidence/retained/book-proof");
    let bytes = fs::read(retained.join("project.json")).unwrap();
    Project::assert_private(&bytes);
    let proof: Value = serde_json::from_slice(&bytes).unwrap();
    let steps = proof["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    for (phase, step) in ["save", "open", "cold_open"].into_iter().zip(steps) {
        assert_eq!(step["phase"], phase);
        assert!(step.get("pid").is_none());
        assert_eq!(
            step["generation_sha256"],
            proof["generation"]["generation_sha256"]
        );
    }
    assert_eq!(
        steps
            .iter()
            .map(|s| s["challenge"].as_str().unwrap())
            .collect::<HashSet<_>>()
            .len(),
        3
    );
    for name in ["delivery.json", "completion.json"] {
        Project::assert_private(&fs::read(retained.join(name)).unwrap());
    }
    for stream in ["stdout.log", "stderr.log"] {
        Project::assert_private(&fs::read(fixture.log_dir().join(stream)).unwrap());
    }
    assert_eq!(proof["generation"]["files"], 9);
    // A generic invocation, even by the same UID and CLI, cannot assert a live open.
    let ordinary = fixture
        .command()
        .args([
            "call",
            "release.deliver_evidence",
            "--params",
            &params.to_string(),
        ])
        .output()
        .await
        .unwrap();
    assert!(!ordinary.status.success());
    Project::assert_private(&ordinary.stdout);
    // The local peer must be the current native verifier, even when both
    // processes have the same uid and the request uses its reserved prefix.
    let foreign = fixture.home.join("never-register");
    fs::create_dir(&foreign).unwrap();
    assert!(
        Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &fixture.home)
            .current_dir(&foreign)
            .args(["init", "--quiet"])
            .status()
            .await
            .unwrap()
            .success()
    );
    let registered = block_in_place(|| world.registration_counts());
    for path in [&world.worktree, &foreign] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut peer = tokio::net::UnixStream::connect(&world.config.socket_path)
            .await
            .unwrap();
        let id = format!("local-project-{}", "c".repeat(64));
        let mut request = json!({"protocol":3,"client":{"kind":"other","work":{
            "version":1,"native_project_id":"fixture","thread_id":"fixture","operation_id":"fixture"
        }},"id":id,
            "operation":"release.deliver_evidence","params":params});
        request["params"]["path"] = json!(path);
        peer.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        peer.shutdown().await.unwrap();
        let mut bytes = vec![];
        peer.take(8192).read_to_end(&mut bytes).await.unwrap();
        Project::assert_private(&bytes);
        let answer = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(answer["id"], id);
        assert_eq!(answer["ok"], false);
        assert!(answer.get("local_project_challenge").is_none());
        assert_eq!(block_in_place(|| world.registration_counts()), registered);
    }
    let update_owner = |owner: u32| {
        block_in_place(|| {
            world
                .database
                .transaction(|tx| {
                    assert_eq!(
                        tx.execute(
                            "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id =
                                (SELECT repository_id FROM releases WHERE release_id=$2)",
                            devcoordinator2_control::database::params![owner, RELEASE]
                        )?,
                        1
                    );
                    Ok(())
                })
                .unwrap()
        })
    };
    update_owner(world.caller.uid + 1);
    fixture.submit(&params, false).await;
    update_owner(world.caller.uid);
    let mut invalid = params.clone();
    invalid["manifest_sha256"] = json!("c".repeat(64));
    fixture.submit(&invalid, false).await;
    let mut invalid = params.clone();
    invalid["source_sha256"] = json!("a".repeat(64));
    fixture.submit(&invalid, false).await;
    let current = Path::new(&fixture.plan.current_dir);
    for (name, pointer, replacement) in [
        ("summary.json", "/readiness_eligible", json!(false)),
        ("summary.json", "/caller_uid", json!(world.caller.uid + 1)),
        ("summary.json", "/source_changed", json!(true)),
        (
            "check-plan.json",
            "/checks/0/command/0",
            json!("/usr/bin/true"),
        ),
        (
            "check-report.json",
            "/checks/0/retained_artifacts/0/sha256",
            json!("a".repeat(64)),
        ),
        ("check-report.json", "/source_changed", json!(true)),
    ] {
        let path = current.join(name);
        let original = fs::read(&path).unwrap();
        let mut document: Value = serde_json::from_slice(&original).unwrap();
        *document.pointer_mut(pointer).unwrap() = replacement;
        fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        fixture.submit(&params, false).await;
        fs::write(&path, original).unwrap();
    }
    let stale = world.worktree.join("new-source.txt");
    fs::write(&stale, "changed").unwrap();
    fixture.submit(&params, false).await;
    fs::remove_file(stale).unwrap();
    let copied = fixture.home.join("different-directory");
    fs::create_dir(&copied).unwrap();
    permissions(&copied, 0o700);
    Project::add_inputs(&copied);
    for name in ["notebook.txt", "chapter.txt"] {
        fs::copy(fixture.project.join(name), copied.join(name)).unwrap();
    }
    fixture.set_profile(&copied, &fixture.editor, RELEASE);
    fixture.submit(&params, false).await;
    let link = fixture.home.join("redirect");
    symlink(&fixture.project, &link).unwrap();
    fixture.set_profile(&link, &fixture.editor, RELEASE);
    fixture.submit(&params, false).await;
    fixture.set_profile(&fixture.project, &fixture.editor, RELEASE);
    assert_eq!(fixture.count(), 0);

    // Test while a valid delivery can still be accepted, otherwise
    // release status would mask a forged observation.
    fixture.forged_step_with_recomputed_hashes().await;
    assert_eq!(fixture.count(), 0);
    let attribution = || {
        block_in_place(|| {
            world
                .database
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT count(*) FROM codex_usage_operation_contexts c
            JOIN releases r ON r.repository_id=c.repository_id
            WHERE r.release_id=$1 AND c.operation_id='deliver-owner-project' AND NOT c.rejected",
                        [RELEASE],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .unwrap()
        })
    };
    assert_eq!(attribution(), 0);
    let result = fixture.submit(&params, true).await;
    let receipt = &result["data"];
    assert_eq!(attribution(), 1);
    assert_eq!(receipt["qualified"], true);
    assert_eq!(receipt["delivered_at_ms"], steps[2]["at_ms"]);
    assert_eq!(receipt["access"], "local-project://in-place");
    assert_eq!(receipt["completion_claim"], "complete");
    let lookup = fixture
        .command()
        .args([
            "call",
            "release.evidence",
            "--params",
            &json!({"reference":receipt["receipt_id"]}).to_string(),
        ])
        .output()
        .await
        .unwrap();
    assert!(lookup.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&lookup.stdout).unwrap()["data"],
        *receipt
    );
    assert_eq!(fixture.submit(&params, true).await["data"], *receipt);
    assert_eq!(fixture.count(), 1);

    // Replacing the same named file invalidates the historical delivery even
    // when an editor restores the original content, size and modification time.
    let file = fixture.project.join("step.py");
    let original = fs::read(&file).unwrap();
    let timestamp = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, b"altered in place").unwrap();
    fixture.submit(&params, false).await;
    fs::write(&file, &original).unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    fixture.submit(&params, false).await;
    assert_eq!(fixture.count(), 1);
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_summary_and_matching_environment_do_not_authorize_an_ungoverned_save() {
    let p = block_in_place(Project::new);
    let output = p
        .command()
        .env("DEVCOORDINATOR_RUN_ID", RUN)
        .env("DEVCOORDINATOR_CHECK_NAME", "owner-open")
        .env("DEVCOORDINATOR_EVIDENCE_DIR", p.log_dir().join("evidence"))
        .args([
            "local-project",
            "observe",
            "--target",
            TARGET,
            "--output",
            "public-proof",
        ])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    Project::assert_private(&output.stdout);
    assert!(!p.project.join("chapter.txt").exists());
    assert!(!p.out.join("project.json").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_client_helpers_leave_with_the_refused_or_interrupted_check() {
    use devcoordinator2_executor_protocol::LeafStatus;
    use rustix::fs::{FlockOperation, flock};
    let mut survivors = Vec::new();
    for (case, marker) in [
        ("interrupted", "dc2 disposable interrupted notebook\n"),
        (
            "invalid response",
            "dc2 disposable invalid reply notebook\n",
        ),
        ("lingering", "dc2 disposable lingering notebook\n"),
    ] {
        let interrupt = case == "interrupted";
        let p = block_in_place(Project::new);
        let notebook = p.project.join("notebook.txt");
        fs::write(&notebook, marker).unwrap();
        let handle = fs::File::open(notebook).unwrap();
        let cancellation = Cancellation::default();
        let executor = Executor::new(
            p.plan.clone(),
            Arc::new(LocalPermitProvider::unbounded()),
            cancellation.clone(),
        )
        .unwrap();
        let task = tokio::spawn(executor.run());
        tokio::time::timeout(Duration::from_secs(15), async {
            while !p.project.join("ready").exists() {
                assert!(!task.is_finished(), "disposable editor did not start");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        if interrupt {
            cancellation.cancel();
        }
        let report = task.await.unwrap().unwrap();
        let unlocked = || flock(&handle, FlockOperation::NonBlockingLockExclusive).is_ok();
        if !unlocked() {
            survivors.push(case);
            // Release the bounded fixture even when the regression reproduces.
            fs::File::create_new(p.project.join("finish")).unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while !unlocked() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        assert_eq!(report.status, RunStatus::Failed);
        assert_eq!(
            report.checks[0].status,
            if interrupt {
                LeafStatus::Cancelled
            } else {
                LeafStatus::Failed
            }
        );
        assert!(report.checks[0].retained_artifacts.is_empty());
        assert!(!p.out.join("project.json").exists());
        if case == "lingering" {
            assert!(p.project.join("chapter.txt").exists());
            assert!(!p.project.join("unexpected-reopen").exists());
        }
    }
    assert!(
        survivors.is_empty(),
        "a client helper still has the notebook open after {survivors:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsafe_or_unrelated_input_refuses_before_launching_the_product() {
    // Help exits successfully without performing an observation. Preexisting
    // private files can have the same names as the three public results.
    let help = block_in_place(|| Project::with_invocation(&["local-project", "observe", "--help"]));
    help.set_profile(&help.out, &help.editor, RELEASE);
    for name in ["delivery.json", "project.json"] {
        fs::write(help.out.join(name), b"disposable private data").unwrap();
    }
    help.execute(false).await;
    assert!(!help.log_dir().join("evidence/retained/book-proof").exists());
    assert_eq!(help.count(), 0);

    for case in [
        "overlap-client",
        "overlap-between",
        "unbound",
        "foreign",
        "credential-client",
        "hardlink",
        "wrong-release",
        "overlap",
        "link",
        "special",
        "host",
        "stale-completion",
        "profile",
        "adapter",
    ] {
        let p = block_in_place(|| match case {
            "overlap-client" => {
                Project::with_invocation(&["--client", "codex", "local-project", "observe"])
            }
            "overlap-between" => Project::with_invocation(&[
                "--format=json",
                "--session",
                "local-project",
                "local-project",
                "--effort=max",
                "--model",
                "observe",
                "observe",
            ]),
            _ => Project::new(),
        });
        match case {
            "unbound" | "foreign" | "wrong-release" => {
                let mut profile: Value =
                    serde_json::from_slice(&fs::read(&p.profile).unwrap()).unwrap();
                if case == "unbound" {
                    profile.as_object_mut().unwrap().remove("source_root");
                } else if case == "foreign" {
                    let other = p.home.join("different-source");
                    fs::create_dir(&other).unwrap();
                    profile["source_root"] = json!(other);
                } else {
                    profile["release_id"] = json!("this/is/not/an/id");
                }
                fs::write(&p.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
            }
            "credential-client" => {
                let protected = p.home.join(".ssh");
                fs::create_dir(&protected).unwrap();
                let client = protected.join("editor");
                fs::copy(&p.editor, &client).unwrap();
                p.set_profile(&p.project, &client, RELEASE);
            }
            "hardlink" => fs::hard_link(&p.profile, p.project.join("profile-link.txt")).unwrap(),
            "link" => symlink(&p.profile, p.project.join("unexpected.txt")).unwrap(),
            "special" => {
                let _socket =
                    std::os::unix::net::UnixListener::bind(p.project.join(".socket")).unwrap();
            }
            "host" => permissions(&p.project, 0o755),
            "overlap" | "overlap-client" | "overlap-between" => {
                p.set_profile(&p.out, &p.editor, RELEASE);
                fs::write(
                    p.out.join("must-not-retain.txt"),
                    b"disposable private data",
                )
                .unwrap();
            }
            "stale-completion" => {
                let file = p.out.join("completion.json");
                let input = fs::read_to_string(&file).unwrap().replace(RUN, "wrong-run");
                fs::write(&file, input).unwrap();
            }
            "profile" => permissions(&p.profile, 0o644),
            "adapter" => {
                let client = p.project.join("editor");
                fs::copy(&p.editor, &client).unwrap();
                p.set_profile(&p.project, &client, RELEASE);
            }
            _ => unreachable!(),
        }
        p.execute(false).await;
        assert!(!p.out.join("project.json").exists());
        assert!(!p.out.join("delivery.json").exists());
        let retained = p.log_dir().join("evidence/retained/book-proof");
        assert!(!retained.join("must-not-retain.txt").exists());
        assert!(!retained.exists());
        assert_eq!(p.count(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_proof_survives_the_next_check_but_never_a_new_source_or_report() {
    let fixture = block_in_place(Project::new);
    Project::add_inputs(&fixture.project);
    fixture.execute(true).await;
    let world = &fixture.world;
    let (params, stop, server) = fixture.serve_project().await;
    let (uid, gid) = (world.caller.uid, world.caller.gid);
    let next_id = "t20261218T083413Z-4be247";
    let next = TestRunStore
        .prepare(&world.worktree, next_id, uid, gid)
        .unwrap();
    let mut later = fixture.plan.clone();
    later.run_id = next_id.to_owned();
    later.log_dir = next.log_path.to_string_lossy().into();
    let row = initial_summary(
        next_id,
        "book",
        "2026-12-18T08:34:13Z",
        uid,
        "fixture",
        ProofKind::Complete,
        vec![],
        None,
        ValidationTier::Release,
    );
    TestRunStore
        .write_plan(&next.current, &later, uid, gid)
        .unwrap();
    TestRunStore
        .write_summary(&next.current, &row, uid, gid)
        .unwrap();
    assert!(next.current_path.join("scratch").exists());
    let saved = Path::new(&fixture.plan.log_dir).join("executor/run-proof/check-report.json");
    let bytes = fs::read(&saved).unwrap();
    fs::write(&saved, b"{}").unwrap();
    fixture.submit(&params, false).await;
    fs::write(&saved, bytes).unwrap();
    let changed = world.worktree.join("changed.txt");
    fs::write(&changed, "new source").unwrap();
    fixture.submit(&params, false).await;
    fs::remove_file(changed).unwrap();
    assert_eq!(
        fixture.submit(&params, true).await["data"]["qualified"],
        true
    );
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}
