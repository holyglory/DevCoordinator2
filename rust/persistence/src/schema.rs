//! Ordered, hash-bound PostgreSQL migrations, shared by daemon and cutover tool.

use crate::{Error, Persistence, Result};
use sha2::{Digest, Sha256};

pub const LEGACY_SCHEMA_VERSION: u32 = 34;
pub const DATABASE_SCHEMA_VERSION: u32 = 42;
pub const MIGRATIONS: &[(i64, &str, &str)] = &[
    (
        1,
        "authority",
        include_str!("../migrations/0001_authority.sql"),
    ),
    (
        2,
        "invariants_search",
        include_str!("../migrations/0002_invariants_search.sql"),
    ),
    (
        3,
        "defaults",
        include_str!("../migrations/0003_defaults.sql"),
    ),
    (
        4,
        "maintenance",
        include_str!("../migrations/0004_maintenance.sql"),
    ),
    (
        5,
        "review_reminder_projection",
        include_str!("../migrations/0005_review_reminder_projection.sql"),
    ),
    (
        6,
        "log_retention_projection",
        include_str!("../migrations/0006_log_retention_projection.sql"),
    ),
    (
        7,
        "evidence_protection_projections",
        include_str!("../migrations/0007_evidence_protection_projections.sql"),
    ),
    (
        8,
        "storage_query_projections",
        include_str!("../migrations/0008_storage_query_projections.sql"),
    ),
    (
        9,
        "retention_publication",
        include_str!("../migrations/0009_retention_publication.sql"),
    ),
    (
        10,
        "storage_repository_owner",
        include_str!("../migrations/0010_storage_repository_owner.sql"),
    ),
    (
        11,
        "protection_metadata",
        include_str!("../migrations/0011_protection_metadata.sql"),
    ),
    (
        12,
        "compact_json_bounds",
        include_str!("../migrations/0012_compact_json_bounds.sql"),
    ),
    (
        13,
        "compact_json_restore_path",
        include_str!("../migrations/0013_compact_json_restore_path.sql"),
    ),
    (
        14,
        "storage_gin_pending",
        include_str!("../migrations/0014_storage_gin_pending.sql"),
    ),
    (
        15,
        "generation_source_origins",
        include_str!("../migrations/0015_generation_source_origins.sql"),
    ),
    (
        16,
        "usage_operation_contexts",
        include_str!("../migrations/0016_usage_operation_contexts.sql"),
    ),
    (
        17,
        "project_explorer",
        include_str!("../migrations/0017_project_explorer.sql"),
    ),
    (
        18,
        "repository_relocation",
        include_str!("../migrations/0018_repository_relocation.sql"),
    ),
    (
        19,
        "project_checkout_artifacts",
        include_str!("../migrations/0019_project_checkout_artifacts.sql"),
    ),
    (
        20,
        "relocation_consumers",
        include_str!("../migrations/0020_relocation_consumers.sql"),
    ),
    (
        21,
        "legacy_generation_origin_worktrees",
        include_str!("../migrations/0021_legacy_generation_origin_worktrees.sql"),
    ),
    (
        22,
        "project_refresh_observation",
        include_str!("../migrations/0022_project_refresh_observation.sql"),
    ),
    (
        23,
        "relocation_module_members",
        include_str!("../migrations/0023_relocation_module_members.sql"),
    ),
    (
        24,
        "storage_relocation_lookup",
        include_str!("../migrations/0024_storage_relocation_lookup.sql"),
    ),
    (
        25,
        "deployment_record_recoveries",
        include_str!("../migrations/0025_deployment_record_recoveries.sql"),
    ),
    (
        26,
        "storage_scan_pages",
        include_str!("../migrations/0026_storage_scan_pages.sql"),
    ),
    (
        27,
        "managed_builds",
        include_str!("../migrations/0027_managed_builds.sql"),
    ),
    (
        28,
        "agent_hub_inbox",
        include_str!("../migrations/0028_agent_hub_inbox.sql"),
    ),
    (
        29,
        "storage_history_lookup",
        include_str!("../migrations/0029_storage_history_lookup.sql"),
    ),
    (
        30,
        "checkout_storage_paths",
        include_str!("../migrations/0030_checkout_storage_paths.sql"),
    ),
    (
        31,
        "persistent_agent",
        include_str!("../migrations/0031_persistent_agent.sql"),
    ),
    (
        32,
        "telegram_sketches",
        include_str!("../migrations/0032_telegram_sketches.sql"),
    ),
    (
        33,
        "execution_hosts",
        include_str!("../migrations/0033_execution_hosts.sql"),
    ),
    (
        34,
        "sketch_conversations",
        include_str!("../migrations/0034_sketch_conversations.sql"),
    ),
    (
        35,
        "telegram_alerts",
        include_str!("../migrations/0035_telegram_alerts.sql"),
    ),
    (
        36,
        "telegram_models",
        include_str!("../migrations/0036_telegram_models.sql"),
    ),
    (
        37,
        "telegram_history",
        include_str!("../migrations/0037_telegram_history.sql"),
    ),
    (
        38,
        "telegram_decisions",
        include_str!("../migrations/0038_telegram_decisions.sql"),
    ),
    (
        39,
        "telegram_replies",
        include_str!("../migrations/0039_telegram_replies.sql"),
    ),
    (
        40,
        "telegram_files",
        include_str!("../migrations/0040_telegram_files.sql"),
    ),
    (
        41,
        "project_bare_worktrees",
        include_str!("../migrations/0041_project_bare_worktrees.sql"),
    ),
];

pub fn migrate(database: &Persistence) -> Result<()> {
    database.maintenance_transaction(|tx| {
        tx.query_row("SELECT pg_advisory_xact_lock(29162844963183701)",[],|_|Ok(()))?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS dc2_schema_migrations(version BIGINT PRIMARY KEY,name TEXT NOT NULL,sha256 TEXT NOT NULL,applied_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp())")?;
        let highest:Option<i64>=tx.query_row("SELECT max(version) FROM dc2_schema_migrations",[],|r|r.get(0))?;
        if highest.is_some_and(|v|v>MIGRATIONS.last().unwrap().0) {return Err(Error::Migration("target schema is newer than this executable".into()));}
        for (version,name,sql) in MIGRATIONS {
            let digest=crate::hex(&Sha256::digest(sql.as_bytes()));
            let recorded=tx.query_row("SELECT sha256 FROM dc2_schema_migrations WHERE version=$1",[*version],|r|r.get::<_,String>(0));
            match recorded {
                Ok(recorded) if recorded==digest=>continue,
                Ok(_)=>return Err(Error::Migration(format!("migration {version} differs from its applied source"))),
                Err(Error::QueryReturnedNoRows)=>{},
                Err(e)=>return Err(e),
            }
            tx.execute_batch(sql)?;
            tx.execute("INSERT INTO dc2_schema_migrations(version,name,sha256) VALUES($1,$2,$3)",crate::params![version,name,digest])?;
        }
        Ok(())
    })
}
