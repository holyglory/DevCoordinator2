use std::path::PathBuf;
use std::sync::Arc;

use crate::config::Config;
use crate::database::Database;
use crate::platform::Clock;
use crate::repository::Registry;
use crate::review::ReviewService;
use crate::usage::UsageService;

pub(super) const START: u64 = 1_000_000;
pub(super) const WEEK: u64 = 7 * 86_400_000;

pub(super) struct Fixture {
    pub _temporary: tempfile::TempDir,
    pub database: Database,
    pub repository: PathBuf,
    pub config: Config,
    pub service: ReviewService,
    pub usage_peer: Option<crate::usage_api_fixture::Peer>,
}

pub(super) struct FixtureClock;
impl Clock for FixtureClock {
    fn now_utc(&self) -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(START + WEEK) * 1_000_000)
            .unwrap()
    }
}

impl Fixture {
    pub fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let repository = root.join("repo");
        std::fs::create_dir(&repository).unwrap();
        let database = Database::open(root.join("authority.sqlite3")).unwrap();
        let path = repository.to_string_lossy().into_owned();
        database.transaction(move |transaction| {
            transaction.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('project-alpha',$1,'Project Alpha','1970-01-01T00:16:40Z',1,'1970-01-01T00:16:40Z')", [&path])?;
            transaction.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('w1111111111111111','project-alpha',$1,'1970-01-01T00:16:40Z','1970-01-01T00:16:40Z')", [&path])?;
            transaction.execute_batch("INSERT INTO tasks(task_id,repository_id,seq,position,title,outcome,kind,status,created_at,created_by,updated_at) VALUES('spec','project-alpha',1,1,'Specify the workflow','Agree acceptance before implementation','improvement','in_progress','1970-01-01T00:16:40Z','fixture','1970-01-01T00:16:40Z');
                INSERT INTO decisions(decision_id,repository_id,seq,ref,aspect,title,body,created_at,created_by) VALUES('decision-quality','project-alpha',1,'QUALITY','testing','Keep release proof','Intentional release validation and user waiting are not waste.','1970-01-01T00:16:40Z','fixture');")?;
            Ok(())
        }).unwrap();
        let config = Config {
            socket_path: root.join("daemon.sock"),
            sandbox_bridge_dir: std::path::PathBuf::from("/tmp/devcoordinator2-bridge"),
            state_dir: root.join("state"),
            unit_prefix: "fixture".into(),
            slice_name: "fixture.slice".into(),
            client_group: "fixture".into(),
            port_range: (40000, 40100),
            base_domain: "example.test".into(),
            edge_uid: None,
            admin_emails: vec![],
            telegram_token_file: None,
            telegram_api: "https://api.telegram.org".into(),
            bugs_dir: root.join("bugs"),
            compose_env_allowlist_file: None,
            compose_env_authorizations: Default::default(),
            codex_usage_sources_file: None,
            codex_usage_sources: vec![],
        };
        let usage = UsageService::with_clock(
            config.clone(),
            database.clone(),
            Registry::new(database.clone()),
            Arc::new(FixtureClock),
        );
        let service = ReviewService::new(database.clone(), usage);
        Self {
            _temporary: temporary,
            database,
            repository,
            config,
            service,
            usage_peer: None,
        }
    }
}

/// The exact public sign-in resources from 8a2927a796c292e8662e4555ad012ac2791d4150.
/// Their names changed, and today's translations and namespace list evolve
/// independently. Keep these original bytes available even on shallow clones.
pub(super) fn public_sign_in_v1() -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let source =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/console-sign-in-v1");
    let base = PathBuf::from("console/locales");
    let bytes = std::fs::read(source.join("manifest.json")).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let mut files = std::collections::BTreeMap::from([(base.join("manifest.json"), bytes)]);
    assert_eq!(manifest["version"], 1);
    let locales = manifest["locales"].as_array().unwrap();
    assert_eq!(locales.len(), 47);
    for locale in locales {
        let tag = locale["tag"].as_str().unwrap();
        assert!(!tag.is_empty() && tag.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'));
        let relative = format!("{tag}/auth.json");
        assert_eq!(locale["files"]["auth"], serde_json::json!([relative]));
        let bytes = std::fs::read(source.join(format!("{tag}.json"))).unwrap();
        let mut messages: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let plural = messages
            .as_object_mut()
            .unwrap()
            .remove("retrySeconds")
            .unwrap();
        assert_eq!(plural["argument"], "count");
        let forms: std::collections::BTreeMap<String, String> =
            serde_json::from_value(plural["forms"].clone()).unwrap();
        assert!(forms.contains_key("other"));
        let messages: std::collections::BTreeMap<String, String> =
            serde_json::from_value(messages).unwrap();
        assert!(messages.contains_key("openConsole") && messages.contains_key("signIn"));
        assert!(files.insert(base.join(relative), bytes).is_none());
    }
    files
}

/// A real complete Git inventory whose trailing worktree lies beyond 64 KiB.
pub(super) fn add_large_worktree_inventory(
    repository: &std::path::Path,
    staging: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    let directory = (0..19).fold(staging.join("worktrees"), |path, index| {
        path.join(format!("{index:02}-{}", "w".repeat(180)))
    });
    std::fs::create_dir_all(&directory).unwrap();
    let mut paths = Vec::new();
    for index in 0..21 {
        let name = if index == 20 {
            "zz-trailing".into()
        } else {
            format!("worktree-{index:02}")
        };
        let path = directory.join(name);
        let output = std::process::Command::new("/usr/bin/git")
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(repository)
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--quiet",
                "--detach",
            ])
            .arg(&path)
            .arg("HEAD")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        paths.push(path);
    }
    let output = std::process::Command::new("/usr/bin/git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(repository)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let trailing = paths.last().unwrap().as_os_str().as_encoded_bytes();
    assert!(output.stdout.len() > 64 * 1024);
    assert!(
        output
            .stdout
            .windows(trailing.len())
            .position(|part| part == trailing)
            .unwrap()
            > 64 * 1024
    );
    paths
}
