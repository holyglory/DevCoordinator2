//! Exact prospective consent for an expired legacy test fixture, separate from final removal consent.
mod fixture_cache;

use super::{CheckoutBinding, Context, HostBackend, SourceScope};
use crate::database::{DatabaseError, OptionalExtension, params};
use crate::storage::checkout_sources::ReviewedEntryIdentity;
use crate::storage::{db_error, evidence, hash};
use crate::test_state::TestRunStore;
use devcoordinator2_api::{ProtocolError, results::TestStatus};
use devcoordinator2_executor_protocol::{
    CheckPhase, ExecutionPlan, ExecutionReport, LeafStatus, RunStatus,
};
use rustix::fs::{Mode, OFlags, openat};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const CURRENT: &str = ".devcoordinator/test/current";
const RECOGNIZED_PRODUCER: &str = "ac7f337edb74250438e6926700c4578218f350ec";
const DEFAULT_DESCRIPTOR: &str = "database-shared-37a8eec1ce19687d.json";
const SETUP: &str = "postgres-setup-37a8eec1ce19687d";
const CLEANUP: &str = "postgres-cleanup-37a8eec1ce19687d";
const MAX_DESCRIPTOR: u64 = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assessment {
    kind: String,
    project_id: String,
    repository_id: String,
    worktree_id: String,
    run_id: String,
    producer_source: String,
    native_scope: String,
    terminal_plan_sha256: String,
    terminal_summary_sha256: String,
    terminal_report_sha256: String,
    owner_receipt_sha256: String,
    relative_path: String,
    sha256: String,
    device: u64,
    inode: u64,
    size: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    mtime_ns: String,
    ctime_ns: String,
    custody_receipt_sha256: String,
    user_consent_source: String,
    #[serde(default)]
    reviewed_v8_cache: Option<fixture_cache::Review>,
}

fn sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn owner_citation(value: &str) -> bool {
    let Some((origin, digest)) = value.split_once("#user-message-sha256-") else {
        return false;
    };
    !origin.is_empty() && !origin.chars().any(char::is_whitespace) && sha256_hex(digest)
}

fn timestamp(seconds: i64, ns: i64) -> String {
    (i128::from(seconds) * 1_000_000_000 + i128::from(ns)).to_string()
}

impl Assessment {
    fn binds(&self, binding: &CheckoutBinding, run: &str, owner: u32) -> bool {
        self.kind == "expired_postgresql_fixture_disposal"
            && self.project_id == binding.project_id
            && self.repository_id == binding.repository_id
            && self.worktree_id == binding.worktree_id
            && self.run_id == run
            && self.native_scope == "default"
            && self.producer_source == RECOGNIZED_PRODUCER
            && self.relative_path == format!("{CURRENT}/{DEFAULT_DESCRIPTOR}")
            && self.uid == owner
            && owner != 0
            && self.mode == 0o600
            && self.size > 0
            && self.size <= MAX_DESCRIPTOR
            && sha256_hex(&self.custody_receipt_sha256)
            && sha256_hex(&self.sha256)
            && owner_citation(&self.user_consent_source)
    }

    fn file_matches(&self, st: &Metadata) -> bool {
        st.is_file()
            && st.nlink() == 1
            && st.dev() == self.device
            && st.ino() == self.inode
            && st.uid() == self.uid
            && st.gid() == self.gid
            && st.mode() & 0o7777 == self.mode
            && st.len() == self.size
            && timestamp(st.mtime(), st.mtime_nsec()) == self.mtime_ns
            && timestamp(st.ctime(), st.ctime_nsec()) == self.ctime_ns
    }
}

// Read only approved fixed basenames through a previously opened no-follow current directory.
fn read_bound(
    parent: &File,
    name: &str,
    max: u64,
    approved: impl FnOnce(&Metadata) -> bool,
) -> Option<(Metadata, Vec<u8>)> {
    let file = File::from(
        openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()?,
    );
    let st = file.metadata().ok()?;
    if !st.is_file() || st.nlink() != 1 || st.len() > max || !approved(&st) {
        return None;
    }
    let mut bytes = Vec::new();
    (&file).take(max + 1).read_to_end(&mut bytes).ok()?;
    let end = file.metadata().ok()?;
    (bytes.len() as u64 == st.len()
        && end.len() == st.len()
        && end.ctime() == st.ctime()
        && end.ctime_nsec() == st.ctime_nsec())
    .then_some((st, bytes))
}

// Return only the port. No values are returned in error text, evidence or log records.
fn local_port(bytes: &[u8]) -> Option<u16> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "UPPERCASE")]
    struct LocalFixture<'a> {
        pghost: &'a str,
        pgport: &'a str,
        pguser: &'a str,
        pgpassword: &'a str,
        pgdatabase: &'a str,
        database_url: &'a str,
    }
    let env: LocalFixture<'_> = serde_json::from_slice(bytes).ok()?;
    let identifier = |value: &str| {
        !value.is_empty()
            && value.len() <= 63
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    };
    let port = env.pgport.parse::<u16>().ok().filter(|p| *p != 0)?;
    (env.pghost == "127.0.0.1"
        && env.pgport == port.to_string()
        && identifier(env.pguser)
        && identifier(env.pgdatabase)
        && env.pgpassword.len() == 32
        && env
            .pgpassword
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && env.database_url
            == format!(
                "postgresql://{}:{}@127.0.0.1:{port}/{}",
                env.pguser, env.pgpassword, env.pgdatabase
            ))
    .then_some(port)
}

fn socket_tables_clear(port: u16) -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().all(|p| {
        let Ok(raw) = std::fs::read_to_string(p) else {
            return false;
        };
        raw.lines().skip(1).all(|s| {
            let fields: Vec<_> = s.split_whitespace().take(3).collect();
            fields.len() == 3
                && fields[1..3].iter().all(|v| {
                    v.rsplit_once(':')
                        .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
                        .is_some_and(|p| p != port)
                })
        })
    })
}

impl HostBackend {
    pub(super) fn include_retired_database_descriptor(
        &self,
        sources: &mut SourceScope,
        binding: &CheckoutBinding,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        let root = &binding.path;
        if context.active_worktrees.contains(root)
            || binding.protected_role.is_some()
            || binding.task_id.is_some()
        {
            return Ok(());
        }
        let store = TestRunStore;
        let Ok(Some(current)) = store.open_current(root) else {
            return Ok(());
        };
        // Most checkouts have no such descriptor. Never open its content on this fast path.
        if !rustix::fs::statat(
            &current,
            DEFAULT_DESCRIPTOR,
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        )
        .is_ok_and(|s| s.st_mode & libc::S_IFMT == libc::S_IFREG)
        {
            return Ok(());
        }
        let title = format!(
            "Verify expired test database disposal for {}",
            binding.worktree_id
        );
        let physical = binding.physical_repository_id.clone();
        let decision = self
            .database
            .read(move |database| {
                database
                    .query_row(
                        "SELECT technical_note FROM decisions
                 WHERE repository_id=$1 AND title=$2 AND aspect='data' AND superseded_by IS NULL
                 ORDER BY seq DESC LIMIT 1",
                        params![physical, title],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .map(Option::flatten)
                    .map_err(DatabaseError::from)
            })
            .map_err(db_error)?;
        let Some(proof) = decision
            .as_deref()
            .and_then(|s| serde_json::from_str::<Assessment>(s).ok())
        else {
            return Ok(());
        };
        let Ok(Some(summary)) = store.read_current_summary(root) else {
            return Ok(());
        };
        let owner = summary.execution_uid.unwrap_or(summary.caller_uid);
        let cutoff = context.now_ms.saturating_sub(
            context
                .retention_age_seconds
                .max(28 * 24 * 3600)
                .saturating_mul(1000),
        );
        if !proof.binds(binding, &summary.run_id, owner)
            || summary.status == TestStatus::Running
            || !context
                .repositories
                .iter()
                .any(|r| r.id == binding.physical_repository_id && r.execution_uid == owner)
        {
            return Ok(());
        }
        let verified_input = |name, expected: &str| {
            let (_, bytes) =
                read_bound(&current, name, 4 * 1024 * 1024, |stat| stat.uid() == owner)?;
            (hash(&bytes) == expected).then_some(bytes)
        };
        if !verified_input("summary.json", &proof.terminal_summary_sha256)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .is_some_and(|parsed: devcoordinator2_api::results::TestSummary| parsed == summary)
        {
            return Ok(());
        }
        let Some(plan) = verified_input("check-plan.json", &proof.terminal_plan_sha256)
            .and_then(|bytes| ExecutionPlan::from_json(&bytes).ok())
        else {
            return Ok(());
        };
        let Some(exec) = plan.fixture_program.as_deref().map(Path::new) else {
            return Ok(());
        };
        let stamp = exec
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        if plan.run_id != proof.run_id
            || plan.test != summary.test
            || exec.file_name() != Some("devcoordinator2-executor".as_ref())
            || !stamp.is_some_and(|s| {
                s.strip_prefix(RECOGNIZED_PRODUCER)
                    .is_some_and(|v| v.starts_with('-'))
            })
            || !self.matches_current_plan_origin(binding, Path::new(&plan.worktree_root))?
            || plan.environment_files.is_empty()
            || !plan
                .environment_files
                .values()
                .all(|n| n == DEFAULT_DESCRIPTOR)
            || ![(SETUP, CheckPhase::Setup), (CLEANUP, CheckPhase::Cleanup)]
                .iter()
                .all(|(name, phase)| {
                    plan.checks.iter().any(|check| {
                        check.name == *name
                            && check.phase == *phase
                            && check.command.as_ref().is_some_and(|argv| {
                                argv.iter().map(String::as_str).eq([
                                    plan.fixture_program.as_deref().unwrap_or_default(),
                                    "fixture",
                                    *name,
                                ])
                            })
                    })
                })
        {
            return Ok(());
        }
        let origin = Path::new(&plan.worktree_root);
        let Some(report) = verified_input("check-report.json", &proof.terminal_report_sha256)
            .and_then(|bytes| ExecutionReport::from_json(&bytes).ok())
        else {
            return Ok(());
        };
        // A cancelled executor can retain its last in-progress report. Require
        // the independently terminal history and the actual stopped fixture ID
        // before accepting that exact, separately approved snapshot.
        let cleanup = report
            .checks
            .iter()
            .find(|c| c.name == CLEANUP)
            .map(|c| c.status);
        let interrupted_cleanup = matches!(
            summary.status,
            TestStatus::Cancelled | TestStatus::Interrupted | TestStatus::TimedOut
        ) && report.status == RunStatus::Running
            && report.finished_at.is_none()
            && cleanup == Some(LeafStatus::Running);
        let finished_cleanup = matches!(
            (&summary.status, &report.status),
            (TestStatus::Passed, RunStatus::Passed) | (TestStatus::Failed, RunStatus::Failed)
        ) && report.finished_at == summary.finished_at
            && cleanup == Some(LeafStatus::Passed);
        if Path::new(&plan.current_dir) != origin.join(CURRENT)
            || Path::new(&plan.log_dir)
                != origin
                    .join(".devcoordinator/test/logs/runs")
                    .join(&proof.run_id)
            || report.run_id != proof.run_id
            || report.test != summary.test
            || report.started_at != summary.started_at
            || !(interrupted_cleanup || finished_cleanup)
            || report.source_digest != plan.source_digest
            || report.config_digest != plan.config_digest
            || !report
                .checks
                .iter()
                .any(|c| c.name == SETUP && c.status == LeafStatus::Passed)
        {
            return Ok(());
        }
        let Ok(history) = store.read_history(root) else {
            return Ok(());
        };
        if history.iter().any(|entry| !entry.finished_before(cutoff)) {
            return Ok(());
        }
        let mut matches = history.iter().filter(|h| h.run_id == proof.run_id);
        if !matches.next().is_some_and(|h| {
            h.test == summary.test
                && h.status == summary.status
                && h.started_at == summary.started_at
                && h.finished_at == summary.finished_at
        }) || matches.next().is_some()
        {
            return Ok(());
        }
        let Ok(retries) = store.read_evidence(root) else {
            return Ok(());
        };
        let runs: std::collections::BTreeSet<_> =
            history.iter().map(|r| r.run_id.as_str()).collect();
        if retries
            .iter()
            .any(|entry| !runs.contains(entry.run_id.as_str()))
        {
            return Ok(());
        }
        if evidence::checkout_runs_are_protected(&self.database, root, &runs)? {
            return Ok(());
        }
        let Some((st, descriptor)) =
            read_bound(&current, DEFAULT_DESCRIPTOR, MAX_DESCRIPTOR, |st| {
                proof.file_matches(st)
            })
        else {
            return Ok(());
        };
        let Some(port) = local_port(&descriptor) else {
            return Ok(());
        };
        if st.mtime() < 0
            || u64::try_from(st.mtime())
                .unwrap_or(u64::MAX)
                .saturating_mul(1000)
                >= cutoff
            || hash(&descriptor) != proof.sha256
            || !socket_tables_clear(port)
        {
            return Ok(());
        }
        let Some((list_stat, list)) = read_bound(&current, "containers.json", 8192, |st| {
            st.uid() == owner && st.mode() & 0o7777 == 0o600
        }) else {
            return Ok(());
        };
        let Ok(ids) = serde_json::from_slice::<Vec<String>>(&list) else {
            return Ok(());
        };
        if hash(&list) != proof.owner_receipt_sha256
            || (interrupted_cleanup && ids.is_empty())
            || ids.iter().any(|s| !sha256_hex(s))
        {
            return Ok(());
        }
        let run = &proof.run_id;
        // Docker receives the generated key for this shared fixture. Its
        // human-facing scope is "default", whose hash supplies the suffix.
        let producer_name = format!(
            "devcoordinator2-test-{}-postgres-shared-37a8eec1ce19687d",
            run.trim_start_matches('t')
        );
        let mut filters = vec![
            format!("name=^/{producer_name}$"),
            format!("label=devcoordinator2.run={run}"),
            format!("label=devcoordinator2.worktree={}", binding.worktree_id),
            format!("publish={port}"),
        ];
        filters.extend(ids.iter().map(|s| format!("id={s}")));
        for filter in filters {
            if !self
                .docker_output(vec![
                    "ps".into(),
                    "--all".into(),
                    "--quiet".into(),
                    "--no-trunc".into(),
                    "--filter".into(),
                    filter,
                ])
                .is_ok_and(|v| v.trim().is_empty())
            {
                return Ok(());
            }
        }
        let source = binding.worktree_id.clone();
        let referenced =
            self.database
                .read(move |database| {
                    database.query_row(
                "SELECT EXISTS(SELECT 1 FROM generation_source_origins WHERE worktree_id=$1
                               UNION ALL SELECT 1 FROM deployments WHERE worktree_id=$1)",
                [source], |row| row.get::<_,bool>(0),
            ).map_err(DatabaseError::from)
                })
                .map_err(db_error)?;
        if referenced {
            return Ok(());
        }
        if let Some(cache) = &proof.reviewed_v8_cache {
            cache.include(sources, &current, owner, st.gid(), cutoff);
        }
        let base = Path::new(CURRENT);
        sources.allow_reviewed_entry(
            base.join(DEFAULT_DESCRIPTOR),
            ReviewedEntryIdentity::from(&st),
            Some(Sha256::digest(&descriptor).into()),
        );
        sources.allow_reviewed_entry(
            base.join("containers.json"),
            ReviewedEntryIdentity::from(&list_stat),
            Some(Sha256::digest(&list).into()),
        );
        sources
            .manual_losses
            .insert("expired_test_database_credentials");
        Ok(())
    }
}
