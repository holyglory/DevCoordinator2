//! Selective recovery of erased managed deployment records from a verified activation.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use devcoordinator2_api::{ErrorCode, ProtocolError};
use devcoordinator2_control::database::{
    Connection, Database, DatabaseError, OptionalExtension, Row, Transaction, params,
};
use devcoordinator2_control::deployment_state::DeploymentStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MAX_SCOPE_BYTES: u64 = 64 * 1024;
const MAX_DEPLOYMENTS: usize = 64;
const POSTGRES_BACKUP: &str = "authority-before.pgdump";

#[derive(Deserialize)]
struct Scope {
    schema: u8,
    archive_sha256: String,
    deployments: Vec<Selection>,
}

#[derive(Deserialize)]
struct Selection {
    repository_id: String,
    deployment_id: String,
    name: String,
    generation_sources: Vec<GenerationIdentity>,
    #[serde(default)]
    database_sources: Vec<SavedDatabaseSource>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct GenerationIdentity {
    number: u32,
    clean_git_commit: Option<String>,
}

#[derive(Serialize)]
struct SavedGeneration {
    number: u32,
    commit_hash: Option<String>,
    dirty: bool,
    fingerprint: String,
    created_at: String,
    state: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct SavedDatabaseSource {
    component: String,
    matching_volume_candidates: u32,
}

struct SavedDeployment {
    repository_id: String,
    deployment_id: String,
    worktree_id: String,
    name: String,
    source: String,
    spec_fingerprint: String,
    spec_json: String,
    created_at: String,
    created_by_uid: u32,
    client: String,
    generation_floor: u32,
    original_current_generation: Option<u32>,
    original_previous_generation: Option<u32>,
    generations: Vec<SavedGeneration>,
    components: Vec<SavedComponent>,
    database_sources: Vec<SavedDatabaseSource>,
}

struct SavedComponent {
    name: String,
    kind: String,
    order_index: u32,
    spec_fingerprint: String,
}

pub fn run(
    transaction_dir: PathBuf,
    scope_path: &Path,
    apply_plan_sha256: Option<&str>,
    source_commit: &str,
) -> Result<Value, String> {
    if rustix::process::geteuid().as_raw() != 0 {
        return Err("offline deployment record recovery requires the local installer owner".into());
    }
    if apply_plan_sha256.is_some() {
        let current = std::env::current_exe().map_err(|_| "cannot locate recovery tooling")?;
        let manifest = crate::install::read_and_verify_manifest(
            Path::new("/etc/devcoordinator2/install-manifest.json"),
            &crate::install::HostRunner,
        )?;
        if manifest.source_commit != source_commit
            || !manifest.binaries.iter().any(|entry| {
                entry.name == "devcoordinator2-tooling" && Path::new(&entry.path) == current
            })
        {
            return Err("apply requires the verified installed recovery tooling".into());
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(scope_path)
        .map_err(|_| "cannot open the exact recovery scope")?;
    let metadata = file
        .metadata()
        .map_err(|_| "cannot inspect the recovery scope")?;
    if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o077 != 0 {
        return Err("the recovery scope must be a private root-owned regular file".into());
    }
    let mut scope = Vec::new();
    file.take(MAX_SCOPE_BYTES + 1)
        .read_to_end(&mut scope)
        .map_err(|_| "cannot read the recovery scope")?;

    let config = devcoordinator2_control::config::Config::load()
        .and_then(|config| config.postgres_config())
        .map_err(|_| "cannot load the private PostgreSQL authority configuration")?;
    let database = Database::connect_existing(&config)
        .map_err(|_| "cannot connect to the existing PostgreSQL authority")?;
    recover(&database, transaction_dir, &scope, apply_plan_sha256)
}

fn recover(
    database: &Database,
    transaction_dir: PathBuf,
    scope_bytes: &[u8],
    apply_plan_sha256: Option<&str>,
) -> Result<Value, String> {
    let scope = decode_scope(scope_bytes)?;
    let scope_sha256 = digest(scope_bytes);
    let mut plan = Sha256::new();
    plan.update(b"devcoordinator2.offline-deployment-record-recovery.v1\0");
    plan.update(scope_sha256.as_bytes());
    let plan_sha256 = hex_digest(&plan.finalize());
    if apply_plan_sha256.is_some_and(|expected| expected != plan_sha256) {
        return Err("offline recovery requires the exact prepared plan digest".into());
    }

    let archive_path = transaction_dir.join(POSTGRES_BACKUP);
    let stamp = devcoordinator2_control::persistence::backup::archive_stamp(&archive_path)
        .map_err(|_| "cannot fingerprint the saved PostgreSQL archive")?;
    if stamp.sha256 != scope.archive_sha256 {
        return Err("the saved PostgreSQL archive differs from the exact scope".into());
    }
    let request = crate::planning_backup::InspectRequest {
        transaction_dir,
        repository_id: scope.deployments[0].repository_id.clone(),
        task_ids: Vec::new(),
        include_identities: false,
    };
    let (backup, saved) = crate::planning_backup::inspect_with_sources(
        database,
        &request,
        |_| Err("offline deployment records require a native PostgreSQL archive".into()),
        |connection| read_saved(connection, &scope.deployments).map_err(safe_database_error),
    )?;
    if backup.snapshot_schema != 3
        || backup.snapshot_status != "committed"
        || backup.backup_sha256 != scope.archive_sha256
    {
        return Err(
            "offline recovery requires the exact committed PostgreSQL activation backup".into(),
        );
    }
    let apply = apply_plan_sha256.is_some();
    let work = move |transaction: &Transaction<'_>| {
        if apply {
            // The archive was read in a separate snapshot. Serialize only the
            // short validation and insertion window with deployment writes.
            transaction.execute_batch("LOCK TABLE deployments IN SHARE ROW EXCLUSIVE MODE")?;
        }
        let receipt_table = transaction.query_row(
            "SELECT to_regclass('deployment_record_recoveries') IS NOT NULL",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if apply && !receipt_table {
            return Err(invalid(
                "install the deployment recovery schema before applying the plan",
            ));
        }
        let replayed = check_live(transaction, &saved, &plan_sha256, receipt_table)?;
        if apply && !replayed {
            let now = time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|_| invalid("cannot format deployment recovery time"))?;
            for record in &saved {
                insert_offline(
                    transaction,
                    record,
                    &scope.archive_sha256,
                    &plan_sha256,
                    &now,
                )?;
            }
        }
        let state = match (apply, replayed) {
            (_, true) => "already_applied",
            (true, false) => "applied",
            (false, false) => "prepared",
        };
        Ok(json!({
            "state": state,
            "archive_sha256": scope.archive_sha256,
            "scope_sha256": scope_sha256,
            "plan_sha256": plan_sha256,
            "recovery_schema_installed": receipt_table,
            "deployments": saved.iter().map(record_summary).collect::<Vec<_>>(),
        }))
    };
    if apply {
        database.transaction(work)
    } else {
        database.read_transaction(work)
    }
    .map_err(safe_database_error)
}

fn decode_scope(bytes: &[u8]) -> Result<Scope, String> {
    if bytes.len() as u64 > MAX_SCOPE_BYTES {
        return Err("offline deployment recovery scope is too large".into());
    }
    let scope: Scope =
        serde_json::from_slice(bytes).map_err(|_| "invalid offline deployment recovery scope")?;
    if scope.schema != 1
        || !valid_hex(&scope.archive_sha256, 64)
        || scope.deployments.is_empty()
        || scope.deployments.len() > MAX_DEPLOYMENTS
    {
        return Err(
            "use the exact reviewed archive and a bounded nonempty deployment selection".into(),
        );
    }
    let mut identities = BTreeSet::new();
    for selected in &scope.deployments {
        if !valid_identity(&selected.repository_id, 'r')
            || !valid_identity(&selected.deployment_id, 'd')
            || selected.name.is_empty()
            || selected.name.len() > 256
            || !identities.insert(&selected.deployment_id)
        {
            return Err("the recovery scope has an invalid or repeated identity".into());
        }
        if selected.generation_sources.len() > 64
            || selected.generation_sources.iter().any(|generation| {
                generation.number == 0
                    || generation
                        .clean_git_commit
                        .as_ref()
                        .is_some_and(|hash| !valid_hex(hash, 40))
            })
        {
            return Err("the recovery scope has an invalid saved generation".into());
        }
        let mut databases = BTreeSet::new();
        if selected.database_sources.len() > 64
            || selected.database_sources.iter().any(|source| {
                source.component.is_empty()
                    || source.component.len() > 256
                    || !databases.insert(&source.component)
            })
        {
            return Err("the recovery scope has an invalid or repeated database source".into());
        }
    }
    Ok(scope)
}

fn read_saved(
    connection: &Connection,
    selected: &[Selection],
) -> Result<Vec<SavedDeployment>, DatabaseError> {
    let mut records = Vec::with_capacity(selected.len());
    for wanted in selected {
        let mut record = connection.query_row(
            "SELECT repository_id,deployment_id,worktree_id,name,source,spec_fingerprint,spec_json::text,created_at,created_by_uid,client,current_generation,previous_generation FROM deployments WHERE deployment_id=$1 AND repository_id=$2",
            params![wanted.deployment_id, wanted.repository_id],
            saved_row,
        ).optional()?.ok_or_else(|| invalid(format!("saved deployment {} is missing", wanted.deployment_id)))?;
        if !valid_identity(&record.worktree_id, 'w')
            || record.name != wanted.name
            || DeploymentStore::deployment_id(&record.worktree_id, &record.name, &record.source)
                != record.deployment_id
        {
            return Err(invalid(format!(
                "saved deployment {} has a different identity",
                wanted.deployment_id
            )));
        }
        record.generations = connection.prepare(
            "SELECT number,commit_hash,dirty,fingerprint,created_at,state FROM generations WHERE deployment_id=$1 ORDER BY number LIMIT 65",
        )?.query_map([&record.deployment_id], |row| Ok(SavedGeneration {
            number: row.get(0)?,
            commit_hash: row.get(1)?,
            dirty: row.get(2)?,
            fingerprint: row.get(3)?,
            created_at: row.get(4)?,
            state: row.get(5)?,
        }))?.collect::<Result<Vec<_>, _>>()?;
        let mut expected = wanted.generation_sources.clone();
        expected.sort_by_key(|generation| generation.number);
        let matches = record.generations.len() == expected.len()
            && record
                .generations
                .iter()
                .zip(&expected)
                .all(|(saved, chosen)| {
                    saved.number == chosen.number
                        && if saved.dirty {
                            chosen.clean_git_commit.is_none()
                        } else {
                            saved.commit_hash == chosen.clean_git_commit
                        }
                });
        if !matches {
            return Err(invalid(format!(
                "saved generations for {} differ from the exact selection",
                wanted.deployment_id
            )));
        }
        if let Some(last) = record.generations.last() {
            record.generation_floor = record.generation_floor.max(last.number);
        }
        record.components = connection.prepare(
            "SELECT name,type,order_index,spec_fingerprint FROM components WHERE deployment_id=$1 ORDER BY order_index,name LIMIT 65",
        )?.query_map([&record.deployment_id], |row| Ok(SavedComponent {
            name: row.get(0)?,
            kind: row.get(1)?,
            order_index: row.get(2)?,
            spec_fingerprint: row.get(3)?,
        }))?.collect::<Result<Vec<_>, _>>()?;
        if record.components.len() > 64 {
            return Err(invalid("saved deployment exceeds the component limit"));
        }
        if wanted.database_sources.iter().any(|source| {
            !record
                .components
                .iter()
                .any(|component| component.kind == "postgres" && component.name == source.component)
        }) {
            return Err(invalid(format!(
                "saved database components for {} differ from the exact selection",
                wanted.deployment_id
            )));
        }
        record.database_sources = wanted.database_sources.clone();
        records.push(record);
    }
    Ok(records)
}

fn saved_row(row: &Row) -> devcoordinator2_control::database::Result<SavedDeployment> {
    let original_current_generation: Option<u32> = row.get(10)?;
    let original_previous_generation: Option<u32> = row.get(11)?;
    Ok(SavedDeployment {
        repository_id: row.get(0)?,
        deployment_id: row.get(1)?,
        worktree_id: row.get(2)?,
        name: row.get(3)?,
        source: row.get(4)?,
        spec_fingerprint: row.get(5)?,
        spec_json: row.get(6)?,
        created_at: row.get(7)?,
        created_by_uid: row.get(8)?,
        client: row.get(9)?,
        generation_floor: original_current_generation
            .unwrap_or(0)
            .max(original_previous_generation.unwrap_or(0)),
        original_current_generation,
        original_previous_generation,
        generations: Vec::new(),
        components: Vec::new(),
        database_sources: Vec::new(),
    })
}

fn check_live(
    transaction: &Transaction<'_>,
    records: &[SavedDeployment],
    plan_sha256: &str,
    receipt_table: bool,
) -> Result<bool, DatabaseError> {
    let mut replayed = 0;
    for record in records {
        let receipt = if receipt_table {
            transaction
                .query_row(
                    "SELECT plan_sha256 FROM deployment_record_recoveries WHERE deployment_id=$1",
                    [&record.deployment_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        } else {
            None
        };
        if receipt.as_deref() == Some(plan_sha256) {
            replayed += 1;
            continue;
        }
        let exists = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM deployments WHERE deployment_id=$1 OR (worktree_id=$2 AND name=$3 AND source=$4))",
            params![record.deployment_id, record.worktree_id, record.name, record.source],
            |row| row.get::<_, bool>(0),
        )?;
        if exists || receipt.is_some() {
            return Err(invalid(format!(
                "{} has a live record or a different recovery receipt",
                record.deployment_id
            )));
        }
        let existing_grant = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM grants WHERE deployment_id=$1)",
            [&record.deployment_id],
            |row| row.get::<_, bool>(0),
        )?;
        if existing_grant {
            return Err(invalid(format!(
                "{} still has a deployment grant requiring review",
                record.deployment_id
            )));
        }
        let parent_exists = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM worktrees JOIN repositories USING(repository_id) WHERE worktree_id=$1 AND repository_id=$2 AND archived_at IS NULL AND merged_into_repository_id IS NULL)",
            params![record.worktree_id, record.repository_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !parent_exists {
            return Err(invalid(format!(
                "{} no longer has the saved repository and worktree registration",
                record.deployment_id
            )));
        }
    }
    if replayed > 0 && replayed != records.len() {
        return Err(invalid(
            "offline recovery found only part of the exact prior receipt",
        ));
    }
    Ok(replayed == records.len())
}

fn insert_offline(
    transaction: &Transaction<'_>,
    record: &SavedDeployment,
    archive_sha256: &str,
    plan_sha256: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    transaction.execute(
        "INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at,public) VALUES($1,$2,$3,$4,$5,$6,$7,'stopped',$8,$9,$10,$11,0)",
        params![record.deployment_id, record.repository_id, record.worktree_id, record.name, record.source, record.spec_fingerprint, record.spec_json, record.created_at, record.created_by_uid, record.client, now],
    )?;
    for component in &record.components {
        transaction.execute(
            "INSERT INTO components(deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,updated_at) VALUES($1,$2,$3,$4,$5,'stopped','stopped','unknown',$6)",
            params![record.deployment_id, component.name, component.kind, component.order_index, component.spec_fingerprint, now],
        )?;
    }
    let receipt = json!({
        "version": 1,
        "kind": "offline_deployment_record_recovery",
        "saved_current_generation": record.original_current_generation,
        "saved_previous_generation": record.original_previous_generation,
        "saved_generations": record.generations,
        "reviewed_database_sources": record.database_sources,
        "record": record_summary(record),
    });
    transaction.execute(
        "INSERT INTO deployment_record_recoveries(deployment_id,repository_id,worktree_id,archive_sha256,plan_sha256,generation_floor,recovered_at,receipt_json) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
        params![record.deployment_id, record.repository_id, record.worktree_id, archive_sha256, plan_sha256, record.generation_floor, now, receipt.to_string()],
    )?;
    Ok(())
}

fn record_summary(record: &SavedDeployment) -> Value {
    json!({
        "repository_id": record.repository_id,
        "deployment_id": record.deployment_id,
        "worktree_id": record.worktree_id,
        "components": record.components.len(),
        "generation_floor": record.generation_floor,
    })
}

fn valid_identity(value: &str, prefix: char) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|hash| valid_hex(hash, 16))
}

fn valid_hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn digest(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn invalid(message: impl Into<String>) -> DatabaseError {
    DatabaseError::Domain(ProtocolError::new(ErrorCode::ParamsInvalid, message))
}

fn safe_database_error(error: DatabaseError) -> String {
    match error {
        DatabaseError::Domain(error) => error.message,
        _ => "offline deployment record recovery could not verify the saved or live database contract".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPOSITORY: &str = "r0123456789abcdef";
    const WORKTREE: &str = "w0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn verified_archive_restores_only_selected_stopped_metadata_and_provenance() {
        let root = tempfile::tempdir().unwrap();
        let database = Database::open(root.path().join("authority")).unwrap();
        let schema_version = database
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            schema_version,
            devcoordinator2_api::DATABASE_SCHEMA_VERSION.to_string()
        );
        let store = DeploymentStore::new(database.clone());
        let deployment = DeploymentStore::deployment_id(WORKTREE, "preview", "worktree");
        let other = DeploymentStore::deployment_id(WORKTREE, "other", "worktree");
        let seed = [deployment.clone(), other.clone()];
        database.transaction(move |tx| {
            tx.execute("INSERT INTO repositories (repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,'/fixture','fixture','now',1,'now')", [REPOSITORY])?;
            tx.execute("INSERT INTO worktrees (worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,$2,'/fixture','now','now')", params![WORKTREE,REPOSITORY])?;
            for (id, name) in seed.iter().zip(["preview", "other"]) {
                tx.execute("INSERT INTO deployments (deployment_id,repository_id,worktree_id,name,source,domain,spec_fingerprint,spec_json,state,current_generation,previous_generation,created_at,created_by_uid,client,updated_at,ttl_expires_at,public,domain_override) VALUES($1,$2,$3,$4,'worktree','fixture.test','deployment-fingerprint','{}','running',9,8,'old',1,'fixture','old','future',1,'override.fixture.test')", params![id,REPOSITORY,WORKTREE,name])?;
                tx.execute("INSERT INTO components (deployment_id,name,type,order_index,spec_fingerprint,desired_state,state,health,generation,binding_kind,binding_identity,updated_at) VALUES($1,'web','process',0,'component-fingerprint','running','running','healthy',9,'unit','archived-unit','old')", [id])?;
                for (number, dirty) in [(8i64, 0i64), (9, 1)] {
                    tx.execute("INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES($1,$2,$3,$4,'/saved', 'saved-fingerprint','old','ready')", params![id,number,COMMIT,dirty])?;
                }
            }
            tx.execute("INSERT INTO domain_routes(deployment_id,domain,component,port,lease_id) VALUES($1,'fixture.test','web',18001,'saved-lease')", [&seed[0]])?;
            tx.execute("INSERT INTO port_assignments(deployment_id,port,component,generation,assigned_at,lease_id) VALUES($1,18001,'web',0,'old','saved-lease')", [&seed[0]])?;
            Ok(())
        }).unwrap();

        let archive = root.path().join(POSTGRES_BACKUP);
        database.backup(archive.clone()).unwrap();
        let backup_sha256 = devcoordinator2_control::persistence::backup::archive_stamp(&archive)
            .unwrap()
            .sha256;
        let header = json!({
            "schema": 3,
            "status": "committed",
            "transaction_dir": root.path(),
            "backup_sha256": backup_sha256,
        });
        use std::io::Write as _;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(root.path().join("installation-snapshot.json"))
            .unwrap()
            .write_all(header.to_string().as_bytes())
            .unwrap();
        let selection = |id: &str, name| {
            json!({
                "repository_id": REPOSITORY,
                "deployment_id": id,
                "name": name,
                "generation_sources": [
                    {"number":8,"clean_git_commit":COMMIT},
                    {"number":9,"clean_git_commit":null},
                ],
            })
        };
        let scope = |deployments| {
            serde_json::to_vec(
                &json!({"schema":1,"archive_sha256":backup_sha256,"deployments":deployments}),
            )
            .unwrap()
        };
        let chosen = scope(vec![selection(&deployment, "preview")]);
        let conflicting = scope(vec![
            selection(&deployment, "preview"),
            selection(&other, "other"),
        ]);
        let recover = |scope: &[u8], plan: Option<&str>| {
            recover(&database, root.path().to_path_buf(), scope, plan)
        };

        store.delete_rows(&deployment).unwrap();
        assert!(
            recover(&conflicting, None)
                .unwrap_err()
                .contains("live record")
        );
        assert!(store.get(&deployment).unwrap().is_none());
        let prepared = recover(&chosen, None).unwrap();
        assert_eq!(prepared["state"], "prepared");
        assert!(store.get(&deployment).unwrap().is_none());
        assert!(
            recover(&chosen, Some("wrong-plan"))
                .unwrap_err()
                .contains("plan digest")
        );
        let plan = prepared["plan_sha256"].as_str().unwrap();
        assert_eq!(recover(&chosen, Some(plan)).unwrap()["state"], "applied");

        let current = store.get(&deployment).unwrap().unwrap();
        assert_eq!(current.created_at, "old");
        assert_eq!(current.state, "stopped");
        assert_eq!(current.current_generation, None);
        assert_eq!(current.previous_generation, None);
        assert_eq!(current.domain, None);
        assert_eq!(current.domain_override, None);
        assert_eq!(current.ttl_expires_at, None);
        assert!(!current.public);
        assert_eq!(store.get(&other).unwrap().unwrap().state, "running");
        assert_eq!(
            store.recovered_generation_floor(&deployment).unwrap(),
            Some(9)
        );
        let components = store.components(&deployment).unwrap();
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].state, "stopped");
        assert_eq!(components[0].desired_state, "stopped");
        assert_eq!(components[0].binding_identity, None);
        let exact = deployment.clone();
        database
            .read(move |connection| {
                for table in [
                    "domain_routes",
                    "port_assignments",
                    "generations",
                    "compose_service_desires",
                    "grants",
                ] {
                    let count = connection.query_row(
                        &format!("SELECT count(*) FROM {table} WHERE deployment_id=$1"),
                        [&exact],
                        |row| row.get::<_, i64>(0),
                    )?;
                    assert_eq!(count, 0, "{table}");
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(
            recover(&chosen, Some(plan)).unwrap()["state"],
            "already_applied"
        );
        assert!(
            database
                .call(|c| Ok(c.execute("DELETE FROM deployment_record_recoveries", [])?))
                .is_err()
        );
    }
}
