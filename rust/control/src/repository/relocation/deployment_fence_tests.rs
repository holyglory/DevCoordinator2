//! Intentionally isolated PostgreSQL admission logic. Indirect consumers are
//! retained in prepare snapshots; these tests exercise exact-ID fencing without
//! substituting a fake runtime pass for the separate native transfer journeys.
use super::*;

struct World {
    _temporary: tempfile::TempDir,
    database: Database,
    registry: Registry,
}

impl World {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let database = Database::open(temporary.path().join("admission.fixture")).unwrap();
        database.transaction(|connection| {
            connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('r-target','/fixture/target','Target','t',1000,'t'),('r-other','/fixture/other','Other','t',1000,'t')",[])?;
            connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('w-target','r-target','/fixture/target/linked','t','t'),('w-sibling','r-target','/fixture/target/sibling','t','t'),('w-other','r-other','/fixture/other','t','t')",[])?;
            connection.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES('p-fence','Fixture','fence','t','t','fixture')",[])?;
            connection.execute("INSERT INTO repository_relocations(relocation_id,project_id,repository_id,worktree_id,old_path,new_path,moves_repository_root,idempotency_key,request_json,fingerprint,native_json,state,checkout_revision,actor_uid,prepared_at) VALUES('m-fence','p-fence','r-target','w-target','/fixture/target/linked','/fixture/new',false,'fence','{}',$1,$2,'prepared',2,1000,'t')",("f".repeat(64),serde_json::json!({"fingerprint_version":4,"consumers":[{"deployment_id":"d-affected"},{"deployment_id":"d-cross-repository"}]}).to_string()))?;
            Ok(())
        }).unwrap();
        let registry = Registry::new(database.clone());
        Self {
            _temporary: temporary,
            database,
            registry,
        }
    }

    fn admitted(&self, repository: &str, worktree: &str, deployment: &str) -> bool {
        self.registry
            .ensure_deployment_execution_available(repository, worktree, deployment)
            .is_ok()
    }
}

#[test]
fn pending_moves_fence_exact_indirect_consumers_and_allow_unrelated_deployments() {
    let world = World::new();
    // A repository-only lookup has no way to fence an indirectly bound
    // deployment owned by another repository. Exact retained IDs supply it.
    assert!(world.registry.ensure_execution_available("r-other").is_ok());
    assert!(!world.admitted("r-target", "w-target", "d-direct"));
    assert!(!world.admitted("r-target", "w-sibling", "d-affected"));
    assert!(!world.admitted("r-other", "w-other", "d-cross-repository"));
    assert!(world.admitted("r-target", "w-sibling", "d-unrelated"));
    assert!(world.admitted("r-other", "w-other", "d-unrelated"));
    assert!(world.admitted("r-other", "w-other", "d-affected-suffix"));
    assert!(world.admitted("r-other", "w-other", "prefix-d-affected"));
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE repository_relocations SET state='verified' WHERE relocation_id='m-fence'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(!world.admitted("r-target", "w-sibling", "d-affected"));
    for state in ["cancelled", "committed"] {
        world
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE repository_relocations SET state=$1 WHERE relocation_id='m-fence'",
                    [state],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(world.admitted("r-target", "w-target", "d-direct"));
        assert!(world.admitted("r-target", "w-sibling", "d-affected"));
        assert!(world.admitted("r-other", "w-other", "d-cross-repository"));
    }
}

#[test]
fn root_and_legacy_moves_retain_repository_wide_execution_fencing() {
    let world = World::new();
    world.database.transaction(|connection| {connection.execute("UPDATE repository_relocations SET moves_repository_root=true WHERE relocation_id='m-fence'",[])?;Ok(())}).unwrap();
    assert!(!world.admitted("r-target", "w-sibling", "d-unrelated"));
    assert!(world.admitted("r-other", "w-other", "d-unrelated"));
    for version in [None, Some(1_u32), Some(2)] {
        let mut native = serde_json::json!({"consumers":[]});
        if let Some(version) = version {
            native["fingerprint_version"] = version.into();
        }
        world.database.transaction(|connection| {connection.execute("UPDATE repository_relocations SET moves_repository_root=false,native_json=$1 WHERE relocation_id='m-fence'",[native.to_string()])?;Ok(())}).unwrap();
        assert!(!world.admitted("r-target", "w-sibling", "d-unrelated"));
        assert!(world.admitted("r-other", "w-other", "d-unrelated"));
    }
}
