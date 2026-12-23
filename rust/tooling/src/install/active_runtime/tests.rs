//! Native root-private files and an actual systemd-selected fixture process.
//! These tests never inspect or reconcile the installed daemon.
use super::*;
use std::process::Command;

fn command(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "isolated fixture command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn owned(path: &Path, uid: u32, gid: u32) {
    std::os::unix::fs::chown(path, Some(uid), Some(gid)).unwrap();
}
fn write(path: &Path, value: &[u8], mode: u32) {
    std::fs::write(path, value).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
fn json(path: &Path, value: &Value) {
    write(path, &serde_json::to_vec(value).unwrap(), 0o600);
}

struct World {
    _root: tempfile::TempDir,
    _socket: tempfile::TempDir,
    config: Config,
    unit: String,
    old: InstallManifest,
    new: InstallManifest,
    plan_path: PathBuf,
    uid: u32,
    gid: u32,
}
impl World {
    fn new(finalized: bool) -> Self {
        Self::with_role(finalized, true)
    }
    fn with_role(finalized: bool, restricted: bool) -> Self {
        assert_eq!(
            unsafe { libc::geteuid() },
            0,
            "native adoption tests require the root driver"
        );
        let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert_ne!(uid, 0);
        let root = tempfile::Builder::new()
            .prefix("devcoordinator2-rustint-adoption-")
            .tempdir_in("/var/lib")
            .unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
        let base = root.path();
        // The installer inspects every entry in the state directory. Keep
        // source, service configuration and PostgreSQL in sibling directories.
        let state = base.join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o751)).unwrap();
        let private = base.join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let source = base.join("source");
        std::fs::create_dir(&source).unwrap();
        command(
            "/usr/bin/git",
            &["-C", source.to_str().unwrap(), "init", "-q", "-b", "main"],
        );
        write(&source.join("Cargo.toml"), b"[workspace]\n", 0o644);
        let deploy = source.join("deploy");
        std::fs::create_dir(&deploy).unwrap();
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        for filename in [
            "devcoordinator2.service",
            "devcoordinator2-edge.service",
            "devcoordinator2-tests.slice",
            "devcoordinator2.tmpfiles.conf",
        ] {
            std::fs::copy(
                repository.join("deploy").join(filename),
                deploy.join(filename),
            )
            .unwrap();
        }
        let commit = |message: &str| {
            command(
                "/usr/bin/git",
                &["-C", source.to_str().unwrap(), "add", "."],
            );
            command(
                "/usr/bin/git",
                &[
                    "-C",
                    source.to_str().unwrap(),
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-qm",
                    message,
                ],
            );
            command(
                "/usr/bin/git",
                &["-C", source.to_str().unwrap(), "rev-parse", "HEAD"],
            )
        };
        let old_commit = commit("old authority source");
        write(
            &source.join("Cargo.toml"),
            b"[workspace]\n# active source\n",
            0o644,
        );
        let new_commit = commit("active code source");
        command(
            "/usr/bin/git",
            &[
                "-C",
                source.to_str().unwrap(),
                "update-ref",
                "refs/remotes/origin/main",
                &new_commit,
            ],
        );
        let compile = tempfile::tempdir().unwrap();
        owned(compile.path(), uid, gid);
        std::fs::set_permissions(compile.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let build = |commit: &str, label: &str| {
            let code = compile.path().join(format!("{label}.c"));
            let binary = compile.path().join(label);
            write(&code,format!("#include <stdio.h>\n#include <string.h>\n#include <unistd.h>\nint main(int n,char **v){{if(n==2 && !strcmp(v[1],\"--source-commit\")){{puts(\"{commit}\");return 0;}}for(;;)pause();}}\n").as_bytes(),0o644);
            owned(&code, uid, gid);
            command(
                "/usr/bin/setpriv",
                &[
                    &format!("--reuid={uid}"),
                    &format!("--regid={gid}"),
                    "--clear-groups",
                    "--",
                    "/usr/bin/cc",
                    code.to_str().unwrap(),
                    "-O2",
                    "-o",
                    binary.to_str().unwrap(),
                ],
            );
            binary
        };
        let old_exe = build(&old_commit, "old-fixture");
        let new_exe = build(&new_commit, "active-fixture");
        let bundle = |name: &str, exe: &Path, commit: &str| {
            let directory = private.join(name);
            std::fs::create_dir(&directory).unwrap();
            let mut binaries = Vec::new();
            for name in BINARY_NAMES {
                let path = directory.join(name);
                std::fs::copy(exe, &path).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                binaries.push(BinaryReceipt {
                    name: (*name).into(),
                    path: path_text(&path).unwrap(),
                    sha256: hash_file(&path).unwrap(),
                    bytes: path.metadata().unwrap().len(),
                    source_commit: commit.into(),
                });
            }
            InstallManifest {
                schema: 1,
                product: "devcoordinator2".into(),
                package_version: env!("CARGO_PKG_VERSION").into(),
                source_root: path_text(&source).unwrap(),
                source_commit: commit.into(),
                built_at: "fixture".into(),
                binaries,
            }
        };
        let old = bundle("old-bundle", &old_exe, &old_commit);
        let active = bundle("active-bundle", &new_exe, &new_commit);
        let reference = bundle("rebuilt-bundle", &new_exe, &new_commit);
        let unit = format!(
            "devcoordinator2-rustint-adoption-{}.service",
            base.file_name().unwrap().to_string_lossy()
        );
        let config = Config {
            installed_manifest: private.join("installed.json"),
            rebuilt_manifest: private.join("rebuilt.json"),
            runtime_dir: base.join("runtime"),
            daemon_unit: unit.clone(),
            cli_link: base.join("cli"),
            tooling_link: base.join("tooling"),
            instance_env: private.join("instance.env"),
            database_config: private.join("postgres.json"),
            authority_marker: base.join("pg/authority-current.json"),
            edge_env: private.join("edge.env"),
            postgres_account: command("/usr/bin/id", &["-nu", &uid.to_string()]),
            ..Default::default()
        };
        std::fs::create_dir(&config.runtime_dir).unwrap();
        write_manifest(&config.installed_manifest, &old, (0, 0)).unwrap();
        write_manifest(&config.rebuilt_manifest, &reference, (0, 0)).unwrap();
        symlink(
            &active
                .binaries
                .iter()
                .find(|b| b.name == "devcoordinator2")
                .unwrap()
                .path,
            &config.cli_link,
        )
        .unwrap();
        symlink(
            &active
                .binaries
                .iter()
                .find(|b| b.name == "devcoordinator2-tooling")
                .unwrap()
                .path,
            &config.tooling_link,
        )
        .unwrap();
        let pg = base.join("pg");
        std::fs::create_dir(&pg).unwrap();
        owned(&pg, uid, gid);
        std::fs::set_permissions(&pg, std::fs::Permissions::from_mode(0o700)).unwrap();
        let data = pg.join("data");
        std::fs::create_dir(&data).unwrap();
        owned(&data, uid, gid);
        command(
            "/usr/bin/setpriv",
            &[
                &format!("--reuid={uid}"),
                &format!("--regid={gid}"),
                "--clear-groups",
                "--",
                "/usr/lib/postgresql/17/bin/initdb",
                "--no-locale",
                "--encoding=UTF8",
                "--auth-local=trust",
                "--auth-host=reject",
                "--username=adoption_fixture",
                "-D",
                data.to_str().unwrap(),
            ],
        );
        let socket = tempfile::Builder::new()
            .prefix("dc2-adoption-pg-")
            .tempdir()
            .unwrap();
        owned(socket.path(), uid, gid);
        let log = socket.path().join("postgres.log");
        let options = format!("-h '' -k {} -p 5432", socket.path().display());
        command(
            "/usr/bin/setpriv",
            &[
                &format!("--reuid={uid}"),
                &format!("--regid={gid}"),
                "--clear-groups",
                "--",
                "/usr/lib/postgresql/17/bin/pg_ctl",
                "-D",
                data.to_str().unwrap(),
                "-l",
                log.to_str().unwrap(),
                "-o",
                &options,
                "-w",
                "start",
            ],
        );
        if restricted {
            command(
                "/usr/lib/postgresql/17/bin/psql",
                &[
                    "-h",
                    socket.path().to_str().unwrap(),
                    "-U",
                    "adoption_fixture",
                    "-d",
                    "postgres",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-c",
                    "CREATE ROLE adoption_runtime LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION",
                ],
            );
        }
        let role = if restricted {
            "adoption_runtime"
        } else {
            "adoption_fixture"
        };
        json(
            &config.database_config,
            &serde_json::json!({"schema":1,"connection":format!("host={} user={} dbname=postgres",socket.path().display(),role),"data_directory":data}),
        );
        if restricted {
            let selected = devcoordinator2_control::database::DatabaseConfig::from_file(
                &config.database_config,
            )
            .unwrap();
            let database =
                devcoordinator2_control::database::Database::connect_existing(&selected).unwrap();
            database.read(|connection| {
                let denied=connection.query_row("SHOW data_directory",[],|row|row.get::<_,String>(0)).unwrap_err();
                assert!(matches!(denied,devcoordinator2_control::database::Error::Postgres(error) if error.code().is_some_and(|code|code.code()=="42501")));
                let grants:bool=connection.query_row("SELECT rolsuper OR pg_has_role(current_user,'pg_read_all_settings','MEMBER') FROM pg_roles WHERE rolname=current_user",[],|row|row.get(0))?;assert!(!grants);
                Ok(())
            }).unwrap();
        }
        write(
            &config.instance_env,
            format!(
                "DEVCOORDINATOR2_DATABASE_CONFIG={}\n",
                config.database_config.display()
            )
            .as_bytes(),
            0o600,
        );
        write(
            &config.edge_env,
            format!("EDGE_UI_SOURCE_REVISION=git:{}\n", new_commit).as_bytes(),
            0o600,
        );
        let history = base.join("build-user-history");
        std::fs::create_dir(&history).unwrap();
        owned(&history, uid, gid);
        std::fs::set_permissions(&history, std::fs::Permissions::from_mode(0o750)).unwrap();
        let transaction = history.join("prior-transaction");
        std::fs::create_dir(&transaction).unwrap();
        std::fs::set_permissions(&transaction, std::fs::Permissions::from_mode(0o700)).unwrap();
        json(
            &config.authority_marker,
            &serde_json::json!({"schema":1,"source_commit":old_commit,"transaction_dir":transaction,"database_name":"postgres","activated_at_ms":1}),
        );
        json(
            &transaction.join("installation-snapshot.json"),
            &serde_json::json!({"schema":3,"status":"committed","transaction_dir":transaction,"entries":[],"backup_sha256":"f".repeat(64),"candidate_commit":old_commit}),
        );
        if finalized {
            json(
                &transaction.join("finalization.json"),
                &serde_json::json!({"schema":1,"status":"finalized","source_commit":old_commit,"live_acceptance_sha256":"f".repeat(64),"postgres_archive_sha256":"e".repeat(64),"retired_sources":0}),
            );
        } else {
            json(
                &transaction.join("retirement-pending.json"),
                &serde_json::json!({"schema":1,"source_commit":old_commit,"database_name":"postgres","authority_marker":config.authority_marker,"installed_manifest":config.installed_manifest,"postgres_config":config.database_config,"retirement_targets":[]}),
            );
        }
        command(
            "/usr/bin/systemd-run",
            &[
                "--quiet",
                "--unit",
                &unit,
                // Restart completion must mean the fixture has exec'd, rather
                // than exposing systemd's pre-exec child to the native reader.
                "--property=Type=exec",
                &format!(
                    "--property=Environment=DEVCOORDINATOR2_DATABASE_CONFIG={} DEVCOORDINATOR2_INSTANCE_ENV={}",
                    config.database_config.display(),
                    config.instance_env.display()
                ),
                &active
                    .binaries
                    .iter()
                    .find(|b| b.name == "devcoordinator2")
                    .unwrap()
                    .path,
            ],
        );
        let mut world = Self {
            _root: root,
            _socket: socket,
            config,
            unit,
            old,
            new: active,
            plan_path: private.join("plan.json"),
            uid,
            gid,
        };
        for _ in 0..50 {
            if super::unit(&world.config, &HostRunner).is_ok() {
                return world;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        world.stop();
        panic!("native fixture daemon did not start")
    }
    fn stop(&mut self) {
        let _ = Command::new("/usr/bin/systemctl")
            .args(["stop", &self.unit])
            .output();
        let data = self._root.path().join("pg/data");
        let _ = Command::new("/usr/bin/setpriv")
            .args([
                format!("--reuid={}", self.uid),
                format!("--regid={}", self.gid),
            ])
            .args([
                "--clear-groups",
                "--",
                "/usr/lib/postgresql/17/bin/pg_ctl",
                "-D",
            ])
            .arg(data)
            .args(["-m", "immediate", "-w", "stop"])
            .output();
    }
    fn plan(&self) -> String {
        plan(&self.config, &self.plan_path, &HostRunner).unwrap()["plan_digest"]
            .as_str()
            .unwrap()
            .into()
    }
    fn marker(&self) -> Value {
        serde_json::from_slice(&std::fs::read(&self.config.authority_marker).unwrap()).unwrap()
    }
    fn next_cutover(&self) -> Result<crate::cutover::HostCutover, String> {
        let base = self._root.path();
        let private = self.config.installed_manifest.parent().unwrap();
        let acceptance = private.join("isolated-candidate-acceptance.json");
        json(
            &acceptance,
            &serde_json::json!({"schema":1,"result":"passed","source_commit":self.new.source_commit,"binaries":self.new.binaries.iter().map(|binary|(binary.name.clone(),binary.sha256.clone())).collect::<BTreeMap<_,_>>(),"checks":super::super::postgres::ACCEPTANCE_CHECKS}),
        );
        crate::cutover::HostCutover::new(
            crate::cutover::HostCutoverConfig {
                candidate_manifest: self.config.rebuilt_manifest.clone(),
                candidate_acceptance: acceptance,
                installed_manifest: self.config.installed_manifest.clone(),
                transaction_dir: private.join("next-not-created"),
                postgres: super::super::postgres::PostgresSetup {
                    data_dir: base.join("pg/data"),
                    config_path: self.config.database_config.clone(),
                    ..Default::default()
                },
                runtime_dir: self.config.runtime_dir.clone(),
                socket_path: base.join("unused.sock"),
                database_path: base.join("state/authority.sqlite3"),
                source_cache_dir: base.join("unused-sources"),
                tmpfiles_path: base.join("tmpfiles.conf"),
                daemon_unit_path: base.join("daemon.service"),
                edge_unit_path: base.join("edge.service"),
                tests_slice_unit_path: base.join("tests.slice"),
                instance_env: self.config.instance_env.clone(),
                edge_env: self.config.edge_env.clone(),
                cli_link: self.config.cli_link.clone(),
                tooling_link: self.config.tooling_link.clone(),
                edge_state_dir: base.join("edge-state"),
                ..Default::default()
            },
            std::sync::Arc::new(HostRunner),
        )
    }
}
impl Drop for World {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
#[ignore = "requires root, real fixture systemd and explicit non-root PostgreSQL UID/GID"]
fn real_active_runtime_adoption_preserves_authority_and_retries_after_receipt() {
    for (finalized, restricted) in [(false, true), (true, true), (false, false)] {
        let world = World::with_role(finalized, restricted);
        let before = authority(&world.config, &world.old).unwrap();
        let reviewed = world.plan();
        assert!(
            apply_inner(&world.plan_path, &reviewed, &HostRunner, true)
                .unwrap_err()
                .contains("interruption")
        );
        assert_eq!(
            read_and_verify_manifest_owned(&world.config.installed_manifest, &HostRunner, 0)
                .unwrap(),
            world.old
        );
        let result = apply(&world.plan_path, &reviewed, &HostRunner).unwrap();
        assert_eq!(result["status"], "adopted");
        assert_eq!(authority(&world.config, &world.old).unwrap(), before);
        assert_eq!(
            read_and_verify_manifest_owned(&world.config.installed_manifest, &HostRunner, 0)
                .unwrap()
                .source_commit,
            world.new.source_commit
        );
        assert_eq!(
            apply(&world.plan_path, &reviewed, &HostRunner).unwrap()["idempotent"],
            true
        );
        let old = verify_adoption(
            &world.config.installed_manifest,
            &world.config.authority_marker,
            &world.config.database_config,
            &world.old.source_commit,
            &HostRunner,
        )
        .unwrap();
        assert_eq!(old, world.old);
        let unexpected = world._root.path().join("state/foreign");
        write(&unexpected, b"preserve", 0o600);
        let refused = world
            .next_cutover()
            .err()
            .expect("unrecognized state must block installation");
        assert!(refused.contains("unrecognized state entry"), "{refused}");
        assert_eq!(std::fs::read(&unexpected).unwrap(), b"preserve");
        std::fs::remove_file(unexpected).unwrap();
        world
            .next_cutover()
            .expect("the next cutover must accept the exact protected adoption proof");
        let runtime = active(&world.config, &world.new, &HostRunner).unwrap().0;
        let originals = [
            world.config.instance_env.clone(),
            world.config.edge_env.clone(),
            world.config.database_config.clone(),
            world.config.authority_marker.clone(),
            runtime.fragment.path.clone(),
        ];
        for path in originals {
            let bytes = std::fs::read(&path).unwrap();
            let mode = path.metadata().unwrap().mode() & 0o777;
            atomic_file(&path, &bytes, mode, Some((0, 0))).unwrap();
        }
        for (path, target) in [
            (&world.config.cli_link, &runtime.cli.target),
            (&world.config.tooling_link, &runtime.tooling.target),
        ] {
            std::fs::remove_file(path).unwrap();
            symlink(target, path).unwrap();
        }
        command("/usr/bin/systemctl", &["daemon-reload"]);
        command("/usr/bin/systemctl", &["restart", &world.unit]);
        assert_ne!(
            active(&world.config, &world.new, &HostRunner)
                .unwrap()
                .0
                .pid,
            runtime.pid
        );
        world
            .next_cutover()
            .expect("legitimate content-identical restart must retain the precise adoption");
        assert_eq!(
            apply(&world.plan_path, &reviewed, &HostRunner).unwrap()["idempotent"],
            true
        );
        let mut marker = world.marker();
        marker["activated_at_ms"] = 2.into();
        json(&world.config.authority_marker, &marker);
        let refused = world
            .next_cutover()
            .err()
            .expect("changed authority cannot borrow the adoption");
        assert!(
            refused.contains("preserved authority or prior finalization changed"),
            "{refused}"
        );
    }
}

#[test]
#[ignore = "requires root, real fixture systemd and explicit non-root PostgreSQL UID/GID"]
fn real_active_runtime_adoption_refuses_changed_reference_unit_pid_links_plan_and_authority() {
    for mutation in [
        "mismatch",
        "collapsed",
        "untrusted-reference",
        "changed-fragment",
        "untrusted-fragment",
        "changed-pid",
        "changed-link",
        "stale-plan",
        "changed-authority",
        "changed-config",
        "changed-transaction-parent",
        "changed-receipt",
        "untrusted-cluster-owner",
        "wrong-postgres-principal",
        "wrong-data-directory",
        "foreign-backend",
        "replaced-postmaster-pid-file",
    ] {
        let world = World::new(false);
        if mutation == "mismatch" {
            write(
                Path::new(&world.config.rebuilt_manifest)
                    .with_file_name("rebuilt-bundle/devcoordinator2-executor")
                    .as_path(),
                b"different",
                0o755,
            );
            assert!(snapshot(&world.config, &HostRunner).is_err());
            continue;
        }
        if mutation == "collapsed" {
            let mut reference =
                read_and_verify_manifest_owned(&world.config.rebuilt_manifest, &HostRunner, 0)
                    .unwrap();
            for binary in &mut reference.binaries {
                binary.path = world
                    .new
                    .binaries
                    .iter()
                    .find(|b| b.name == binary.name)
                    .unwrap()
                    .path
                    .clone();
            }
            write_manifest(&world.config.rebuilt_manifest, &reference, (0, 0)).unwrap();
            assert!(
                snapshot(&world.config, &HostRunner)
                    .unwrap_err()
                    .contains("distinct native")
            );
            continue;
        }
        if mutation == "untrusted-reference" {
            std::fs::set_permissions(
                &world.config.rebuilt_manifest,
                std::fs::Permissions::from_mode(0o660),
            )
            .unwrap();
            assert!(snapshot(&world.config, &HostRunner).is_err());
            continue;
        }
        let reviewed = world.plan();
        match mutation {
            "changed-fragment" => {
                let selected = unit(&world.config, &HostRunner).unwrap();
                let path = Path::new(&selected["FragmentPath"]);
                let mut bytes = std::fs::read(path).unwrap();
                bytes.extend_from_slice(b"\n# changed fixture fragment\n");
                write(path, &bytes, 0o644);
            }
            "untrusted-fragment" => {
                let selected = unit(&world.config, &HostRunner).unwrap();
                std::fs::set_permissions(
                    Path::new(&selected["FragmentPath"]),
                    std::fs::Permissions::from_mode(0o660),
                )
                .unwrap();
            }
            "changed-pid" => {
                command("/usr/bin/systemctl", &["restart", &world.unit]);
            }
            "changed-link" => {
                std::fs::remove_file(&world.config.tooling_link).unwrap();
                symlink(
                    &world
                        .old
                        .binaries
                        .iter()
                        .find(|b| b.name == "devcoordinator2-tooling")
                        .unwrap()
                        .path,
                    &world.config.tooling_link,
                )
                .unwrap();
            }
            "stale-plan" => {
                assert!(apply(&world.plan_path, &"0".repeat(64), &HostRunner).is_err());
                continue;
            }
            "changed-authority" => {
                let mut marker = world.marker();
                marker["activated_at_ms"] = 2.into();
                json(&world.config.authority_marker, &marker);
            }
            "changed-config" => {
                let mut bytes = std::fs::read(&world.config.instance_env).unwrap();
                bytes.extend_from_slice(b"# changed fixture binding\n");
                write(&world.config.instance_env, &bytes, 0o600);
            }
            "changed-transaction-parent" => {
                std::fs::set_permissions(
                    world._root.path().join("build-user-history"),
                    std::fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
            "changed-receipt" => {
                apply(&world.plan_path, &reviewed, &HostRunner).unwrap();
                let receipt = world
                    .config
                    .installed_manifest
                    .parent()
                    .unwrap()
                    .join(ADOPTIONS)
                    .join(&reviewed)
                    .join(RECEIPT);
                let mut value = read_json(&receipt).unwrap();
                value["plan"]["authority"]["database_name"] = "other".into();
                json(&receipt, &value);
                assert!(
                    verify_adoption(
                        &world.config.installed_manifest,
                        &world.config.authority_marker,
                        &world.config.database_config,
                        &world.old.source_commit,
                        &HostRunner
                    )
                    .is_err()
                );
                continue;
            }
            "untrusted-cluster-owner" => {
                let parent = world.config.authority_marker.parent().unwrap();
                owned(parent, 65534, 65534);
                let refused = apply(&world.plan_path, &reviewed, &HostRunner);
                owned(parent, world.uid, world.gid);
                assert!(
                    refused
                        .unwrap_err()
                        .contains("approved PostgreSQL service principal")
                );
                continue;
            }
            "wrong-postgres-principal" => {
                let mut config = world.config.clone();
                config.postgres_account = "nobody".into();
                assert!(
                    snapshot(&config, &HostRunner)
                        .unwrap_err()
                        .contains("approved PostgreSQL service principal")
                );
                continue;
            }
            "wrong-data-directory" => {
                let real = world._root.path().join("pg/data");
                let other = world._root.path().join("pg/other-data");
                std::fs::create_dir(&other).unwrap();
                owned(&other, world.uid, world.gid);
                std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
                let pointer = other.join("postmaster.pid");
                std::fs::copy(real.join("postmaster.pid"), &pointer).unwrap();
                owned(&pointer, world.uid, world.gid);
                std::fs::set_permissions(&pointer, std::fs::Permissions::from_mode(0o600)).unwrap();
                let mut selected = read_json(&world.config.database_config).unwrap();
                selected["data_directory"] = serde_json::to_value(&other).unwrap();
                json(&world.config.database_config, &selected);
                assert!(
                    snapshot(&world.config, &HostRunner)
                        .unwrap_err()
                        .contains("different physical data directory")
                );
                continue;
            }
            "foreign-backend" => {
                assert!(
                    database_owner(
                        &world.config,
                        &world._root.path().join("pg/data"),
                        std::process::id()
                    )
                    .unwrap_err()
                    .contains("another PostgreSQL instance")
                );
                continue;
            }
            "replaced-postmaster-pid-file" => {
                let pid = world._root.path().join("pg/data/postmaster.pid");
                let bytes = std::fs::read(&pid).unwrap();
                atomic_file(&pid, &bytes, 0o600, Some((world.uid, world.gid))).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(
            apply(&world.plan_path, &reviewed, &HostRunner).is_err(),
            "{mutation}"
        );
        assert_eq!(
            read_and_verify_manifest_owned(&world.config.installed_manifest, &HostRunner, 0)
                .unwrap(),
            world.old
        );
    }
}
