//! Real miniature Git projects, real editor processes and a local delivery peer.
use super::*;
use std::os::unix::fs::MetadataExt;

impl Project {
    fn git(&self, args: &[&str]) -> Vec<u8> {
        Self::git_at(&self.project, args)
    }

    fn git_at(root: &Path, args: &[&str]) -> Vec<u8> {
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", "umask 077; exec /usr/bin/git \"$@\"", "fixture-git"])
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "maintenance.auto=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    }

    fn versioned() -> Self {
        let fixture = Self::new();
        fs::write(
            fixture.project.join("notebook.txt"),
            b"dc2 disposable versioned notebook\n",
        )
        .unwrap();
        fs::write(
            fixture.project.join(".gitignore"),
            ".local/\n.cache/\n__pycache__/\n",
        )
        .unwrap();
        fixture.git(&["init", "--initial-branch=private-branch", "."]);
        permissions(&fixture.project.join(".gitignore"), 0o600);
        let directory = |path: &Path| {
            let m = path.metadata().unwrap();
            json!({"path":path, "file_id":[m.dev(),m.ino()], "created":m.created().ok()})
        };
        let registration = json!([
            directory(fixture.project.parent().unwrap()),
            {"root":directory(&fixture.project), "repo":directory(&fixture.project.join(".git"))}
        ]);
        fs::write(
            fixture.project.join(".git/editor-workspace.json"),
            serde_json::to_vec(&registration).unwrap(),
        )
        .unwrap();
        permissions(&fixture.project.join(".git/editor-workspace.json"), 0o600);
        for path in [
            "nodes/item/data.toml",
            "nodes.toml",
            "c/é.txt",
            "a-folder/x.txt",
        ] {
            let file = fixture.project.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            permissions(file.parent().unwrap(), 0o700);
            fs::write(&file, b"name = 'private-material'\n").unwrap();
            permissions(&file, 0o600);
        }
        permissions(&fixture.project.join("nodes"), 0o700);
        fixture.git(&["add", "--all", "--", "."]);
        fixture.git(&["commit", "-m", "New synthetic notebook"]);
        let mut profile: Value =
            serde_json::from_slice(&fs::read(&fixture.profile).unwrap()).unwrap();
        profile["version"] = json!(2);
        profile["runtime_files"] = json!([".local/session.log", ".cache/layout.bin"]);
        fs::write(&fixture.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
        fixture
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracked_save_and_cold_open_ignore_only_the_authorized_runtime_files() {
    let fixture = block_in_place(Project::versioned);
    Project::add_inputs(&fixture.project);
    fixture.git(&["rm", "--", ".gitignore"]);
    fixture.git(&["add", "--all", "--", "."]);
    fixture.git(&["commit", "-m", "Opaque design inputs"]);
    fs::write(fixture.project.join(".variant"), b"private-material").unwrap();
    permissions(&fixture.project.join(".variant"), 0o600);
    let mut profile: Value = serde_json::from_slice(&fs::read(&fixture.profile).unwrap()).unwrap();
    profile["runtime_files"] = json!([".local/session.log", ".cache/layout.bin", ".session.py"]);
    fs::write(&fixture.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
    let runtime = fixture.project.join(".local");
    fs::create_dir(&runtime).unwrap();
    permissions(&runtime, 0o700);
    fs::write(runtime.join("session.log"), b"\x7fELFprivate-material").unwrap();
    permissions(&runtime.join("session.log"), 0o700);
    let initial = fixture.git(&["rev-parse", "HEAD"]);
    fixture.execute(true).await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    assert_ne!(initial, head);
    assert_eq!(
        fixture.git(&["show", "HEAD:chapter.txt"]),
        b"fixture project v1\nsquare = 49\n"
    );
    let state = fixture.project.join(".local/session.log");
    assert_eq!(fs::read(&state).unwrap(), b"runtime-session cold_open");
    let retained = fixture.log_dir().join("evidence/retained/book-proof");
    let bytes = fs::read(retained.join("project.json")).unwrap();
    let proof: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(proof["version"], 2);
    assert_eq!(proof["generation"]["files"], 14);
    for (phase, step) in ["save", "open", "cold_open"]
        .into_iter()
        .zip(proof["steps"].as_array().unwrap())
    {
        assert_eq!(step["phase"], phase);
        assert_eq!(
            step["generation_sha256"],
            proof["generation"]["generation_sha256"]
        );
    }
    for path in ["project.json", "delivery.json", "completion.json"]
        .map(|f| retained.join(f))
        .into_iter()
        .chain(["stdout.log", "stderr.log"].map(|f| fixture.log_dir().join(f)))
    {
        let bytes = fs::read(path).unwrap();
        Project::assert_private(&bytes);
        assert!(
            !String::from_utf8_lossy(&bytes).contains(std::str::from_utf8(&head).unwrap().trim())
        );
    }
    let (params, stop, server) = fixture.serve_project().await;
    fixture.forged_step_with_recomputed_hashes().await;
    let stale = fixture.project.join(".cache/unreported");
    fs::write(&stale, "unexpected").unwrap();
    permissions(&stale, 0o600);
    fixture.submit(&params, false).await;
    fs::remove_file(stale).unwrap();
    // A different branch that points at the very same commit is still a
    // different registration. Restore it to check the original proof.
    fixture.git(&["branch", "-m", "other"]);
    fixture.submit(&params, false).await;
    fixture.git(&["branch", "-m", "private-branch"]);
    fs::write(&state, b"runtime-session next launch").unwrap();
    fs::write(fixture.project.join(".session.py"), b"#!private-material").unwrap();
    permissions(&fixture.project.join(".session.py"), 0o700);
    assert_eq!(fixture.count(), 0);
    let receipt = fixture.submit(&params, true).await;
    assert_eq!(receipt["data"]["qualified"], true);
    assert_eq!(
        receipt["data"]["delivered_at_ms"],
        proof["steps"][2]["at_ms"]
    );
    assert_eq!(fixture.count(), 1);
    fixture.git(&["commit", "--allow-empty", "-m", "Different generation"]);
    fixture.submit(&params, false).await;
    // Restore the exact branch tip in this disposable repository, then
    // replace its marker with identical bytes. The old proof cannot move.
    fixture.git(&[
        "update-ref",
        "HEAD",
        std::str::from_utf8(&head).unwrap().trim(),
    ]);
    fixture.submit(&params, true).await;
    let registration = fixture.project.join(".git/editor-workspace.json");
    let original = fs::read(&registration).unwrap();
    fs::remove_file(&registration).unwrap();
    fs::write(&registration, original).unwrap();
    permissions(&registration, 0o600);
    fixture.submit(&params, false).await;
    assert_eq!(fixture.count(), 1);
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ignored_working_state_can_be_saved_and_revalidated_at_the_same_commit() {
    let fixture = block_in_place(Project::versioned);
    fs::write(
        fixture.project.join("notebook.txt"),
        b"dc2 disposable working save\n",
    )
    .unwrap();
    fs::write(
        fixture.project.join(".gitignore"),
        ".local/\n.cache/\nchapter.txt\n",
    )
    .unwrap();
    fixture.git(&["commit", "-am", "Prepare a working-state save"]);
    let before = fixture.git(&["rev-parse", "HEAD"]);
    fixture.execute(true).await;
    assert_eq!(before, fixture.git(&["rev-parse", "HEAD"]));
    assert!(fixture.git(&["status", "--porcelain"]).is_empty());
    let (params, stop, server) = fixture.serve_project().await;
    fixture.submit(&params, true).await;
    fs::write(fixture.project.join("chapter.txt"), b"private-material-v2").unwrap();
    assert!(fixture.git(&["status", "--porcelain"]).is_empty());
    fixture.submit(&params, false).await;
    assert_eq!(fixture.count(), 1);
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacing_registration_during_an_open_invalidates_the_save() {
    let fixture = block_in_place(Project::versioned);
    let registration = fixture.project.join(".git/editor-workspace.json");
    let original = registration.metadata().unwrap().ino();
    fs::write(
        fixture.project.join("notebook.txt"),
        b"dc2 disposable replace registration\n",
    )
    .unwrap();
    fixture.git(&["commit", "-m", "Set up example", "--", "notebook.txt"]);
    fixture.observe(false, true).await;
    assert_ne!(original, registration.metadata().unwrap().ino());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_private_inventory_stays_private_and_never_launches_the_editor() {
    for case in [
        "strict-with-list",
        "strict-null-list",
        "missing-list",
        "null-list",
        "profile-mode",
        "glob",
        "parent",
        "alias",
        "git-runtime",
        "empty-segment",
        "directory-grant",
        "file-as-parent",
        "tracked-runtime",
        "link",
        "hardlink",
        "other-workspace",
        "invalid-json",
        "git-link",
        "metadata-link",
        "hook",
        "config",
        "lock",
        "alternates",
        "index",
        "assume-unchanged",
        "missing-blob",
        "trailing-object",
        "staged",
        "working-change",
        "mode-mismatch",
    ] {
        let p = block_in_place(Project::versioned);
        let root = &p.project;
        let git = root.join(".git");
        let notebook = root.join("notebook.txt");
        let log = root.join(".local/session.log");
        let put = |path: &Path, bytes: &[u8]| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            permissions(path.parent().unwrap(), 0o700);
            fs::write(path, bytes).unwrap();
            permissions(path, 0o600);
        };
        let mut profile: Value = serde_json::from_slice(&fs::read(&p.profile).unwrap()).unwrap();
        match case {
            "strict-with-list" => profile["version"] = json!(1),
            "strict-null-list" => {
                profile["version"] = json!(1);
                profile["runtime_files"] = Value::Null;
            }
            "missing-list" => {
                profile.as_object_mut().unwrap().remove("runtime_files");
            }
            "null-list" => profile["runtime_files"] = Value::Null,
            "profile-mode" => permissions(&p.profile, 0o700),
            "glob" => profile["runtime_files"] = json!([".local/*.log", ".cache/layout.bin"]),
            "parent" => profile["runtime_files"] = json!([".local/../notebook.txt"]),
            "alias" => profile["runtime_files"] = json!([".cache/x", ".cache/x/y"]),
            "git-runtime" => profile["runtime_files"] = json!([".git/index"]),
            "empty-segment" => profile["runtime_files"] = json!([".cache//x"]),
            "directory-grant" => put(&log.join("file"), b"private-material"),
            "file-as-parent" => put(&root.join(".cache"), b"private-material"),
            "tracked-runtime" => {
                put(&log, b"private-material");
                p.git(&["add", "-f", "--", ".local/session.log"]);
                p.git(&["commit", "-m", "Tracked runtime"]);
            }
            "link" | "hardlink" => {
                fs::create_dir(root.join(".local")).unwrap();
                permissions(&root.join(".local"), 0o700);
                if case == "link" {
                    symlink(&notebook, &log).unwrap();
                } else {
                    fs::hard_link(&notebook, &log).unwrap();
                }
            }
            "other-workspace" => put(&git.join("unexpected-workspace.json"), b"{}"),
            "invalid-json" => put(&git.join("editor-workspace.json"), br#"[{},false]"#),
            "git-link" => {
                let moved = root.parent().unwrap().join("moved");
                fs::rename(&git, &moved).unwrap();
                symlink(&moved, &git).unwrap();
            }
            "metadata-link" => {
                fs::hard_link(git.join("HEAD"), root.parent().unwrap().join("original")).unwrap();
            }
            "hook" => put(&git.join("hooks/post-commit"), b"private-material"),
            "config" => {
                p.git(&["config", "core.fsmonitor", "false"]);
            }
            "lock" => put(&git.join("index.lock"), b""),
            "alternates" => put(&git.join("objects/info/alternates"), b"unused"),
            "index" => put(&git.join("index"), b"DIRC"),
            "assume-unchanged" => {
                p.git(&["update-index", "--assume-unchanged", "notebook.txt"]);
            }
            "missing-blob" | "trailing-object" => {
                use std::io::Write;
                let id = String::from_utf8(p.git(&["rev-parse", "HEAD:notebook.txt"])).unwrap();
                let object = git.join("objects").join(&id[..2]).join(id[2..].trim());
                if case == "missing-blob" {
                    fs::remove_file(object).unwrap();
                } else {
                    permissions(&object, 0o600);
                    fs::OpenOptions::new()
                        .append(true)
                        .open(object)
                        .unwrap()
                        .write_all(b"extra")
                        .unwrap();
                }
            }
            "staged" | "working-change" => {
                put(&root.join("nodes.toml"), b"uncommitted");
                if case == "staged" {
                    p.git(&["add", "--", "nodes.toml"]);
                }
            }
            "mode-mismatch" => permissions(&notebook, 0o700),
            _ => unreachable!(),
        }
        fs::write(&p.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
        p.execute(false).await;
        assert!(
            !p.log_dir().join("evidence/retained/book-proof").exists(),
            "{case}"
        );
        for stream in ["stdout.log", "stderr.log"] {
            Project::assert_private(&fs::read(p.log_dir().join(stream)).unwrap());
        }
        assert_eq!(p.count(), 0, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn versioned_proof_requires_a_design_save_and_the_same_registered_branch() {
    for (marker, last_phase) in [
        ("metadata save", "save"),
        ("empty save", "save"),
        ("change workspace", "open"),
        ("change branch", "cold_open"),
    ] {
        let p = block_in_place(Project::versioned);
        fs::write(
            p.project.join("notebook.txt"),
            format!("dc2 disposable {marker}\n"),
        )
        .unwrap();
        if last_phase == "save" {
            fs::write(
                p.project.join("chapter.txt"),
                b"fixture project v1\nsquare = 49\n",
            )
            .unwrap();
            permissions(&p.project.join("chapter.txt"), 0o600);
        }
        p.git(&["add", "--all", "--", "."]);
        p.git(&["commit", "-m", "Set up example"]);
        let before = p.git(&["rev-parse", "HEAD"]);
        p.observe(false, true).await;
        assert_ne!(before, p.git(&["rev-parse", "HEAD"]));
        assert_eq!(
            fs::read_to_string(p.project.join(".local/session.log")).unwrap(),
            format!("runtime-session {last_phase}"),
            "{marker}"
        );
    }
}

impl Project {
    fn update_profile(&self, edit: impl FnOnce(&mut Value)) {
        let mut profile: Value = serde_json::from_slice(&fs::read(&self.profile).unwrap()).unwrap();
        edit(&mut profile);
        fs::write(&self.profile, serde_json::to_vec(&profile).unwrap()).unwrap();
    }

    fn client_digest(&self) -> String {
        lower_hex(&Sha256::digest(fs::read(&self.editor).unwrap()))
    }

    async fn preflight(&self, success: bool) -> Value {
        let before = self.project.join("chapter.txt").exists();
        let reply = self
            .command()
            .args(["local-project", "preflight", "--target", TARGET])
            .output()
            .await
            .unwrap();
        Self::assert_private(&reply.stdout);
        Self::assert_private(&reply.stderr);
        assert!(reply.stderr.is_empty());
        let value: Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_eq!(reply.status.success(), success, "{value}");
        assert_eq!(value["ok"], success);
        assert_eq!(self.project.join("chapter.txt").exists(), before);
        assert_eq!(self.count(), 0);
        value
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_can_measure_and_budget_the_work_before_an_authorized_save() {
    let p = block_in_place(Project::new);
    let initial = p.preflight(true).await;
    assert_eq!(initial["data"]["files"], 1);
    assert_eq!(
        initial["data"]["bytes"],
        fs::metadata(p.project.join("notebook.txt")).unwrap().len()
    );
    assert_eq!(initial["data"]["qualified"], false);
    let human = p
        .command()
        .args([
            "--format",
            "human",
            "local-project",
            "preflight",
            "--target",
            TARGET,
        ])
        .output()
        .await
        .unwrap();
    assert!(human.status.success() && human.stderr.is_empty());
    Project::assert_private(&human.stdout);
    assert!(
        String::from_utf8(human.stdout)
            .unwrap()
            .starts_with("local-project preflight")
    );
    assert!(!p.project.join("chapter.txt").exists());
    assert_eq!(p.count(), 0);
    p.update_profile(|profile| profile["limits"] = json!({"max_files": 1, "max_bytes": 1}));
    let refused = p.preflight(false).await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("budget")
    );
    p.update_profile(|profile| profile["limits"] = json!({"max_files": 0}));
    let rejected = p.preflight(false).await;
    let reason = rejected["error"]["message"].as_str().unwrap();
    assert!(reason.contains("setup") && reason.contains("profile"));
    p.update_profile(|profile| {
        profile["limits"] = json!({
            "max_files": 5000, "max_bytes": 2147483648u64,
            "client_timeout_seconds": 90, "recheck_timeout_seconds": 75
        })
    });
    for index in 0..4096 {
        let name = p.project.join(format!("input-{index}"));
        fs::write(&name, "a").unwrap();
        permissions(&name, 0o600);
    }
    let report = p.preflight(true).await;
    assert_eq!(report["data"]["files"], 4097);
    assert_eq!(report["data"]["limits"]["recheck_timeout_seconds"], 75);
    p.execute(true).await;
    let (params, stop, server) = p.serve_project().await;
    p.submit(&params, true).await;
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packed_saved_revision_and_signed_header_are_read_without_running_git_hooks() {
    let p = block_in_place(Project::versioned);
    // Construct a Git signature header without requiring a personal signing key.
    let mut commit = String::from_utf8(p.git(&["cat-file", "commit", "HEAD"])).unwrap();
    commit = commit.replacen(
        "\n\n",
        "\ngpgsig -----BEGIN SSH SIGNATURE-----\n fixture\n -----END SSH SIGNATURE-----\n\n",
        1,
    );
    let input = p.home.join("signed-header");
    fs::write(&input, commit).unwrap();
    let id =
        String::from_utf8(p.git(&["hash-object", "-t", "commit", "-w", input.to_str().unwrap()]))
            .unwrap();
    p.git(&["update-ref", "HEAD", id.trim()]);
    p.git(&["tag", "v1"]);
    p.git(&["config", "gpg.format", "ssh"]);
    p.git(&["config", "user.signingKey", "private-material"]);
    p.git(&["config", "commit.gpgSign", "true"]);
    p.git(&["gc", "--prune=now"]);
    assert!(!p.project.join(".git/refs/heads/private-branch").exists());
    p.update_profile(|profile| profile["limits"] = json!({"max_pack_bytes": 1}));
    let refused = p.preflight(false).await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Git pack")
    );
    p.update_profile(|profile| profile["limits"] = json!({}));
    p.preflight(true).await;
    p.execute(true).await;
    p.git(&["gc", "--prune=now"]);
    let (params, stop, server) = p.serve_project().await;
    p.submit(&params, true).await;
    let pack = fs::read_dir(p.project.join(".git/objects/pack"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|f| f.extension().is_some_and(|e| e == "pack"))
        .unwrap();
    let mut bytes = fs::read(&pack).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    permissions(&pack, 0o600);
    fs::write(pack, bytes).unwrap();
    let err = p.submit(&params, false).await;
    assert!(err["error"]["message"].as_str().unwrap().contains("Git"));
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_explicitly_binds_children_source_and_working_state() {
    for kind in [0, 1, 2] {
        let linked = kind != 0;
        let p = block_in_place(Project::versioned);
        let child = p.home.join("private-material-child");
        let value = child.join("part.txt");
        fs::create_dir(&child).unwrap();
        permissions(&child, 0o700);
        fs::write(&value, b"private-material").unwrap();
        permissions(&value, 0o600);
        if kind == 2 {
            Project::git_at(&child, &["init", "--initial-branch=main", "."]);
            Project::git_at(&child, &["add", "part.txt"]);
            Project::git_at(&child, &["commit", "-m", "Save synthetic part"]);
        }
        fs::write(
            p.project.join("notebook.txt"),
            b"dc2 disposable working save\n",
        )
        .unwrap();
        fs::write(
            p.project.join(".gitignore"),
            ".local/\n.cache/\nchapter.txt\n",
        )
        .unwrap();
        p.git(&["commit", "-am", "Prepare a working-state save"]);
        let before = p.git(&["rev-parse", "HEAD"]);
        p.update_profile(|profile| {
            profile["version"] = json!(3);
            profile["client_sha256"] = json!(p.client_digest());
            profile["children"] = match kind {
                1 => json!([{"project":child}]),
                2 => json!([{"project":child, "runtime_files":["preview.cache"]}]),
                _ => json!([]),
            };
        });
        let measured = p.preflight(true).await;
        assert_eq!(measured["data"]["children"], usize::from(linked));
        p.execute(true).await;
        assert_eq!(before, p.git(&["rev-parse", "HEAD"]));
        let proof: Value =
            serde_json::from_slice(&fs::read(p.out.join("project.json")).unwrap()).unwrap();
        for field in ["saved_source_sha256", "working_sha256", "children_sha256"] {
            assert_eq!(proof["generation"][field].as_str().unwrap().len(), 64);
        }
        let (params, stop, server) = p.serve_project().await;
        p.submit(&params, true).await;
        if kind == 2 {
            let preview = child.join("preview.cache");
            fs::write(&preview, b"new preview").unwrap();
            permissions(&preview, 0o600);
            p.submit(&params, true).await;
            Project::git_at(
                &child,
                &["commit", "--allow-empty", "-m", "New part revision"],
            );
            p.submit(&params, false).await;
        }
        fs::rename(&child, p.home.join("moved-child")).unwrap();
        p.submit(&params, !linked).await;
        fs::create_dir(&child).unwrap();
        permissions(&child, 0o700);
        fs::write(&value, b"private-material").unwrap();
        permissions(&value, 0o600);
        p.submit(&params, !linked).await;
        fs::write(&value, b"other").unwrap();
        p.submit(&params, !linked).await;
        fs::write(p.project.join("chapter.txt"), b"variant B").unwrap();
        p.submit(&params, false).await;
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsafe_or_unlisted_child_never_confers_access() {
    let p = block_in_place(Project::versioned);
    p.update_profile(|profile| {
        profile["version"] = json!(3);
        profile["client_sha256"] = json!("c".repeat(64));
        profile["children"] = json!([]);
    });
    let err = p.preflight(false).await;
    assert!(err["error"]["message"].as_str().unwrap().contains("pinned"));
    for child in [
        &p.project,
        &p.world.worktree,
        &p.home,
        &p.project.join("absent"),
    ] {
        p.update_profile(|profile| {
            profile["version"] = json!(3);
            profile["client_sha256"] = json!(p.client_digest());
            profile["children"] = json!([{"project":child}]);
        });
        p.preflight(false).await;
    }
    p.execute(false).await;

    // The pinned fixture only reads part.txt. The independent measurement
    // must detect any child input the client has silently omitted.
    let p = block_in_place(Project::versioned);
    let child = p.home.join("private-material-child");
    fs::create_dir(&child).unwrap();
    permissions(&child, 0o700);
    for file in ["part.txt", "extra"] {
        let path = child.join(file);
        fs::write(&path, b"private-material").unwrap();
        permissions(&path, 0o600);
    }
    p.update_profile(|profile| {
        profile["version"] = json!(3);
        profile["client_sha256"] = json!(p.client_digest());
        profile["children"] = json!([{"project":child}]);
    });
    p.preflight(true).await;
    p.observe(false, true).await;
    assert!(!p.out.join("project.json").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_client_reports_the_phase_without_disclosing_the_project() {
    let p = block_in_place(Project::versioned);
    p.update_profile(|profile| profile["limits"] = json!({"client_timeout_seconds": 2}));
    fs::write(
        p.project.join("notebook.txt"),
        b"dc2 disposable slow cold open\n",
    )
    .unwrap();
    p.git(&["commit", "-am", "Delayed cold open"]);
    p.observe(false, true).await;
    let output = fs::read(p.log_dir().join("stdout.log")).unwrap();
    Project::assert_private(&output);
    let message = String::from_utf8(output).unwrap();
    assert!(message.contains("cold open") && message.contains("time limit"));
    assert!(!p.out.join("project.json").exists());
}
