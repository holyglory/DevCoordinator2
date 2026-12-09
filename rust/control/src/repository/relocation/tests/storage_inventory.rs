//! The relocation boundary must not expand a whole host's storage catalog to
//! discover the small set of actual in-use resources. All state is disposable.
use super::*;

const INVENTORY: i64 = 50_491;
const INTENTS: i64 = 3_101;
const LIVE: i64 = 33_942;

pub(super) fn populate(world: &World) {
    let started = Instant::now();
    world.database.transaction(|connection|{
        connection.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms) VALUES('inventory-fixture-job','cleanup','running','fixture','fixture','fixture',1000,'{}','{}',0)",[])?;
        Ok(())
    }).unwrap();
    // Realistic native directory records have private accounting aliases and
    // generated query projections. Distinct path components avoid a synthetic
    // all-identical JSON value that compresses away the affected work.
    for start in (1..=INVENTORY).step_by(1_000) {
        let end = (start + 999).min(INVENTORY);
        world.database.transaction(|connection|{
            connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,removed_at_ms,record_json,updated_at_ms) SELECT 'catalog-'||n,NULL,'build_cache',1,CASE WHEN n>33942 THEN 0 ELSE NULL END,jsonb_build_object('artifact',jsonb_build_object('artifact_id','catalog-'||n,'revision',1,'name','Native retained build '||n,'kind','build_cache','effect','rebuildable','ownership','fixture','observed_since_ms',0,'safety','needs_review','reasons','[]'::jsonb,'protected',false,'deletable',false,'automatic_eligible',false,'dependencies','[]'::jsonb,'aliases','[]'::jsonb),'locator',jsonb_build_object('type','directory','path','/fixture-unrelated/'||n||'/build','root','/fixture-unrelated','git_root','/fixture-unrelated/'||n||'/source','device',1,'inode',n),'resource_key','catalog-resource-'||n,'ancestor_keys',jsonb_build_array('catalog-root-'||(n%50)),'private_aliases',(SELECT jsonb_agg('/fixture-accounting/'||md5(n::text||'-'||a::text)||'/retained/build-cache-'||a) FROM generate_series(1,16) a),'fingerprint',md5(n::text),'last_activity_signature','fixture','discovered_effect','rebuildable','disposal_approved',false,'blockers','[]'::jsonb,'recovery_verified',false),0 FROM generate_series($1::bigint,$2::bigint) n",(start,end))?;
            Ok(())
        }).unwrap();
    }
    world.database.transaction(|connection|{
        connection.execute("INSERT INTO storage_item_intents(job_id,artifact_id,fingerprint,revision,started_at_ms) SELECT 'inventory-fixture-job','catalog-'||(CASE WHEN n<=4 THEN n ELSE n+34937 END),'fixture',1,0 FROM generate_series(1,3099)n",[])?;
        connection.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms) SELECT 'inventory-fixture-job-2',kind,state,'fixture-2',request_sha256,actor,caller_uid,job_json,request_json,created_at_ms FROM storage_jobs WHERE job_id='inventory-fixture-job'",[])?;
        connection.execute("INSERT INTO storage_item_intents(job_id,artifact_id,fingerprint,revision,started_at_ms) SELECT 'inventory-fixture-job-2','catalog-'||n,'fixture',1,0 FROM generate_series(1,2)n",[])?;
        connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) SELECT 'catalog-lease-'||n,'fixture',jsonb_build_object('artifact_ids',jsonb_build_array('catalog-'||(n+4000)),'expires_at_ms',0),0 FROM generate_series(1,42)n",[])?;
        connection.execute_batch("ANALYZE storage_artifacts; ANALYZE storage_item_intents; ANALYZE dc2_storage_lease_artifacts; ANALYZE storage_resource_locks")?;
        Ok(())
    }).unwrap();
    eprintln!(
        "inventory fixture: artifacts={INVENTORY}, live={LIVE}, intents={INTENTS}, distinct_interested=3099, live_interested=4, expired_leases=42, locks=0, setup_ms={}",
        started.elapsed().as_millis()
    );
}

#[test]
#[ignore = "root native Git/PostgreSQL; isolated realistic 50,491-row storage inventory"]
fn real_large_storage_inventory_allows_prepare_and_commit_inside_existing_database_budgets() {
    let world = World::new();
    let old = world.old.with_file_name("idle");
    let new = world.old.with_file_name("idle-moved");
    let linked = world.add_linked(&old);
    let mut request = world.request.clone();
    request.worktree_id = linked.worktree_id.clone();
    request.old_path = old.to_string_lossy().into_owned();
    request.new_path = new.to_string_lossy().into_owned();
    populate(&world);
    let first = plan(&world, &old, &new, "admission-first");
    let warm = plan(&world, &old, &new, "admission-warm");
    for proof in [&first, &warm] {
        assert!(
            (1..=12).contains(&path_expansions(&proof[0]["Plan"])),
            "scoped paths must be expanded only for the four live interested artifacts, not the whole catalog"
        );
        assert_eq!(
            catalog_sequential_scans(&proof[0]["Plan"]),
            0,
            "interested IDs must drive primary-key lookups, rather than scanning unrelated artifact rows"
        );
    }
    // A real lock must use the existing live resource-key/ancestor indexes.
    // It owns an unrelated artifact, so it must neither scan the whole catalog
    // nor turn this checkout's move into a repository-wide refusal.
    world.database.transaction(|connection|{
        connection.execute("INSERT INTO storage_resource_locks(resource_key,job_id,exclusive) VALUES('catalog-resource-10','inventory-fixture-job',1)",[])?;
        connection.execute_batch("ANALYZE storage_resource_locks")?;Ok(())
    }).unwrap();
    let locked = plan(&world, &old, &new, "admission-unrelated-lock");
    assert!((1..=15).contains(&path_expansions(&locked[0]["Plan"])));
    assert_eq!(catalog_sequential_scans(&locked[0]["Plan"]), 0);
    let started = Instant::now();
    let result = world.registry.relocate_prepare(request, &world.caller);
    eprintln!(
        "large-inventory prepare_ms={}, accepted={}",
        started.elapsed().as_millis(),
        result.is_ok()
    );
    let prepared = result.unwrap();
    git(
        &world.old,
        &[
            "worktree",
            "move",
            old.to_str().unwrap(),
            new.to_str().unwrap(),
        ],
    );
    let started = Instant::now();
    let result = world
        .registry
        .relocate_verify(World::reference(&prepared), &world.caller);
    eprintln!(
        "large-inventory verify_ms={}, accepted={}",
        started.elapsed().as_millis(),
        result.is_ok()
    );
    result.unwrap();
    let started = Instant::now();
    let result = world
        .registry
        .relocate_commit(World::reference(&prepared), &world.caller);
    eprintln!(
        "large-inventory commit_ms={}, accepted={}",
        started.elapsed().as_millis(),
        result.is_ok()
    );
    result.unwrap();
    assert_eq!(
        world
            .registry
            .register(&new, world.caller.uid, world.caller.gid)
            .unwrap()
            .worktree_id,
        linked.worktree_id
    );
    world.database.read(|connection|{
        let counts:(i64,i64,i64)=connection.query_row("SELECT (SELECT count(*) FROM storage_item_intents),(SELECT count(*) FROM storage_leases),(SELECT count(*) FROM storage_resource_locks)",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(counts,(INTENTS,42,1),"unrelated interests must remain unchanged after commit");Ok(())
    }).unwrap();
}

fn path_expansions(node: &serde_json::Value) -> u64 {
    let own = if node["Node Type"] == "Function Scan"
        && node["Function Name"] == "jsonb_array_elements_text"
    {
        node["Actual Loops"].as_u64().unwrap_or(0)
    } else {
        0
    };
    own + node["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .map(path_expansions)
        .sum::<u64>()
}

fn catalog_sequential_scans(node: &serde_json::Value) -> u64 {
    let own = if node["Node Type"] == "Seq Scan" && node["Relation Name"] == "storage_artifacts" {
        node["Actual Loops"].as_u64().unwrap_or(0)
    } else {
        0
    };
    own + node["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .map(catalog_sequential_scans)
        .sum::<u64>()
}

fn plan(world: &World, old: &Path, new: &Path, label: &str) -> serde_json::Value {
    let info = resolve_worktree(old, Some((world.caller.uid, world.caller.gid))).unwrap();
    let native = native_identity(&info).unwrap();
    let admin = world.old.join(".git").join(native.git_relative);
    let scope = serde_json::to_string(
        &storage_scopes(&[old.to_owned(), new.to_owned(), admin], false, None).unwrap(),
    )
    .unwrap();
    let now = (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    let sql = format!("EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON) {STORAGE_INTEREST_QUERY}");
    let raw = world
        .database
        .read(|connection| {
            connection
                .query_row(
                    &sql,
                    (false, &world.registered.repository_id, &scope, now),
                    |row| row.get::<_, String>(0),
                )
                .map_err(DatabaseError::from)
        })
        .unwrap();
    let proof: serde_json::Value = serde_json::from_str(&raw).unwrap();
    eprintln!(
        "{label}: execution_ms={}, shared_hits={}, path_expansions={}",
        proof[0]["Execution Time"],
        proof[0]["Plan"]["Shared Hit Blocks"],
        path_expansions(&proof[0]["Plan"])
    );
    if let Some(directory) = std::env::var_os("DC2_TEST_PERFORMANCE_EVIDENCE") {
        let path = PathBuf::from(directory).join(format!("{label}.json"));
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&path, serde_json::to_vec_pretty(&proof).unwrap()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    proof
}

#[test]
#[ignore = "root native Git/PostgreSQL; isolated realistic 50,491-row storage inventory"]
fn real_large_storage_inventory_measures_unrelated_storage_path_rebinding() {
    let world = World::new();
    populate(&world);
    let started = Instant::now();
    let result = world.database.transaction(|connection| {
        crate::storage::relocate_source_paths(
            connection,
            &world.old,
            &world.new,
            "fixture-no-matching-artifacts",
            0,
        )
    });
    eprintln!(
        "large-inventory storage_path_rebind_ms={}, accepted={}",
        started.elapsed().as_millis(),
        result.is_ok()
    );
    result.unwrap();
}

#[test]
#[ignore = "root native PostgreSQL; exact scoped lease, intent, lock and alias semantics"]
fn real_storage_interest_prefilter_preserves_every_existing_protection() {
    let world = World::new();
    world.database.transaction(|connection|{
        connection.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms) VALUES('guard-job','cleanup','running','guard','fixture','fixture',1000,'{}','{}',0)",[])?;Ok(())
    }).unwrap();
    let paths = vec![
        PathBuf::from("/fixture/checkout"),
        PathBuf::from("/fixture/moved"),
        PathBuf::from("/fixture/common/.git/worktrees/checkout"),
    ];
    // (name, location field, location, interest, repository-wide, SQL owner,
    // removed, expected refusal). Only private Git ancestors have a scoped
    // source-use exception; resource locks and cleanup intents still own them.
    for (name, field, location, interest, whole, owner, removed, expected) in [
        (
            "unleased-source",
            "path",
            "/fixture/checkout",
            "none",
            false,
            false,
            false,
            false,
        ),
        (
            "leased-source",
            "path",
            "/fixture/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "leased-child",
            "path",
            "/fixture/checkout/build",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "prefix-sibling",
            "path",
            "/fixture/checkout-other",
            "lease",
            false,
            false,
            false,
            false,
        ),
        (
            "leased-destination",
            "path",
            "/fixture/moved",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "leased-ancestor",
            "path",
            "/fixture",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "leased-private-admin",
            "path",
            "/fixture/common/.git/worktrees/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "leased-private-ancestor",
            "path",
            "/fixture/common",
            "lease",
            false,
            false,
            false,
            false,
        ),
        (
            "locked-private-ancestor",
            "path",
            "/fixture/common",
            "lock",
            false,
            false,
            false,
            true,
        ),
        (
            "ancestor-lock",
            "path",
            "/fixture/common",
            "ancestor-lock",
            false,
            false,
            false,
            true,
        ),
        (
            "unrelated-lock",
            "path",
            "/fixture/common",
            "unrelated-lock",
            false,
            false,
            false,
            false,
        ),
        (
            "intent-private-ancestor",
            "path",
            "/fixture/common",
            "intent",
            false,
            false,
            false,
            true,
        ),
        (
            "receipted-terminal-evidence",
            "path",
            "/fixture/checkout",
            "receipted-terminal",
            true,
            true,
            false,
            false,
        ),
        (
            "receipted-active-evidence",
            "path",
            "/fixture/checkout",
            "receipted-active",
            true,
            true,
            false,
            true,
        ),
        (
            "stale-intent-private-ancestor",
            "path",
            "/fixture/common",
            "stale-intent",
            false,
            false,
            false,
            true,
        ),
        (
            "expired-lease",
            "path",
            "/fixture/checkout",
            "expired-lease",
            false,
            false,
            false,
            false,
        ),
        (
            "expired-column",
            "path",
            "/fixture/checkout",
            "expired-column",
            false,
            false,
            false,
            false,
        ),
        (
            "active-column",
            "path",
            "/fixture/checkout",
            "active-column",
            false,
            false,
            false,
            true,
        ),
        (
            "source-field",
            "source",
            "/fixture/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "target-field",
            "target",
            "/fixture/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "worktree-field",
            "worktree",
            "/fixture/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "exact-private-alias",
            "alias",
            "/fixture/checkout",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "child-private-alias",
            "alias",
            "/fixture/checkout/accounting",
            "lease",
            false,
            false,
            false,
            true,
        ),
        (
            "alias-private-ancestor",
            "alias",
            "/fixture/common",
            "lease",
            false,
            false,
            false,
            false,
        ),
        (
            "locked-alias-private-ancestor",
            "alias",
            "/fixture/common",
            "ancestor-lock",
            false,
            false,
            false,
            true,
        ),
        (
            "whole-repository-owner",
            "path",
            "/unrelated",
            "lease",
            true,
            true,
            false,
            true,
        ),
        (
            "scoped-repository-owner",
            "path",
            "/unrelated",
            "lease",
            false,
            true,
            false,
            false,
        ),
        (
            "projection-owner-is-not-row-owner",
            "path",
            "/unrelated",
            "lease",
            true,
            false,
            false,
            false,
        ),
        (
            "uninterested-repository-owner",
            "path",
            "/unrelated",
            "none",
            true,
            true,
            false,
            false,
        ),
        (
            "removed-leased",
            "path",
            "/fixture/checkout",
            "lease",
            false,
            false,
            true,
            false,
        ),
        (
            "removed-locked",
            "path",
            "/fixture/checkout",
            "lock",
            false,
            false,
            true,
            false,
        ),
        (
            "removed-intent",
            "path",
            "/fixture/checkout",
            "intent",
            false,
            false,
            true,
            false,
        ),
    ] {
        let mut record = serde_json::json!({"artifact":{"artifact_id":"guard-artifact","repository_id":world.registered.repository_id},"locator":{"type":"directory","path":"/unrelated"},"resource_key":"guard-leaf","ancestor_keys":["guard-parent"],"private_aliases":[]});
        if field == "alias" {
            record["private_aliases"] = serde_json::json!([location]);
        } else {
            record["locator"][field] = location.into();
        }
        world.database.transaction(|connection|{
            connection.execute("DELETE FROM storage_item_receipts",[])?;connection.execute("DELETE FROM storage_resource_locks",[])?;connection.execute("DELETE FROM storage_item_intents",[])?;connection.execute("DELETE FROM storage_leases",[])?;connection.execute("DELETE FROM storage_artifacts",[])?;
            connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,removed_at_ms,record_json,updated_at_ms) VALUES('guard-artifact',$1,'build_cache',1,$2,$3,0)",(owner.then_some(world.registered.repository_id.clone()),removed.then_some(0_i64),record.to_string()))?;
            if matches!(interest,"lease"|"expired-lease"|"expired-column"|"active-column") {
                let expires=if matches!(interest,"expired-lease"|"expired-column"){0_i64}else{i64::MAX};
                let json_expires=if interest=="active-column" {0_i64}else{i64::MAX};
                connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) VALUES('guard-lease','fixture',$1,$2)",(serde_json::json!({"artifact_ids":["guard-artifact"],"expires_at_ms":json_expires}).to_string(),expires))?;
            }
            if interest.starts_with("receipted-") {
                connection.execute("UPDATE storage_artifacts SET kind='evidence' WHERE artifact_id='guard-artifact'",[])?;
                connection.execute("INSERT INTO storage_item_receipts(job_id,artifact_id,step,receipt_json) VALUES('guard-job','guard-artifact',0,$1)",[serde_json::json!({"artifact_id":"guard-artifact","status":"partial","code":"evidence_inventory_unavailable"}).to_string()])?;
            }
            if matches!(interest,"intent"|"stale-intent"|"receipted-active"|"receipted-terminal") {
                connection.execute("UPDATE storage_jobs SET state=$1 WHERE job_id='guard-job'",[match interest {"stale-intent"=>"completed","receipted-terminal"=>"partial",_=>"running"}])?;
                connection.execute("INSERT INTO storage_item_intents(job_id,artifact_id,fingerprint,revision,started_at_ms) VALUES('guard-job','guard-artifact','fixture',1,0)",[])?;
            }
            if matches!(interest,"lock"|"ancestor-lock"|"unrelated-lock") {
                let key=match interest {"lock"=>"guard-leaf","ancestor-lock"=>"guard-parent",_=>"other-resource"};
                connection.execute("INSERT INTO storage_resource_locks(resource_key,job_id,exclusive) VALUES($1,'guard-job',1)",[key])?;
            }
            Ok(())
        }).unwrap();
        let result = world.database.read(|connection| {
            inactive_resources(connection, &world.registered.repository_id, whole, &paths)
        });
        assert_eq!(
            result.is_err(),
            expected,
            "existing protection changed: {name}"
        );
        if expected {
            assert!(
                matches!(result,Err(DatabaseError::Domain(error)) if error.message.contains("resource lease")),
                "a guard must produce its typed refusal: {name}"
            );
        }
    }
    // Rebuilding an output can reuse its catalog ID. Its old partial job
    // finished this item, while other items in that same job stayed blocked.
    for (case, refusal) in [
        ("returned", false),
        ("same-revision", true),
        ("active-job", true),
        ("different-job-receipt", true),
        ("unconfirmed-removal", true),
        ("locked", true),
        ("leased", true),
    ] {
        world.database.transaction(|connection| {
            let item = serde_json::json!({"artifact_id":"guard-artifact","status":"removed","removed_at_ms":12});
            let mut job = serde_json::json!({"job_id":"guard-job","kind":"cleanup","state":"partial","completed_at_ms":15,"receipts":[item]});
            if case == "different-job-receipt" { job["receipts"][0]["artifact_id"]="another-item".into(); }
            if case == "active-job" { job["state"]="running".into(); }
            let mut stored = item.clone();
            if case == "unconfirmed-removal" { stored["removed_at_ms"]=serde_json::Value::Null; job["receipts"][0]=stored.clone(); }
            connection.execute("DELETE FROM storage_resource_locks WHERE job_id='guard-job'",[])?;
            connection.execute("DELETE FROM storage_leases WHERE lease_id='guard-lease'",[])?;
            connection.execute("DELETE FROM storage_item_receipts WHERE job_id='guard-job'",[])?;
            connection.execute("UPDATE storage_artifacts SET kind='build_output',repository_id=$1,removed_at_ms=NULL,revision=$2 WHERE artifact_id='guard-artifact'",(&world.registered.repository_id,if case=="same-revision"{1_i64}else{2_i64}))?;
            connection.execute("UPDATE storage_jobs SET state=$1,job_json=$2 WHERE job_id='guard-job'",(job["state"].as_str().unwrap(),job.to_string()))?;
            connection.execute("INSERT INTO storage_item_receipts(job_id,artifact_id,step,receipt_json) VALUES('guard-job','guard-artifact',0,$1)",[stored.to_string()])?;
            if case=="locked" { connection.execute("INSERT INTO storage_resource_locks(resource_key,job_id,exclusive) VALUES('guard-leaf','guard-job',1)",[])?; }
            if case=="leased" { connection.execute("INSERT INTO storage_leases(lease_id,actor,lease_json,expires_at_ms) VALUES('guard-lease','fixture',$1,$2)",(serde_json::json!({"artifact_ids":["guard-artifact"],"expires_at_ms":i64::MAX}).to_string(),i64::MAX))?; }
            Ok(())
        }).unwrap();
        let scoped = world
            .database
            .read(|c| inactive_resources(c, &world.registered.repository_id, true, &paths));
        let repository = world
            .database
            .read(|c| inactive(c, &world.registered.repository_id));
        assert_eq!(scoped.is_err(), refusal, "scoped relocation, {case}");
        assert_eq!(
            repository.is_err(),
            refusal,
            "repository relocation, {case}"
        );
    }
}

#[test]
fn storage_refusal_diagnostics_never_forward_paths_or_untrusted_record_data() {
    for raw in [
        None,
        Some(""),
        Some("not-json"),
        Some(
            r#"{"artifact_id":"/private/source","job_id":"secret/value","interest":"/private/job","record_json":{"password":"do-not-disclose"}}"#,
        ),
    ] {
        let error = storage_interest_refusal(raw);
        assert!(error.message.contains("resource lease"));
        let diagnostic: serde_json::Value = serde_json::from_str(&error.detail).unwrap();
        assert_eq!(
            diagnostic,
            serde_json::json!({"artifact_id":null,"job_id":null,"interest":"unavailable"})
        );
        assert!(
            !error.detail.contains("private")
                && !error.detail.contains("password")
                && !error.detail.contains("disclose")
        );
    }
    let error = storage_interest_refusal(Some(
        r#"{"artifact_id":"sa123","job_id":"sj456","interest":"shared_lock","locator":"/private/source"}"#,
    ));
    let diagnostic: serde_json::Value = serde_json::from_str(&error.detail).unwrap();
    assert_eq!(
        diagnostic,
        serde_json::json!({"artifact_id":"sa123","job_id":"sj456","interest":"shared_lock"})
    );
}
