//! Two ordinary v3 clients, the actual service and isolated PostgreSQL.
//! A Git include on a private FIFO lets the test hold a real worktree list
//! across the client deadline without changing the Git binary or host config.
use super::*;
use crate::{
    control_plane::ControlPlane,
    daemon::{App, DaemonEndpoint},
};
use devcoordinator2_api::{ClientContext, ResponseEnvelope};
use serde_json::Value;
use std::{fs as disk, path::PathBuf, process::Command};
use tokio::sync::watch;

const ID: &str = "sa0123456789abcdef01234567";
const OWNER: &str = "project-alpha";

struct Registration {
    fixture: Fixture,
    service: StorageService,
    target: PathBuf,
    unrelated: PathBuf,
}

fn git_init(path: &Path) {
    assert!(
        Command::new("/usr/bin/git")
            .args(["init", "--quiet"])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

impl Registration {
    fn new() -> Self {
        let (fixture, service, _) = builds::tests::setup();
        let base = fixture._temporary.path();
        let unrelated = base.join("unrelated");
        git_init(&fixture.repository);
        git_init(&unrelated);
        let uid = rustix::process::getuid().as_raw();
        fixture.database.transaction(|tx| {
            tx.execute("UPDATE repositories SET registered_by_uid=$1 WHERE repository_id=$2",
                crate::database::params![uid,OWNER])?;
            tx.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
                VALUES ('r0000000000000000',$1,'Separate repository','t',$2,'t')",
                crate::database::params![unrelated.to_str().unwrap(),uid])?;
            tx.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
                SELECT 'r'||lpad(to_hex(n),16,'0'),$1||'/'||n,'Unrelated','t',0,'t'
                FROM generate_series(1,300) AS n",[base.to_str().unwrap()])?;
            Ok(())
        }).unwrap();
        let root = base.join("generated");
        let target = root.join("output");
        disk::create_dir_all(&target).unwrap();
        disk::write(target.join("artifact.bin"), b"fixture output").unwrap();
        let configured = service
            .set_root(
                api::RootSet {
                    root_id: None,
                    expected_revision: 0,
                    repository_id: Some(OWNER.into()),
                    label: "Build fixtures".into(),
                    path: root.to_str().unwrap().into(),
                    kind: api::Kind::DependencyCache,
                },
                &worker::system_caller(),
            )
            .unwrap();
        // Keep the non-root fixture's empty process-alias and Docker inventories.
        // Marked native acceptance covers live process, mount and checkout use.
        let mut row = record(ID, service.now_ms());
        let measured = fs::measure(&target).unwrap();
        row.artifact.group_id = Some(configured.root_id);
        row.artifact.kind = api::Kind::DependencyCache;
        row.artifact.ownership = "recognized".into();
        row.resource_key = format!("fs:{}:{}", measured.device, measured.inode);
        row.ancestor_keys = target
            .ancestors()
            .skip(1)
            .map(|p| {
                let (dev, ino) = fs::identity(p).unwrap();
                format!("fs:{dev}:{ino}")
            })
            .collect();
        row.last_activity_signature = format!(
            "{}:{}:{}",
            measured.newest_modified_ns, measured.bytes, measured.entries
        );
        row.directory_baseline = measured.directory_baseline;
        row.locator = Locator::Directory {
            path: target.clone(),
            device: measured.device,
            inode: measured.inode,
            root,
            git_root: None,
        };
        save(&service, &row);
        Self {
            fixture,
            service,
            target,
            unrelated,
        }
    }

    fn request(&self) -> Value {
        json!({"artifact_id":ID,"expected_revision":1,"repository_id":OWNER,
            "effect":"rebuildable","reason":"Reviewed disposable build output"})
    }

    fn state(&self) -> (u64, String, i64) {
        let row = self.service.record(ID).unwrap();
        let query = "SELECT count(*) FROM storage_changes WHERE artifact_id=$1 AND kind='disposal'";
        let changes = self
            .fixture
            .database
            .read(|c| Ok(c.query_row(query, [ID], |r| r.get(0))?))
            .unwrap();
        assert_eq!(
            disk::read(self.target.join("artifact.bin")).unwrap(),
            b"fixture output"
        );
        (row.artifact.revision, row.artifact.ownership, changes)
    }

    async fn call(&self, params: Value) -> Result<Value, ProtocolError> {
        match crate::client::call(
            &self.fixture.config.socket_path,
            "storage.register",
            params,
            ClientContext::default(),
        )
        .await?
        {
            ResponseEnvelope::Success { data, .. } => Ok(data),
            ResponseEnvelope::Failure { error, .. } => Err(ProtocolError {
                code: error.code,
                message: error.message,
                detail: error.detail,
                recovery: error.recovery,
            }),
        }
    }

    fn serve<T>(&self, work: impl Future<Output = T>) -> T {
        let plane = ControlPlane::with_adapters(
            self.fixture.config.clone(),
            self.fixture.database.clone(),
            Arc::new(|_: &crate::access::RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap()
        .with_fixture_storage_backend(Arc::clone(&self.service.backend));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let endpoint = DaemonEndpoint::bind(&self.fixture.config.socket_path)
                .await
                .unwrap();
            let app = Arc::new(App::with_executor(None, Arc::new(plane)));
            let (stop, mut rx) = watch::channel(false);
            let server = tokio::spawn(async move { endpoint.serve(&mut rx, app).await });
            let result = work.await;
            stop.send(true).unwrap();
            server.await.unwrap().unwrap();
            result
        })
    }
}

struct DelayedGit(PathBuf);

impl DelayedGit {
    async fn reader(&self) -> disk::File {
        use std::os::unix::fs::OpenOptionsExt;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match disk::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&self.0)
                {
                    Ok(writer) => break writer,
                    Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(error) => panic!("opening Git gate: {error}"),
                }
            }
        })
        .await
        .expect("registration must check the actual owner")
    }

    fn new(root: &Path) -> Self {
        use std::io::Write;
        let fifo = root.join("delayed-include");
        assert!(
            Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let mut config = disk::OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))
            .unwrap();
        writeln!(config, "[include]\n\tpath = {}", fifo.display()).unwrap();
        Self(fifo)
    }
}

impl Drop for DelayedGit {
    fn drop(&mut self) {
        // Release all current readers, and let any later Git include see ENOENT.
        let writer = disk::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.0)
            .unwrap();
        disk::remove_file(&self.0).unwrap();
        drop(writer);
    }
}

#[test]
fn two_ordinary_clients_skip_unrelated_slow_git_and_reconcile_one_disposal_decision() {
    let reg = Registration::new();
    let (a, b, elapsed, before) = reg.serve(async {
        let delay = DelayedGit::new(&reg.unrelated);
        let start = Instant::now();
        let (a, b) = tokio::join!(reg.call(reg.request()), reg.call(reg.request()));
        let elapsed = start.elapsed();
        let before = reg.state();
        drop(delay);
        (a, b, elapsed, before)
    });
    let after = reg.state();
    eprintln!(
        "paired registration after {elapsed:?}, response codes {:?} and {:?}, state before release {before:?}, drained {after:?}",
        a.as_ref().err().map(|e| e.code),
        b.as_ref().err().map(|e| e.code)
    );
    assert_eq!(
        before, after,
        "a registration wrote after its client had returned"
    );
    assert!(elapsed < Duration::from_secs(9));
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert_eq!(first["revision"], 2);
    assert_eq!(after, (2, "cleanup_owned".into(), 1));
    reg.serve(async {
        assert_eq!(reg.call(reg.request()).await.unwrap(), first);
        let mut other = reg.request();
        other["reason"] = json!("Different authorization");
        let error = reg.call(other).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageConflict);
        inspect_only(&error);
    });
    assert_eq!(reg.state(), after);
}

fn inspect_only(error: &ProtocolError) {
    let advice = error
        .recovery
        .as_ref()
        .expect("offer read-only reconciliation");
    assert!(!advice.retryable && !advice.waitable);
    assert_eq!(advice.options.len(), 1);
    assert_eq!(
        advice.options[0].operation.as_deref(),
        Some("storage.artifact.get")
    );
    assert_eq!(advice.options[0].target.as_deref(), Some(ID));
}

#[test]
fn current_authority_and_dependency_protections_survive_approval_and_reconciliation() {
    let reg = Registration::new();
    let mut row = reg.service.record(ID).unwrap();
    let mut dependency = record("dependency", reg.service.now_ms());
    dependency.artifact.protected = true;
    row.artifact
        .dependencies
        .push(dependency.artifact.artifact_id.clone());
    save(&reg.service, &dependency);
    save(&reg.service, &row);
    let initial = reg.state();
    reg.serve(async {
        let client=ClientContext{
            identity:Some("unverified@example.invalid".into()),
            ..ClientContext::default()
        };
        let denied=crate::client::call(&reg.fixture.config.socket_path, "storage.register", reg.request(), client).await.unwrap();
        assert!(matches!(denied,ResponseEnvelope::Failure{error,..} if error.code==ErrorCode::PermissionDenied));
        let mut other=reg.request();
        other["repository_id"]=json!("r0000000000000000");
        let error=reg.call(other).await.unwrap_err();
        assert_eq!(error.code,ErrorCode::StorageBlocked);
        assert_eq!(error.message,"ownership_conflict");
        let mut unknown=reg.request();
        unknown["effect"]=json!("unknown");
        assert_eq!(reg.call(unknown).await.unwrap_err().code,ErrorCode::ParamsInvalid);
        assert_eq!(reg.state(),initial);

        let saved=reg.call(reg.request()).await.unwrap();
        assert_eq!(saved["deletable"], false);
        assert_eq!(saved["reasons"],json!(["dependency_protected"]));
        let mut equivalent=reg.request();
        equivalent["reviewed_ignored_files"]=Value::Null;
        assert_eq!(reg.call(equivalent).await.unwrap(),saved);

        let mut different=reg.request();
        different["repository_id"]=Value::Null;
        let error=reg.call(different).await.unwrap_err();
        assert_eq!(error.code,ErrorCode::StorageConflict);
        inspect_only(&error);
    });
    assert_eq!(reg.state(), (2, "cleanup_owned".into(), 1));
}

#[test]
fn owner_git_timeout_returns_read_only_guidance_and_never_approves_later() {
    let reg = Registration::new();
    let initial = reg.state();
    let (elapsed, error) = reg.serve(async {
        let delay = DelayedGit::new(&reg.fixture.repository);
        let start = Instant::now();
        let error = reg.call(reg.request()).await.unwrap_err();
        let elapsed = start.elapsed();
        drop(delay);
        (elapsed, error)
    });
    eprintln!(
        "required Git probe completed after {elapsed:?} with {:?}",
        error.code
    );
    assert_eq!(reg.state(), initial);
    assert!(elapsed < Duration::from_secs(9));
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    inspect_only(&error);
}

#[test]
fn commit_lock_and_slow_audit_insert_abort_inside_the_registration_budget() {
    let reg = Registration::new();
    let initial = reg.state();
    reg.serve(async {
        let lock = crate::request_responsiveness_tests::HeldLane::locked_transaction(
            reg.fixture.database.clone(),
            "SELECT 1 FROM storage_artifacts WHERE artifact_id=$1 FOR UPDATE",
            ID.into(),
        );
        let start = Instant::now();
        let error = reg.call(reg.request()).await.unwrap_err();
        drop(lock);
        eprintln!(
            "row lock rejected after {:?} with {:?}",
            start.elapsed(),
            error.code
        );
        assert!(start.elapsed() < Duration::from_secs(9));
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        inspect_only(&error);
        assert_eq!(reg.state(), initial);

        reg.fixture
            .database
            .transaction(|tx| {
                tx.execute_batch(
                    "CREATE FUNCTION hold_disposal() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_sleep(12); RETURN NEW; END $$;
                CREATE TRIGGER hold_disposal BEFORE INSERT ON storage_changes
                FOR EACH ROW WHEN (NEW.kind='disposal') EXECUTE FUNCTION hold_disposal()",
                )?;
                Ok(())
            })
            .unwrap();
        let start = Instant::now();
        let error = reg.call(reg.request()).await.unwrap_err();
        eprintln!(
            "slow audit rejected after {:?} with {:?}",
            start.elapsed(),
            error.code
        );
        assert!(start.elapsed() < Duration::from_secs(9));
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        inspect_only(&error);
        assert_eq!(reg.state(), initial);

        reg.fixture
            .database
            .transaction(|tx| {
                tx.execute_batch(
                    "DROP TRIGGER hold_disposal ON storage_changes;
                 CREATE CONSTRAINT TRIGGER hold_disposal AFTER INSERT ON storage_changes
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
                 WHEN (NEW.kind='disposal') EXECUTE FUNCTION hold_disposal()",
                )?;
                Ok(())
            })
            .unwrap();
        let start = Instant::now();
        let error = reg.call(reg.request()).await.unwrap_err();
        eprintln!(
            "deferred commit rejected after {:?} with {:?}",
            start.elapsed(),
            error.code
        );
        assert!(start.elapsed() < Duration::from_secs(9));
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        inspect_only(&error);
    });
    assert_eq!(reg.state(), initial);
}

#[test]
fn registration_does_not_replace_new_observations_or_changed_owner_and_root() {
    let reg = Registration::new();
    let initial = reg.state();
    reg.serve(async {
        for update in [
            "UPDATE storage_artifacts SET record_json=jsonb_set(record_json,'{update_sequence}',to_jsonb(23456)) WHERE kind='dependency_cache'",
            "UPDATE repositories SET display_name='Changed' WHERE repository_id='project-alpha'",
            "UPDATE storage_roots SET revision=revision+1,root_json=jsonb_set(root_json,'{root,revision}',to_jsonb(revision+1))",
        ] {
            let delay = DelayedGit::new(&reg.fixture.repository);
            let (result, ()) = tokio::join!(reg.call(reg.request()), async {
                let writer = delay.reader().await;
                reg.fixture.database.transaction(|tx| {
                    assert_eq!(tx.execute(update, [])?, 1);
                    Ok(())
                }).unwrap();
                drop(delay);
                drop(writer);
            });
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::StorageConflict);
            inspect_only(&error);
            assert_eq!(reg.service.record(ID).unwrap().update_sequence, 23456);
            assert_eq!(reg.state(), initial);
        }
    });
    assert_eq!(reg.state(), initial);
}

#[test]
fn competing_authorizations_and_distinct_callers_cannot_borrow_a_receipt() {
    let reg = Registration::new();
    reg.serve(async {
        let mut other = reg.request();
        other["reason"] = json!("Independent authorization");
        let (a, b) = tokio::join!(reg.call(reg.request()), reg.call(other.clone()));
        let (first, failed) = match (a, b) {
            (Ok(_), Err(e)) => (reg.request(), e),
            (Err(e), Ok(_)) => (other, e),
            _ => panic!("exactly one authorization may succeed"),
        };
        assert_eq!(failed.code, ErrorCode::StorageConflict);
        inspect_only(&failed);
        let different_actor = Caller::from_client(
            1,
            rustix::process::getuid().as_raw() + 1,
            0,
            ClientContext::default(),
            None,
        )
        .unwrap();
        let error = reg
            .service
            .register(
                serde_json::from_value(first.clone()).unwrap(),
                &different_actor,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageConflict);
        inspect_only(&error);
        let query =
            "SELECT change_json FROM storage_changes WHERE artifact_id=$1 AND kind='disposal'";
        let audit = reg
            .fixture
            .database
            .read(|c| Ok(c.query_row(query, [ID], |r| r.get::<_, String>(0))?))
            .unwrap();
        assert!(!audit.contains(first["reason"].as_str().unwrap()));
        let receipt: Value = serde_json::from_str(&audit).unwrap();
        assert_eq!(receipt.as_object().unwrap().len(), 4);
        for key in ["request_sha256", "ownership_sha256"] {
            let hash = receipt[key].as_str().unwrap();
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        reg.service
            .protect(
                api::Protection {
                    artifact_id: ID.into(),
                    expected_revision: 2,
                    protected: true,
                },
                &worker::system_caller(),
            )
            .unwrap();
        let error = reg.call(first).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageConflict);
        inspect_only(&error);
    });
    assert_eq!(reg.state(), (3, "cleanup_owned".into(), 1));
}

#[test]
fn leased_alias_and_protected_child_observed_during_validation_block_adoption() {
    let reg = Registration::new();
    let initial = reg.state();
    let row = reg.service.record(ID).unwrap();
    let mut alias = record("alias", reg.service.now_ms());
    alias.resource_key.clone_from(&row.resource_key);
    save(&reg.service, &alias);
    let mut child = record("child", reg.service.now_ms());
    child.ancestor_keys.push(row.resource_key);
    save(&reg.service, &child);
    reg.serve(async {
        let delay = DelayedGit::new(&reg.fixture.repository);
        let (result, lease) = tokio::join!(reg.call(reg.request()), async {
            let writer = delay.reader().await;
            let lease = reg
                .service
                .lease(
                    api::LeaseSet {
                        lease_id: None,
                        artifact_ids: vec!["alias".into()],
                        duration_seconds: 60,
                    },
                    &worker::system_caller(),
                )
                .unwrap();
            drop(delay);
            drop(writer);
            lease
        });
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageBlocked);
        assert_eq!(error.message, "active_lease");
        assert_eq!(reg.state(), initial);
        reg.service
            .release_lease(
                api::LeaseRelease {
                    lease_id: lease.lease_id,
                },
                &worker::system_caller(),
            )
            .unwrap();
        let delay = DelayedGit::new(&reg.fixture.repository);
        let (result, ()) = tokio::join!(reg.call(reg.request()), async {
            let writer = delay.reader().await;
            reg.service
                .protect(
                    api::Protection {
                        artifact_id: "child".into(),
                        expected_revision: 1,
                        protected: true,
                    },
                    &worker::system_caller(),
                )
                .unwrap();
            drop(delay);
            drop(writer);
        });
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageBlocked);
        assert_eq!(error.message, "protected_shared_data");
        assert_eq!(reg.state(), initial);
    });
    assert_eq!(reg.state(), initial);
}

#[test]
fn queued_revalidation_ignores_distant_git_and_still_protects_new_metadata() {
    let reg = Registration::new();
    let mut row = reg.service.record(ID).unwrap();
    // The test user's intentionally empty process aliases have no ancestors.
    row.ancestor_keys.clear();
    row.artifact.ownership = "cleanup_owned".into();
    row.disposal_approved = true;
    save(&reg.service, &row);
    let job = reg
        .service
        .revalidate(
            api::Revalidate {
                artifact_id: ID.into(),
                expected_revision: 1,
                idempotency_key: "focused-refresh".into(),
            },
            &worker::system_caller(),
        )
        .unwrap();
    disk::write(reg.target.join(".env"), b"").unwrap();
    let delay = DelayedGit::new(&reg.unrelated);
    let completed = std::thread::scope(|scope| {
        let (done, completed) = std::sync::mpsc::channel();
        let service = &reg.service;
        let id = &job.job_id;
        scope.spawn(move || {
            service.execute_queued_job_for_fixture(id).unwrap();
            let _ = done.send(());
        });
        let result = completed.recv_timeout(Duration::from_secs(5));
        drop(delay);
        result
    });
    let terminal = reg.service.job(&job.job_id).unwrap();
    assert!(matches!(terminal.state, api::JobState::Failed));
    assert_eq!(
        terminal.error_code.as_deref(),
        Some("protected_source_or_credentials")
    );
    assert_eq!(terminal.receipts.len(), 1);
    assert!(reg.target.join(".env").exists());
    completed.expect("queued revalidation waited for an unrelated repository");
}

fn assert_commit_drift(change: impl FnOnce(&Registration)) {
    let reg = Registration::new();
    let initial = reg.state();
    let database = &reg.fixture.database;
    let lock = crate::request_responsiveness_tests::HeldLane::locked_transaction(
        database.clone(),
        "SELECT 1 FROM storage_scan_state WHERE singleton=$1::text::bigint FOR UPDATE",
        "1".into(),
    );
    reg.serve(async {
        let waiting =
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database()
            AND wait_event_type='Lock' AND query LIKE 'UPDATE storage_scan_state SET revision=%')";
        let (result, ()) = tokio::join!(reg.call(reg.request()), async {
            // Wait for the accepted request to reach its last write lock.
            tokio::time::timeout(Duration::from_secs(2), async {
                while !database
                    .read(|c| Ok(c.query_row(waiting, [], |row| row.get::<_, bool>(0))?))
                    .unwrap()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("registration reached the inventory revision lock");
            change(&reg);
            drop(lock);
        });
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageConflict);
        inspect_only(&error);
    });
    assert_eq!(reg.state(), initial);
}

#[test]
fn owner_replacement_during_commit_coordination_invalidates_the_decision() {
    assert_commit_drift(|reg| {
        let change = "UPDATE storage_roots SET revision=revision+1,
            root_json=jsonb_set(root_json,'{root,revision}',to_jsonb(revision+1))";
        reg.fixture
            .database
            .transaction(|tx| {
                assert_eq!(tx.execute(change, [])?, 1);
                Ok(())
            })
            .unwrap();
    });
}

#[test]
fn physical_replacement_during_commit_coordination_invalidates_the_decision() {
    assert_commit_drift(|reg| {
        let original = reg.target.with_file_name("previous");
        disk::rename(&reg.target, &original).unwrap();
        disk::create_dir(&reg.target).unwrap();
        disk::copy(
            original.join("artifact.bin"),
            reg.target.join("artifact.bin"),
        )
        .unwrap();
    });
}

#[test]
fn new_rollback_source_during_commit_coordination_invalidates_the_decision() {
    assert_commit_drift(|reg| {
        let deploy="INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,
            spec_fingerprint,spec_json,state,previous_generation,created_at,created_by_uid,client,updated_at)
            VALUES('d1111111111111111','project-alpha','w1111111111111111','web','checkout',
            'fixture','{}','stopped',1,'t',1,'fixture','t')";
        let generation="INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state)
            VALUES('d1111111111111111',1,'fixture',0,$1,'fixture','t','current')";
        let origin = "INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path)
            VALUES('d1111111111111111',1,$1,$2)";
        let selected = reg.fixture._temporary.path().join("immutable");
        let worktree_id = crate::ids::worktree_id(&reg.target).unwrap();
        reg.fixture
            .database
            .transaction(|tx| {
                tx.execute(deploy, [])?;
                tx.execute(generation, [selected.to_str().unwrap()])?;
                tx.execute(origin, [worktree_id.as_str(), reg.target.to_str().unwrap()])?;
                Ok(())
            })
            .unwrap();
    });
}

#[test]
fn scoped_context_keeps_all_nested_checkout_authority_and_refreshes_active_holds() {
    let reg = Registration::new();
    let temp = reg.fixture._temporary.path();
    let main = temp.join("primary");
    let other = temp.join("dependency");
    let outer = temp.join("enclosing");
    let inner = outer.join("linked");
    let target = inner.join("output");
    let child = target.join("consumer");
    let git = |root: &Path, args: &[&str]| {
        assert!(
            Command::new("/usr/bin/git")
                .current_dir(root)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    for root in [&main, &other] {
        git_init(root);
        git(root, &["commit", "-qm", "fixture", "--allow-empty"]);
    }
    for (root, path) in [(&main, &outer), (&main, &inner), (&other, &child)] {
        git(
            root,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
            ],
        );
    }
    let caller = worker::system_caller();
    let registry = crate::repository::Registry::new(reg.fixture.database.clone());
    let register = |p: &Path| registry.register(p, caller.uid, caller.gid).unwrap();
    let first = register(&main);
    let second = register(&other);
    let linked = [register(&outer), register(&inner), register(&child)];
    assert_eq!(linked[0].repository_id, first.repository_id);
    assert_eq!(linked[1].repository_id, first.repository_id);
    assert_eq!(linked[2].repository_id, second.repository_id);
    let mut row = record("overlap", reg.service.now_ms());
    row.artifact.repository_id = Some(first.repository_id);
    let (device, inode) = fs::identity(&target).unwrap();
    row.locator = Locator::Directory {
        path: target.clone(),
        device,
        inode,
        root: inner.clone(),
        git_root: Some(main.clone()),
    };
    row.private_aliases = vec![target];
    let full = reg.service.context().unwrap();
    native::WORKTREE_READS.set(Some(Vec::new()));
    let scoped = reg.service.context_for_artifact(&row, None).unwrap();
    let reads = native::WORKTREE_READS.take().unwrap();
    assert_eq!(reads.len(), 2);
    assert!(reads.contains(&main) && reads.contains(&other));
    assert_eq!(scoped.registered_worktrees, full.registered_worktrees);
    for (owner, path) in linked.iter().zip([&outer, &inner, &child]) {
        let key = (owner.repository_id.clone(), path.to_owned());
        assert!(scoped.git_worktrees.contains(&key) && full.git_worktrees.contains(&key));
        assert!(!scoped.git_worktree_gaps.contains(&owner.repository_id));
        assert_eq!(
            scoped.registered_worktrees.get(&key),
            Some(&owner.worktree_id)
        );
        assert!(!scoped.active_worktrees.contains(path));
        let current = path.join(".devcoordinator/test/current");
        disk::create_dir_all(&current).unwrap();
        disk::write(current.join("summary.json"), b"incomplete").unwrap();
    }
    let fresh = reg.service.context_for_artifact(&row, None).unwrap();
    let mut binding = crate::storage::lifecycle::CheckoutBinding {
        retained_ignored_copy: None,
        project_id: "fixture".into(),
        repository_id: linked[1].repository_id.clone(),
        physical_repository_id: linked[1].repository_id.clone(),
        worktree_id: linked[1].worktree_id.clone(),
        revision: 1,
        path: inner.clone(),
        canonical_path: main.clone(),
        primary_path: main.clone(),
        protected_role: None,
        lifecycle: "active".into(),
        branch_name: None,
        task_id: None,
    };
    native::WORKTREE_READS.set(Some(Vec::new()));
    let review = reg
        .service
        .context_for_checkouts(std::slice::from_ref(&binding))
        .unwrap();
    let reads = native::WORKTREE_READS.take().unwrap();
    assert_eq!(reads.len(), 2);
    assert!(reads.contains(&main) && reads.contains(&other));
    assert_eq!(review.registered_worktrees, full.registered_worktrees);
    for path in [&outer, &inner, &child] {
        assert!(fresh.active_worktrees.contains(path));
        assert!(review.active_worktrees.contains(path));
    }
    // Unknown ownership falls back to the full context, never a partial one.
    binding.worktree_id = "stale".into();
    native::WORKTREE_READS.set(Some(Vec::new()));
    let uncertain = reg.service.context_for_checkouts(&[binding]).unwrap();
    assert_eq!(
        native::WORKTREE_READS.take().unwrap().len(),
        full.repositories.len()
    );
    assert_eq!(uncertain.active_worktrees, review.active_worktrees);
}
