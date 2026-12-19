//! Exercise the v3 client and endpoint against a private PostgreSQL authority.
//! The provider is a local executable, never the deployed instance.
use super::*;
use crate::maintenance::{Scheduler, jobs};
use devcoordinator2_api::ClientKind;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const GET: &str = "agent.settings.get";
const SAVE: &str = "agent.settings.save";
const INSTRUCTION: &str = "agent.instruction.current";

struct Utc(AtomicU64);
impl crate::platform::Clock for Utc {
    fn now_utc(&self) -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp_nanos(
            i128::from(self.0.load(Ordering::SeqCst)) * 1_000_000,
        )
        .unwrap()
    }
}

struct Endpoint {
    fixture: Fixture,
    plane: ControlPlane,
    clock: Arc<Utc>,
    runtime: tokio::runtime::Runtime,
    shutdown: watch::Sender<bool>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Endpoint {
    fn new() -> Self {
        let mut fixture = Fixture::new();
        let home = fixture._temporary.path().to_owned();
        let executable = home.join("fixture-models");
        fs::write(&executable,r#"#!/bin/sh
[ "$*" = "debug models" ] || exit 3
printf x >> "$CODEX_HOME/attempts"
while test -e "$CODEX_HOME/hold"; do sleep 0.02; done
test ! -e "$CODEX_HOME/failure" || exit 4
printf '%s\n' '{"models":[{"slug":"fixture-catalog","visibility":"list","supported_reasoning_levels":[{"effort":"high"}]}]}'
"#).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        fixture
            .config
            .codex_usage_sources
            .push(crate::config::CodexUsageSource {
                api_socket: None,
                uid: rustix::process::getuid().as_raw(),
                codex_home: home,
                executable,
            });
        let clock = Arc::new(Utc(AtomicU64::new(1_000_000)));
        let plane = ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &crate::access::RouteAccessSection| Ok(())),
            clock.clone(),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let socket = &fixture.config.socket_path;
        let endpoint = runtime.block_on(DaemonEndpoint::bind(socket)).unwrap();
        let app = Arc::new(
            App::with_executor(None, Arc::new(plane.clone()))
                .with_installation_fence(socket.clone()),
        );
        let (shutdown, mut rx) = watch::channel(false);
        let server = runtime.spawn(async move { endpoint.serve(&mut rx, app).await });
        Self {
            fixture,
            plane,
            clock,
            runtime,
            shutdown,
            server,
        }
    }

    fn call(&self, op: &str, params: Value) -> Result<Value, ErrorCode> {
        let client = ClientContext {
            kind: ClientKind::Codex,
            model: Some("fixture-catalog".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        let result = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    RESPONSE_BOUND,
                    crate::client::call(&self.fixture.config.socket_path, op, params, client),
                )
                .await
            })
            .expect("settings operation waited for a provider or a writer")
            .map_err(|error| error.code)?;
        match result {
            ResponseEnvelope::Success { data, .. } => Ok(data),
            ResponseEnvelope::Failure { error, .. } => Err(error.code),
        }
    }

    fn settings(&self) -> Value {
        self.call(GET, json!({"scope":"global","harness":"codex"}))
            .unwrap()
    }

    fn register(&self, name: &str) -> String {
        self.call(
            "repository.register",
            json!({"path":self.fixture._temporary.path().join(name)}),
        )
        .unwrap()["repository_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn profile(&self, id: &str) -> Value {
        self.call(
            GET,
            json!({"scope":"repository","harness":"codex","repository_id":id}),
        )
        .unwrap()
    }

    fn choices(&self, harness: &str) -> Vec<Value> {
        let mut rows = Vec::new();
        let mut after = Value::Null;
        loop {
            let page = self
                .call(
                    GET,
                    json!({"scope":"global","harness":harness,"include_repositories":true,
                       "after_repository_id":after}),
                )
                .unwrap();
            assert!(page["repositories"].as_array().unwrap().len() <= 50);
            rows.extend_from_slice(page["repositories"].as_array().unwrap());
            let next = &page["next_repository_id"];
            if next.is_null() {
                break;
            }
            assert!(next.as_str().unwrap() > after.as_str().unwrap_or_default());
            after = next.clone();
        }
        rows
    }

    fn close(self) {
        self.shutdown.send_replace(true);
        self.runtime.block_on(self.server).unwrap().unwrap();
    }
}

fn target_rule() -> Value {
    json!({"role_id":"testing","action":"skip_if_model_and_effort_matches","model":"fixture-catalog","effort":"high"})
}

fn role<'a>(settings: &'a Value, id: &str) -> &'a Value {
    settings["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role_id"] == id)
        .unwrap()
}

#[test]
fn first_and_expired_reads_wake_maintenance_without_probing_inline() {
    let endpoint = Endpoint::new();
    let dir = endpoint.fixture._temporary.path();
    let attempts = dir.join("attempts");
    let holds = [
        HeldLane::new(endpoint.fixture.database.clone(), Lane::Write),
        HeldLane::new(endpoint.fixture.database.clone(), Lane::Maintenance),
    ];
    let fence = dir.join("daemon.pre-cutover.sock");
    let listener = std::os::unix::net::UnixListener::bind(&fence).unwrap();
    let empty = endpoint.settings();
    assert_eq!(empty["capabilities"]["fresh"], false);
    assert!(empty.get("repositories").is_none());
    assert!(endpoint.call(INSTRUCTION, json!({})).unwrap()["cache_expires_at_ms"].is_null());
    let save =
        json!({"scope":"global","harness":"codex","expected_revision":0,"rules":[target_rule()]});
    assert_eq!(
        endpoint.call(SAVE, save.clone()),
        Err(ErrorCode::DaemonUnavailable)
    );
    assert!(!attempts.exists());
    drop(listener);
    fs::remove_file(fence).unwrap();
    drop(holds);

    // Keep the periodic deadline far away. Only a read signal can wake it.
    endpoint.fixture.database.transaction(|tx|{
        tx.execute_batch("INSERT INTO coordinator_maintenance(job_key,due_at_ms,priority) VALUES('capability-refresh',4000000000000,0)")?;
        Ok(())
    }).unwrap();
    fs::write(dir.join("failure"), "").unwrap();
    fs::write(dir.join("hold"), "").unwrap();
    assert_eq!(endpoint.settings(), empty);
    let scheduler = Scheduler::new(endpoint.fixture.database.clone(), 1, 4).unwrap();
    let mut changes = scheduler.retry_events();
    let jobs = jobs::periodic(&endpoint.plane)
        .into_iter()
        .filter(|j| j.job.name() == "capability-refresh")
        .collect();
    let runner = scheduler.clone();
    let shutdown = endpoint.shutdown.subscribe();
    let maintenance = endpoint
        .runtime
        .spawn(async move { runner.serve(jobs, shutdown).await });
    let wait = |changes: &mut watch::Receiver<()>, count: u64| {
        endpoint.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    // A turn for a different provider also signals completion.
                    changes.changed().await.unwrap();
                    if fs::metadata(&attempts).is_ok_and(|m| m.len() >= count)
                        && endpoint.fixture.database.read(|c| {
                            Ok(c.query_row("SELECT last_status='complete' FROM coordinator_maintenance WHERE job_key='capability-refresh'", [], |r| r.get::<_,bool>(0))?)
                        }).unwrap() {
                        break;
                    }
                }
            }).await.unwrap();
        })
    };
    let wait_started = |count: u64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if fs::metadata(&attempts).is_ok_and(|m| m.len() >= count) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    let started = wait_started(1);
    let response = endpoint.settings();
    fs::remove_file(dir.join("hold")).unwrap();
    assert!(
        started,
        "agent.settings.get did not wake the configured provider"
    );
    assert_eq!(response, empty);
    wait(&mut changes, 1);
    assert_eq!(endpoint.settings(), empty);
    assert_eq!(fs::read(&attempts).unwrap(), b"x");
    assert!(endpoint.call(SAVE, save.clone()).is_err());
    fs::remove_file(dir.join("failure")).unwrap();
    endpoint.clock.0.fetch_add(60_001, Ordering::SeqCst);
    endpoint.call(INSTRUCTION, json!({})).unwrap();
    wait(&mut changes, 2);
    let fresh = endpoint.settings();
    assert_eq!(fresh["capabilities"]["fresh"], true);
    assert_eq!(fresh["capabilities"]["models"], json!(["fixture-catalog"]));
    assert_eq!(fs::read(&attempts).unwrap(), b"xx");
    // Saving a Telegram model must not rewrite this harness's work roles.
    let runtime = || {
        endpoint
            .call("agent.runtime.settings.get", json!({}))
            .unwrap()
    };
    let default = runtime();
    assert_eq!(default["model"], "gpt-6.3-astra");
    assert_eq!(default["effort"], "max");
    let save_model = |revision: &Value, model: &str, effort: &str| {
        endpoint.call(
            "agent.runtime.model.save",
            json!({
                "expected_revision":revision, "provider":"codex","model":model,"effort":effort
            }),
        )
    };
    assert!(save_model(&default["revision"], "fixture-catalog", "max").is_err());
    assert!(save_model(&default["revision"], "--profile", "high").is_err());
    let choice = save_model(&default["revision"], "fixture-catalog", "high").unwrap();
    assert_eq!(choice["model"], "fixture-catalog");
    assert_eq!(choice["effort"], "high");
    assert_eq!(runtime(), choice);
    assert_eq!(endpoint.settings(), fresh);
    assert!(save_model(&default["revision"], "gpt-6.3-astra", "max").is_err());
    let restored = save_model(&choice["revision"], "gpt-6.3-astra", "max").unwrap();
    assert_eq!(restored["model"], "gpt-6.3-astra");
    assert_eq!(restored["effort"], "max");
    let saved = endpoint.call(SAVE, save).unwrap();
    assert_eq!(saved["revision"], 1);
    assert!(
        saved["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["inherited"] == false),
        "the global editor cannot inherit its own explicit roles"
    );
    let current = endpoint.call(INSTRUCTION, json!({})).unwrap();
    assert_eq!(
        current["cache_expires_at_ms"],
        fresh["capabilities"]["expires_at_ms"]
    );
    assert!(
        current["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["role_id"] == "testing" && a["reason"] == "owned")
    );

    fs::write(dir.join("failure"), "").unwrap();
    endpoint.clock.0.store(
        fresh["capabilities"]["expires_at_ms"].as_u64().unwrap(),
        Ordering::SeqCst,
    );
    assert_eq!(endpoint.settings()["capabilities"]["fresh"], false);
    wait(&mut changes, 3);
    let stale = endpoint.settings();
    assert_eq!(
        stale["capabilities"]["models"],
        fresh["capabilities"]["models"]
    );
    assert_eq!(stale["capabilities"]["fresh"], false);
    assert_eq!(fs::read(&attempts).unwrap(), b"xxx");

    // A report from this local harness can arrive while a probe is still
    // running. Finishing the older probe must not replace the newer evidence.
    fs::remove_file(dir.join("failure")).unwrap();
    fs::write(dir.join("hold"), "").unwrap();
    endpoint.clock.0.fetch_add(60_001, Ordering::SeqCst);
    endpoint.call(INSTRUCTION, json!({})).unwrap();
    let started = wait_started(4);
    let report = json!({"harness":"codex","models":["local-current"],"efforts":["high"],
        "pairs":[{"model":"local-current","effort":"high"}]});
    let local = endpoint.call("agent.capabilities.report", report.clone());
    fs::remove_file(dir.join("hold")).unwrap();
    assert!(started);
    wait(&mut changes, 4);
    assert_eq!(endpoint.settings()["capabilities"], local.unwrap());
    assert_eq!(fs::read(&attempts).unwrap(), b"xxxx");
    let mut foreign = report;
    foreign["harness"] = json!("antigravity");
    assert_eq!(
        endpoint.call("agent.capabilities.report", foreign),
        Err(ErrorCode::PermissionDenied)
    );
    endpoint.shutdown.send(true).unwrap();
    endpoint.runtime.block_on(maintenance).unwrap();
    scheduler.shutdown_and_join();
    endpoint.close();
}

fn git(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("/usr/bin/git")
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture Git step failed");
}

#[test]
fn root_profile_follows_physical_worktrees_and_verified_local_clones() {
    let endpoint = Endpoint::new();
    let dir = endpoint.fixture._temporary.path();
    git(dir, &["init", "--bare", "upstream.git"]);
    git(dir, &["clone", "upstream.git", "primary"]);
    let root = dir.join("primary");
    git(&root, &["commit", "--allow-empty", "-m", "fixture"]);
    git(&root, &["worktree", "add", "--detach", "../linked"]);
    git(dir, &["clone", "primary", "derived"]);
    git(dir, &["clone", "derived", "second"]);
    git(dir, &["clone", "linked", "from-linked"]);
    // Register the linked worktree first. Its repository already pins the
    // root and common directory before the primary gets its own worktree row.
    let primary = endpoint.register("linked");
    let derived = endpoint.register("derived");
    assert_eq!(endpoint.profile(&derived)["repository_id"], primary);
    assert_eq!(endpoint.register("primary"), primary);
    let second = endpoint.register("second");
    let from_linked = endpoint.register("from-linked");
    assert_eq!(endpoint.register("linked"), primary);
    assert_ne!(primary, derived);
    endpoint
        .plane
        .refresh_agent_capabilities(Duration::from_secs(10))
        .unwrap();
    let save = json!({"scope":"repository","harness":"codex","repository_id":primary,"expected_revision":0,"rules":[target_rule()]});
    endpoint.call(SAVE, save).unwrap();
    assert_eq!(
        endpoint.profile(&derived),
        endpoint.profile(&primary),
        "a verified local clone lost the root profile"
    );
    assert_eq!(endpoint.profile(&second), endpoint.profile(&primary));
    assert_eq!(endpoint.profile(&from_linked), endpoint.profile(&primary));
    let instruction = endpoint
        .call(INSTRUCTION, json!({"repository_id":derived}))
        .unwrap();
    assert_eq!(instruction["repository_id"], derived);
    assert!(
        instruction["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["role_id"] == "testing"
                && a["model"] == "fixture-catalog"
                && a["reason"] == "owned")
    );
    let options = endpoint.choices("codex");
    assert!(options.iter().any(|r| r["repository_id"] == primary
        && r.get("source_repository_id").is_none()
        && r.get("independent_override").is_none()));
    assert!(!options.iter().any(|r| r["repository_id"] == derived));
    assert!(!options.iter().any(|r| r["repository_id"] == second));
    assert!(!options.iter().any(|r| r["repository_id"] == from_linked));
    let mut through_copy = json!({"scope":"repository","harness":"codex","repository_id":derived,
        "expected_repository_id":primary,"expected_revision":1,"rules":[target_rule()]});
    let saved = endpoint.call(SAVE, through_copy.clone()).unwrap();
    assert_eq!(saved["repository_id"], primary);
    assert_eq!(saved["revision"], 2);
    assert!(endpoint.call(SAVE, through_copy.clone()).is_err());
    through_copy["expected_revision"] = json!(2);
    // Replacing a directory at its old path cannot grant an existing profile.
    fs::rename(&root, dir.join("held-primary")).unwrap();
    git(dir, &["init", "primary"]);
    assert_eq!(endpoint.profile(&derived)["repository_id"], derived);
    assert!(endpoint.call(SAVE, through_copy.clone()).is_err());
    fs::rename(&root, dir.join("unregistered")).unwrap();
    fs::rename(dir.join("held-primary"), &root).unwrap();
    assert_eq!(endpoint.profile(&derived), saved);

    let config = dir.join("derived/.git/config");
    let original = dir.join("derived/.git/held-config");
    fs::rename(&config, &original).unwrap();
    std::os::unix::fs::symlink(&original, &config).unwrap();
    assert_eq!(endpoint.profile(&derived)["repository_id"], derived);
    fs::remove_file(&config).unwrap();
    fs::rename(original, config).unwrap();
    assert_eq!(endpoint.profile(&derived), saved);
    for equivalent in [
        "../primary",
        reqwest::Url::from_directory_path(&root).unwrap().as_str(),
    ] {
        git(
            &dir.join("derived"),
            &["remote", "set-url", "origin", equivalent],
        );
        assert_eq!(endpoint.profile(&derived), saved);
    }
    git(
        &dir.join("derived"),
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.test/other.git",
        ],
    );
    assert_eq!(endpoint.profile(&derived)["repository_id"], derived);
    assert!(endpoint.call(SAVE, through_copy).is_err());
    assert_eq!(endpoint.profile(&primary), saved);
    endpoint.close();
}

#[test]
fn older_copy_profiles_stay_independent_until_an_explicit_reset() {
    let endpoint = Endpoint::new();
    let dir = endpoint.fixture._temporary.path();
    git(dir, &["init", "source"]);
    git(
        &dir.join("source"),
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    git(dir, &["clone", "source", "snapshot"]);
    let copy = endpoint.register("snapshot");
    let defaults = endpoint.profile(&copy);
    assert!(
        defaults["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["inherited"] == true),
        "an untouched repository should follow future global changes"
    );
    // Historical per-copy settings can predate registration of their source.
    let mut own = json!({"scope":"repository","harness":"codex","repository_id":copy,"expected_revision":0,
        "rules":[{"role_id":"testing","action":"never_spawn"}]});
    let independent = endpoint.call(SAVE, own.clone()).unwrap();
    let source = endpoint.register("source");
    endpoint
        .plane
        .refresh_agent_capabilities(Duration::from_secs(10))
        .unwrap();
    endpoint
        .call(
            SAVE,
            json!({"scope":"repository","harness":"codex","repository_id":source,
        "expected_revision":0,"rules":[target_rule(),{"role_id":"deploying","action":"never_spawn"}]}),
        )
        .unwrap();
    assert_eq!(endpoint.profile(&copy)["rules"], independent["rules"]);
    // Historical exceptions keep inheriting their untouched roles from
    // global settings. They must not acquire the new source's own rules.
    let mut deploying = target_rule();
    deploying["role_id"] = json!("deploying");
    let mut debugging = target_rule();
    debugging["role_id"] = json!("debugging");
    let global = endpoint
        .call(
            SAVE,
            json!({"scope":"global","harness":"codex","expected_revision":0,
        "rules":[deploying,debugging]}),
        )
        .unwrap();
    let root = endpoint.profile(&source);
    let profile = endpoint.profile(&copy);
    assert_eq!(role(&global, "deploying")["inherited"], false);
    assert_eq!(role(&root, "deploying")["inherited"], false);
    assert_eq!(role(&root, "deploying")["action"], "never_spawn");
    assert_eq!(role(&root, "debugging")["inherited"], true);
    assert_eq!(role(&root, "debugging")["model"], "fixture-catalog");
    assert_eq!(role(&profile, "testing")["inherited"], false);
    assert_eq!(role(&profile, "deploying")["inherited"], true);
    assert_eq!(role(&profile, "deploying")["model"], "fixture-catalog");
    assert_eq!(role(&profile, "debugging")["inherited"], true);
    assert_eq!(profile["revision"], independent["revision"]);
    assert_eq!(profile["repository_id"], copy);
    assert!(
        endpoint
            .choices("codex")
            .iter()
            .any(|r| r["repository_id"] == copy
                && r["independent_override"] == true
                && r["source_repository_id"] == source)
    );
    assert!(
        !endpoint
            .choices("other")
            .iter()
            .any(|r| r["repository_id"] == copy)
    );
    let instruction = endpoint
        .call(INSTRUCTION, json!({"repository_id":copy}))
        .unwrap();
    assert!(
        instruction["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["role_id"] == "testing" && a["action"] == "never_spawn")
    );
    own["expected_revision"] = json!(1);
    own["rules"] = json!([]);
    assert_eq!(endpoint.call(SAVE, own.clone()).unwrap(), root);
    assert_eq!(endpoint.profile(&copy), root);
    assert!(
        !endpoint
            .choices("codex")
            .iter()
            .any(|r| r["repository_id"] == copy)
    );
    // The stale per-copy revision equals the current root revision. A stale
    // form must not silently overwrite the root after the exception is removed.
    assert!(endpoint.call(SAVE, own).is_err());
    assert_eq!(endpoint.profile(&source), root);
    let history = endpoint
        .fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM agent_routing_history WHERE repository_id=$1",
                [&copy],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(history, 2);
    endpoint.close();
}

#[test]
fn authority_and_selector_keep_unrelated_ambiguous_archived_and_missing_sources_safe() {
    let endpoint = Endpoint::new();
    let dir = endpoint.fixture._temporary.path();
    for folder in ["a/project", "b/project", "snapshot", "absent"] {
        git(dir, &["init", folder]);
        git(
            &dir.join(folder),
            &[
                "remote",
                "add",
                "origin",
                "https://example.test/owner/project.git",
            ],
        );
    }
    let primary = endpoint.register("a/project");
    let other = endpoint.register("b/project");
    let copy = endpoint.register("snapshot");
    let absent = endpoint.register("absent");
    fs::rename(dir.join("absent"), dir.join("moved")).unwrap();
    let options = endpoint.choices("codex");
    let names = options
        .iter()
        .filter(|r| r["repository_id"] == primary || r["repository_id"] == other)
        .map(|r| r["display_name"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        names.len(),
        2,
        "equal hosted origins or names alone must never merge sources"
    );
    assert!(
        names
            .iter()
            .all(|n| n.contains("project") && !n.contains('/'))
    );
    assert!(options.iter().any(|r| r["repository_id"] == absent));
    assert!(options.iter().any(|r| r["repository_id"] == copy));
    git(
        &dir.join("b/project"),
        &[
            "remote",
            "set-url",
            "origin",
            dir.join("a/project").to_str().unwrap(),
        ],
    );
    assert_eq!(
        endpoint.profile(&other)["repository_id"],
        other,
        "a local URL alone is not a clone"
    );
    endpoint.fixture.database.transaction(|tx|{
        tx.execute_batch("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES ('p','Readable','readable','now','now','fixture'),('q','Other','other','now','now','fixture')")?;
        tx.execute("INSERT INTO project_sources(project_id,repository_id,name) VALUES ('p',$1,'Readable source'),('q',$2,'Separate source')",(&primary,&other))?;
        tx.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES ('p',$1,$1),('p',$1,$2),('q',$3,$3)",crate::database::params![primary,copy,other])?;
        Ok(())
    }).unwrap();
    assert_eq!(endpoint.profile(&copy), endpoint.profile(&primary));
    let choices = endpoint.choices("codex");
    assert!(!choices.iter().any(|r| r["repository_id"] == copy));
    assert!(
        choices
            .iter()
            .any(|r| r["repository_id"] == primary && r["display_name"] == "Readable source")
    );
    endpoint.fixture.database.transaction(|tx|{
        tx.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES ('q',$1,$2)",(&other,&copy))?;
        Ok(())
    }).unwrap();
    assert_eq!(endpoint.profile(&copy)["repository_id"], copy);
    endpoint
        .call(
            SAVE,
            json!({
                "scope":"repository","harness":"codex","repository_id":copy,"expected_revision":0,
                "rules":[{"role_id":"testing","action":"never_spawn"}]
            }),
        )
        .unwrap();
    endpoint.fixture.database.transaction(|tx| {
        tx.execute(
            "UPDATE repositories SET archived_at='now',merged_into_repository_id=$1 WHERE repository_id=$2",
            (&primary, &copy),
        )?;
        // The entire first page contains hidden copies. It still needs
        // a cursor so clients reach the later visible rows.
        tx.execute_batch(
            "INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
             SELECT 'a'||n,'/missing/adopted/'||n,'copy '||n,'now',1,'now' FROM generate_series(1,50) n
             UNION ALL
             SELECT 'z'||n,'/missing/fixture/'||n,'row '||n,'now',1,'now' FROM generate_series(1,205) n"
        )?;
        tx.execute(
            "INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id)
             SELECT 'p',$1,'a'||n FROM generate_series(1,50) n",
            [&primary],
        )?;
        tx.execute_batch(
            "UPDATE repositories SET display_name='https://private.invalid/fixture' WHERE repository_id='z2';
             UPDATE repositories SET display_name='Shared name' WHERE repository_id IN ('z1','z99')"
        )?;
        Ok(())
    }).unwrap();
    let first = endpoint
        .call(
            GET,
            json!({"scope":"global","harness":"codex","include_repositories":true}),
        )
        .unwrap();
    assert_eq!(first["repositories"], json!([]));
    assert!(first["next_repository_id"].is_string());
    let choices = endpoint.choices("codex");
    assert!(!choices.iter().any(|r| r["repository_id"] == copy));
    assert_eq!(endpoint.profile(&primary)["revision"], 0);
    let retained = endpoint.fixture.database.read(|c| {
        Ok(c.query_row(
            "SELECT revision FROM agent_routing_settings WHERE scope='repository' AND repository_id=$1 AND harness='codex'",
            [&copy], |row|row.get::<_,u32>(0)
        )?)
    }).unwrap();
    assert_eq!(retained, 1);
    let labels = choices
        .iter()
        .filter_map(|r| r["display_name"].as_str())
        .filter(|label| label.starts_with("Shared name"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(labels.len(), 2);
    assert!(!choices.iter().any(|r| {
        r["display_name"]
            .as_str()
            .unwrap()
            .contains("private.invalid")
    }));
    assert_eq!(
        choices
            .iter()
            .filter(|r| r["repository_id"].as_str().unwrap().starts_with('z'))
            .count(),
        205
    );
    assert!(
        endpoint
            .call(
                GET,
                json!({"scope":"repository","repository_id":copy,"harness":"codex"})
            )
            .is_err()
    );
    assert!(
        endpoint
            .call(INSTRUCTION, json!({"repository_id":copy}))
            .is_err()
    );
    assert!(
        endpoint
            .call(INSTRUCTION, json!({"repository_id":"missing-unregistered"}))
            .is_err()
    );
    assert!(
        endpoint
            .call(
                GET,
                json!({"scope":"global","harness":"codex","after_repository_id":primary})
            )
            .is_err()
    );
    assert!(endpoint.call(SAVE,json!({"scope":"global","expected_repository_id":primary,"harness":"codex","expected_revision":0,"rules":[]})).is_err());
    // Retired roles stay visible to the administrator but cannot be owned
    // by an agent via the never-spawn fallback.
    let profile = endpoint.profile(&primary);
    let mut retired = profile["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role_id"] == "debugging")
        .unwrap()
        .clone();
    retired["retired"] = json!(true);
    endpoint
        .call(
            "agent.roles.save",
            json!({
                "expected_revision":profile["roles_revision"],"roles":[retired]
            }),
        )
        .unwrap();
    let profile = endpoint.profile(&primary);
    assert!(
        profile["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["role_id"] == "debugging" && r["retired"] == true)
    );
    assert!(
        !profile["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["role_id"] == "debugging")
    );
    let current = endpoint
        .call(INSTRUCTION, json!({"repository_id":primary}))
        .unwrap();
    assert!(
        !current["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["role_id"] == "debugging")
    );
    endpoint.close();
}
