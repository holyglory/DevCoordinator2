//! Exercise the reviewed disposition of old interrupted native logs with no retry evidence.
use super::*;
use crate::test_state::{TestRunStore, initial_summary, terminal_status};
use devcoordinator2_api::results::TestStatus;
use devcoordinator2_executor_protocol::{ProofKind, ValidationTier};
use std::os::unix::fs::PermissionsExt;

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn explicit_review_recovers_empty_interrupted_logs_before_checkout_disposal() {
    let fixture = CheckoutFixture::new();
    let root = &fixture.checkout;
    let actor = caller();
    fixture.now.store(1_797_000_000_000, Ordering::Relaxed);
    let test = root.join(".devcoordinator/test");
    fs::create_dir_all(&test).unwrap();
    let logs = test.join("logs");
    let runs = logs.join("runs");
    let inputs = [
        (
            "t20261016T092203Z-d340b6",
            "2026-10-16T09:22:03Z",
            "2026-10-16T09:37:13Z",
            vec![
                "selection-equivalence",
                "schema",
                "types",
                "postgres-setup-37a8eec1ce19687d",
            ],
        ),
        (
            "t20261016T211456Z-97523c",
            "2026-10-16T21:14:56Z",
            "2026-10-16T21:25:00Z",
            vec![
                "evidence-services",
                "types",
                "postgres-setup-37a8eec1ce19687d",
            ],
        ),
    ];
    fixture.fixture.database.call(|c| {
        c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('feature-checkout','project-alpha',$1,'t','t')",[root.to_string_lossy().as_ref()])?;
        Ok(())
    }).unwrap();
    for (id, started, finished, _) in &inputs {
        let mut summary = initial_summary(
            id,
            "scope",
            started,
            actor.uid,
            "codex",
            ProofKind::Complete,
            Vec::new(),
            None,
            ValidationTier::Release,
        );
        terminal_status(
            &mut summary,
            TestStatus::TimedOut,
            (*finished).into(),
            900.0,
            None,
            None,
        );
        TestRunStore
            .record_history(root, &summary, actor.uid, actor.gid)
            .unwrap();
    }
    own_fixture_tree(fixture.fixture._temporary.path());
    fs::create_dir_all(&runs).unwrap();
    fs::write(logs.join("maintenance.lock"), []).unwrap();
    fs::set_permissions(
        logs.join("maintenance.lock"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    for dir in [&logs, &runs] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o711)).unwrap();
    }
    for (id, started, _, checks) in &inputs {
        let run = runs.join(id);
        let epoch =
            time::OffsetDateTime::parse(started, &time::format_description::well_known::Rfc3339)
                .unwrap()
                .unix_timestamp()
                * 1000;
        fs::create_dir_all(run.join("checks")).unwrap();
        for check in checks {
            fs::create_dir(run.join("checks").join(check)).unwrap();
        }
        fs::write(run.join("run.json"),serde_json::to_vec(&serde_json::json!({"schema":2,"run_id":id,"test":"scope","started_at_epoch_ms":epoch,"finished_at_epoch_ms":null,"status":"running","complete":false})).unwrap()).unwrap();
        fs::write(run.join("active.lock"), []).unwrap();
        own_fixture_tree(&run);
        for dir in [&run, &run.join("checks")] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        for check in checks {
            fs::set_permissions(
                run.join("checks").join(check),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        for n in ["run.json", "active.lock"] {
            fs::set_permissions(run.join(n), fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    let review = fixture.review_checkout_with_current_owners();
    let plan = review
        .plan
        .unwrap_or_else(|| panic!("manual plan unavailable: {:?}", review.job.error_code));
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert!(plan.requires_approval && !plan.ready);
    assert!(
        plan.targets[0]
            .possible_data_loss
            .iter()
            .any(|v| v == "interrupted_run_lifecycle_metadata")
    );
    assert_eq!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &actor)
            .unwrap_err()
            .message,
        "exact_data_loss_approval_required"
    );
    let first = runs.join(inputs[0].0);
    let manifest = first.join("run.json");
    let original = fs::read(&manifest).unwrap();
    let review_plan = || {
        let reply = fixture.review_checkout_with_current_owners();
        let reviewed = reply
            .plan
            .unwrap_or_else(|| panic!("fixture plan failed: {:?}", reply.job.error_code));
        assert!(reviewed.blockers.is_empty(), "{:?}", reviewed.blockers);
        reviewed
    };
    let assert_kept = |case: &str| {
        let reviewed = fixture.review_checkout_with_current_owners();
        assert!(
            reviewed
                .plan
                .as_ref()
                .is_none_or(|p| !p.blockers.is_empty()),
            "{case}"
        );
        assert!(manifest.exists(), "{case}");
    };
    // Removing only the durable private copy after approval changes no source bytes.
    // Revalidation must not recreate its own missing authorization.
    let consent = fixture.approve(&plan);
    fixture
        .fixture
        .database
        .call(|c| {
            let count = c.execute(
                "DELETE FROM storage_jobs WHERE kind='interrupted_log_custody'",
                [],
            )?;
            assert_eq!(count, 2);
            Ok(())
        })
        .unwrap();
    fixture.assert_rejected(fixture.start(&plan, Some(consent.receipt_id)));
    assert!(root.exists() && manifest.exists());
    fixture
        .fixture
        .database
        .read(|c| {
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM storage_jobs WHERE kind='interrupted_log_custody'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .unwrap();

    fixture.now.store(1_793_000_000_000, Ordering::Relaxed);
    assert_kept("recent terminal history");
    fixture.now.store(1_797_000_000_000, Ordering::Relaxed);
    let history_path = test.join("history.json");
    let original_history = fs::read(&history_path).unwrap();
    let mut history: serde_json::Value = serde_json::from_slice(&original_history).unwrap();
    let mut unrelated = history["runs"][0].clone();
    unrelated["run_id"] = "t20261208T010000Z-d340b7".into();
    unrelated["started_at"] = "2026-12-08T01:00:00Z".into();
    unrelated["finished_at"] = "2026-12-08T01:01:00Z".into();
    history["runs"].as_array_mut().unwrap().push(unrelated);
    fs::write(&history_path, serde_json::to_vec(&history).unwrap()).unwrap();
    assert_kept("other recent use of the checkout");
    fs::write(history_path, original_history).unwrap();
    let lease = fs::File::open(first.join("active.lock")).unwrap();
    rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    assert_kept("active native writer lock");
    drop(lease);

    let start_approved = || {
        let plan = review_plan();
        let consent = fixture.approve(&plan);
        fixture.start(&plan, Some(consent.receipt_id))
    };
    // The normal test admission check and storage worker share the exact inode fence.
    // Model its published production row without starting any process.
    let start = start_approved();
    let job = fixture
        .service
        .checkout_remove_start(start.clone(), &actor)
        .unwrap()
        .job;
    let (dev, ino) = crate::storage::fs::identity(root).unwrap();
    let key = format!("fs:{dev}:{ino}");
    fixture
        .fixture
        .database
        .call(|c| {
            c.execute(
                "UPDATE storage_jobs SET state='running' WHERE job_id=$1",
                [&job.job_id],
            )?;
            c.execute(
                "INSERT INTO storage_resource_locks(resource_key,job_id,exclusive) VALUES($1,$2,1)",
                [&key, &job.job_id],
            )?;
            Ok(())
        })
        .unwrap();
    let registry = crate::repository::Registry::new(fixture.fixture.database.clone());
    assert!(
        registry
            .ensure_test_input_execution_available(root)
            .unwrap_err()
            .message
            .contains("being removed")
    );
    registry
        .ensure_test_input_execution_available(&fixture.fixture.repository)
        .unwrap();
    fixture
        .fixture
        .database
        .call(|c| {
            c.execute(
                "DELETE FROM storage_resource_locks WHERE job_id=$1",
                [&job.job_id],
            )?;
            c.execute(
                "UPDATE storage_jobs SET state='cancelled' WHERE job_id=$1",
                [&job.job_id],
            )?;
            Ok(())
        })
        .unwrap();
    registry
        .ensure_test_input_execution_available(root)
        .unwrap();
    let start = start_approved();
    let hold = first.join("finalization.pending");
    fs::write(&hold, b"").unwrap();
    fixture.assert_rejected(start);
    assert_kept("new finalization fence after approval");
    fs::remove_file(hold).unwrap();
    let start = start_approved();
    let selected = first.join("checks/schema");
    let replacement = fixture.fixture._temporary.path().join("original-check");
    fs::rename(&selected, &replacement).unwrap();
    fs::create_dir(&selected).unwrap();
    own_fixture_tree(&selected);
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o700)).unwrap();
    fixture.assert_rejected(start);
    assert!(selected.is_dir() && replacement.is_dir());
    fs::remove_dir(&selected).unwrap();
    fs::rename(replacement, &selected).unwrap();

    let start = start_approved();
    let unknown = selected.join("operator-input");
    fs::write(&unknown, b"keep this new content").unwrap();
    fixture.assert_rejected(start);
    assert_kept("unknown nonempty child");
    assert_eq!(fs::read(&unknown).unwrap(), b"keep this new content");
    fs::remove_file(unknown).unwrap();
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o755)).unwrap();
    assert_kept("changed directory mode");
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o700)).unwrap();
    let mut altered: serde_json::Value = serde_json::from_slice(&original).unwrap();
    altered["test"] = "different".into();
    fs::write(&manifest, serde_json::to_vec(&altered).unwrap()).unwrap();
    assert_kept("manifest bound to another test");
    fs::write(&manifest, &original).unwrap();

    let start = start_approved();
    let source = root.join("source.txt");
    let original_source = fs::read(&source).unwrap();
    fs::write(&source, b"new work since approval").unwrap();
    fixture.assert_rejected(start);
    assert_eq!(fs::read(&source).unwrap(), b"new work since approval");
    fs::write(source, original_source).unwrap();

    let start = start_approved();
    let review = serde_json::json!({"experiment":{"evidenceRefs":[{"kind":"run","reference":format!("feature-checkout/{}",inputs[1].0)}],"resultEvidenceRefs":[],"baseline":{"evidenceRefs":[]},"observations":[]}}).to_string();
    fixture.fixture.database.transaction(|c| {
        c.execute("INSERT INTO review_records(record_id,revision,repository_id,window_start_ms,window_end_ms,record_json,actor,recorded_at_ms) VALUES('manual-hold',1,'project-alpha',1,2,$1,'fixture',2)",[review])?;
        c.execute("INSERT INTO review_policies(repository_id,workstream_key,interval_ms,escalation_ms,active,window_start_ms,window_end_ms,last_receipt) VALUES('project-alpha','manual-log',1,1,1,1,2,'manual-hold@1')",[])?;Ok(())
    }).unwrap();
    fixture.assert_rejected(start);
    assert_kept("new native review pin");
    fixture
        .fixture
        .database
        .call(|c| {
            c.execute(
                "DELETE FROM review_policies WHERE workstream_key='manual-log'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let plan = review_plan();
    let approval = fixture.approve(&plan);
    assert!(
        fixture
            .execute(fixture.start(&plan, Some(approval.receipt_id)))
            .targets[0]
            .fully_removed
    );
    assert!(!root.exists());
    // Each private copy remains readable even after the whole checkout is gone.
    fixture.fixture.database.read(|c| {
        let rows=c.prepare("SELECT request_json->>'original_log_manifest_json', request_json->>'original_manifest_sha256' FROM storage_jobs WHERE kind='interrupted_log_custody' ORDER BY job_id")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<crate::database::Result<Vec<_>>>()?;
        assert_eq!(rows.len(),2);
        assert!(rows.iter().any(|(s,_)|s.as_bytes()==original));
        for (text,sha) in rows {assert_eq!(crate::storage::hash(text.as_bytes()),sha);}
        Ok(())
    }).unwrap();
}
