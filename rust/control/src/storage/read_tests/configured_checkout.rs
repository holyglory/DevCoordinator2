//! Real registered worktrees, configured storage and PostgreSQL. Only the
//! Docker observer is isolated. Git runs as the non-root fixture principal.
use super::{
    relocation_lock_scope::{git, principal},
    *,
};
use crate::{
    access::Caller, platform::FixedClock, repository::Registry, storage::builds::tests::setup,
};
use std::{fs, os::unix::fs::chown};

fn run(service: &StorageService, job: api::Job) -> api::Job {
    service.execute_queued_job_for_fixture(&job.job_id).unwrap();
    service.job(&job.job_id).unwrap()
}

fn refresh(service: &StorageService, caller: &Caller, id: &str, key: &str) -> api::Job {
    run(
        service,
        service
            .revalidate(
                api::Revalidate {
                    artifact_id: id.into(),
                    expected_revision: service.artifact(id).unwrap().revision,
                    idempotency_key: key.into(),
                },
                caller,
            )
            .unwrap(),
    )
}

fn cleanup(service: &StorageService, caller: &Caller, id: &str, key: &str, aged: bool) -> api::Job {
    let plan = service
        .plan(
            api::PlanRequest {
                artifact_ids: vec![id.to_owned()],
                atomic: None,
                automatic: false,
                include_persistent_data: false,
            },
            caller,
        )
        .unwrap();
    assert!(plan.ready, "{key}: {:?}", plan.items[0].blockers);
    assert_eq!(plan.items[0].requires_revalidation, aged);
    service
        .start(
            api::Start {
                plan_id: plan.plan_id,
                idempotency_key: key.into(),
            },
            caller,
        )
        .unwrap()
}

fn held(job: &api::Job, id: &str, expected: &str) {
    assert!(matches!(job.state, api::JobState::Failed));
    assert_eq!(job.reclaimed_bytes, 0);
    assert_eq!(job.receipts.len(), 1);
    let item = &job.receipts[0];
    assert_eq!(item.artifact_id, id);
    assert_eq!(item.status, "blocked");
    assert!(item.removed_at_ms.is_none() && item.space_change.is_none());
    assert_eq!(item.code.as_deref(), Some(expected));
    let advice = job
        .recovery
        .as_ref()
        .expect("next inspection for an exact hold");
    assert_eq!(advice.reason, expected);
    assert!(!advice.retryable && !advice.waitable && advice.example.is_none());
    assert_eq!(
        advice.options[0].operation.as_deref(),
        Some("storage.artifact.get")
    );
    assert_eq!(advice.options[0].target.as_deref(), Some(id));
}

#[test]
#[ignore = "requires root process visibility and an isolated non-root Git/PostgreSQL fixture"]
fn configured_output_in_a_registered_linked_checkout_revalidates_exactly() {
    let caller = principal();
    let (fixture, mut service, _) = setup();
    let temp = fixture._temporary.path();
    let main = temp.join("primary");
    let enclosing = temp.join("enclosing");
    let linked = enclosing.join("linked");
    fs::create_dir(&main).unwrap();
    for path in [temp, &main] {
        chown(path, Some(caller.uid), Some(caller.gid)).unwrap();
    }
    git(&main, &["init", "-q", "-b", "main"], &caller);
    fs::write(main.join(".gitignore"), "/target/\n").unwrap();
    chown(main.join(".gitignore"), Some(caller.uid), Some(caller.gid)).unwrap();
    git(&main, &["add", ".gitignore"], &caller);
    git(&main, &["commit", "-qm", "source"], &caller);
    git(
        &main,
        &[
            "worktree",
            "add",
            "-qb",
            "enclosing",
            enclosing.to_str().unwrap(),
        ],
        &caller,
    );
    git(
        &main,
        &["worktree", "add", "-qb", "work", linked.to_str().unwrap()],
        &caller,
    );
    let registry = Registry::new(fixture.database.clone());
    let repo = registry.register(&main, caller.uid, caller.gid).unwrap();
    let outer = registry
        .register(&enclosing, caller.uid, caller.gid)
        .unwrap();
    let copy = registry.register(&linked, caller.uid, caller.gid).unwrap();
    assert_eq!(repo.repository_id, copy.repository_id);
    assert_ne!(repo.worktree_id, copy.worktree_id);
    assert_eq!(outer.repository_id, copy.repository_id);
    assert_ne!(outer.worktree_id, copy.worktree_id);
    let root = linked.join("target/debug/incremental");
    let target = root.join("disposable");
    let sibling = root.join("keep");
    let controls = root.join("cache[1]");
    for path in [
        linked.join("target"),
        linked.join("target/debug"),
        root.clone(),
        target.clone(),
        sibling.clone(),
        controls.clone(),
    ] {
        fs::create_dir(&path).unwrap();
        chown(&path, Some(caller.uid), Some(caller.gid)).unwrap();
    }
    for path in [&target, &sibling, &controls] {
        let output = path.join("data");
        fs::write(&output, "fixture output").unwrap();
        chown(output, Some(caller.uid), Some(caller.gid)).unwrap();
    }
    let registration = service
        .set_root(
            api::RootSet {
                root_id: None,
                expected_revision: 0,
                label: "Incremental cache".into(),
                path: root.to_str().unwrap().into(),
                kind: api::Kind::BuildOutput,
                repository_id: Some(repo.repository_id.clone()),
            },
            &caller,
        )
        .unwrap();
    let scan = service
        .scan(
            api::Scan {
                root: Some(api::ScanRoot {
                    root_id: registration.root_id.clone(),
                    expected_revision: registration.revision,
                }),
                repository_id: Some(repo.repository_id.clone()),
                idempotency_key: "observe-registered-root".into(),
            },
            &caller,
        )
        .unwrap();
    service
        .execute_queued_job_for_fixture(&scan.job_id)
        .unwrap();
    let mut rows = service.inventory(api::List::default()).unwrap().artifacts;
    assert_eq!(rows.len(), 3);
    let found = rows.remove(rows.iter().position(|a| a.name == "disposable").unwrap());
    assert_eq!(found.group_id.as_ref(), Some(&registration.root_id));
    assert!(
        service
            .record(&found.artifact_id)
            .unwrap()
            .configured_checkout
            .is_some()
    );
    let adopted = service
        .register(
            api::Register {
                artifact_id: found.artifact_id.clone(),
                expected_revision: found.revision,
                repository_id: Some(repo.repository_id.clone()),
                effect: api::Effect::Rebuildable,
                reviewed_ignored_files: None,
                reason: "Disposable fixture only".into(),
            },
            &caller,
        )
        .unwrap();
    let now = service.clock.now_utc();
    service.clock = Arc::new(FixedClock(now + time::Duration::hours(3)));
    let plan = || {
        service
            .plan(
                api::PlanRequest {
                    artifact_ids: vec![adopted.artifact_id.clone()],
                    atomic: None,
                    automatic: false,
                    include_persistent_data: false,
                },
                &caller,
            )
            .unwrap()
    };
    let old = plan();
    assert!(
        old.ready && old.items[0].requires_revalidation,
        "{:?}",
        old.items[0].blockers
    );
    let check = service
        .revalidate(
            api::Revalidate {
                artifact_id: adopted.artifact_id.clone(),
                expected_revision: adopted.revision,
                idempotency_key: "refresh-linked-ignored-output".into(),
            },
            &caller,
        )
        .unwrap();
    service
        .execute_queued_job_for_fixture(&check.job_id)
        .unwrap();
    let result = service.job(&check.job_id).unwrap();
    assert!(
        matches!(result.state, api::JobState::Completed),
        "linked output held: {:?}",
        result.error_code
    );
    assert_eq!(result.receipts[0].status, "revalidated");
    assert_eq!(result.reclaimed_bytes, 0);
    assert!(target.join("data").is_file() && sibling.join("data").is_file());
    let ready = plan();
    assert!(ready.ready && !ready.items[0].requires_revalidation);
    let job = service
        .start(
            api::Start {
                plan_id: ready.plan_id,
                idempotency_key: "remove-linked-ignored-output".into(),
            },
            &caller,
        )
        .unwrap();
    service.execute_queued_job_for_fixture(&job.job_id).unwrap();
    assert_eq!(
        service.job(&job.job_id).unwrap().receipts[0].status,
        "removed"
    );
    assert!(!target.exists() && sibling.join("data").is_file());

    // Simulate the original private row without a Git owner. A fresh scoped
    // observation can bind unchanged output without replacing the ID or approval.
    let found = rows.iter().find(|row| row.name == "cache[1]").unwrap();
    let id = found.artifact_id.as_str();
    service
        .register(
            api::Register {
                artifact_id: id.into(),
                expected_revision: found.revision,
                repository_id: Some(repo.repository_id.clone()),
                effect: api::Effect::Rebuildable,
                reviewed_ignored_files: None,
                reason: "Isolated control".into(),
            },
            &caller,
        )
        .unwrap();
    let scoped = service.record(id).unwrap();
    let remove_proof = |id: &str| {
        fixture
            .database
            .transaction(|db| {
                let rows = db.execute(
                    "UPDATE storage_artifacts SET record_json=record_json-'configured_checkout'
                 WHERE artifact_id=$1",
                    [id],
                )?;
                assert_eq!(rows, 1);
                Ok(())
            })
            .unwrap()
    };
    remove_proof(id);
    let missing = "configured_checkout_revalidation_required";
    let job = cleanup(&service, &caller, id, "old-scan-aged", true);
    held(&run(&service, job), id, missing);
    let old = service.record(id).unwrap();
    assert!(old.configured_checkout.is_none());
    let migrated = refresh(&service, &caller, id, "old-shape-verified");
    assert_eq!(migrated.receipts[0].status, "revalidated");
    let current = service.record(id).unwrap();
    assert_eq!(current.configured_checkout, scoped.configured_checkout);
    assert_eq!(current.locator, old.locator);
    assert_eq!(current.fingerprint, old.fingerprint);
    assert!(current.disposal_approved && current.disposal_reason == old.disposal_reason);
    assert_eq!(current.artifact.revision, old.artifact.revision + 1);
    remove_proof(id);
    let job = cleanup(&service, &caller, id, "old-scan-fresh", false);
    held(&run(&service, job), id, missing);
    assert_eq!(
        refresh(&service, &caller, id, "fresh-old-shape-verified").receipts[0].status,
        "revalidated"
    );

    // The path contains a literal glob. Only the linked index tracks the file
    // and only after the actual ready plan was accepted.
    let job = cleanup(&service, &caller, id, "added-after-plan", false);
    let file = "target/debug/incremental/cache[1]/data";
    git(
        &linked,
        &["--literal-pathspecs", "add", "-f", "--", file],
        &caller,
    );
    held(&run(&service, job), id, "tracked_source");
    held(
        &refresh(&service, &caller, id, "tracked-in-index"),
        id,
        "tracked_source",
    );
    git(
        &linked,
        &["commit", "-qm", "protect output as source"],
        &caller,
    );
    git(
        &linked,
        &["--literal-pathspecs", "rm", "-q", "--cached", "--", file],
        &caller,
    );
    held(
        &refresh(&service, &caller, id, "tracked-in-head"),
        id,
        "tracked_source",
    );
    git(
        &linked,
        &["commit", "-qm", "fixture no longer tracks output"],
        &caller,
    );
    assert_eq!(
        refresh(&service, &caller, id, "no-longer-source").receipts[0].status,
        "revalidated"
    );
    // The outer checkout can independently add a tracked path underneath
    // the inner checkout during the final filesystem walk. Earlier Git
    // checks and the directory metadata do not capture this change.
    let outer_path = "linked/target/debug/incremental/cache[1]/data";
    let job = cleanup(&service, &caller, id, "tracked-by-parent", false);
    let owner = enclosing.clone();
    let user = caller.clone();
    crate::storage::native::GENERATED_FINAL_CHECK.set(Some(Box::new(move || {
        git(&owner, &["update-index", "--add", "--", outer_path], &user);
    })));
    let late = run(&service, job);
    assert!(
        crate::storage::native::GENERATED_FINAL_CHECK
            .take()
            .is_none()
    );
    held(&late, id, "tracked_source");
    assert!(controls.join("data").is_file());
    git(
        &enclosing,
        &["update-index", "--force-remove", "--", outer_path],
        &caller,
    );
    assert_eq!(
        refresh(&service, &caller, id, "outer-untracked").receipts[0].status,
        "revalidated"
    );

    // The physical directory remains unchanged while a nearer, unregistered
    // repository appears between approval and mandatory refresh.
    service.clock = Arc::new(FixedClock(now + time::Duration::hours(6)));
    let job = cleanup(&service, &caller, id, "nested-after-plan", true);
    let nested = linked.join("target/debug");
    git(&nested, &["init", "-q", "-b", "main"], &caller);
    held(&run(&service, job), id, "git_owner_unknown");
    fs::rename(nested.join(".git"), temp.join("saved-nested.git")).unwrap();
    assert_eq!(
        refresh(&service, &caller, id, "registered-again").receipts[0].status,
        "revalidated"
    );

    // Git's list alone cannot replace a registration that moved after review.
    let job = cleanup(&service, &caller, id, "moved-registration", false);
    let register_at = |path: &std::path::Path| {
        fixture
            .database
            .transaction(|db| {
                assert_eq!(
                    db.execute(
                        "UPDATE worktrees SET worktree_path=$1 WHERE worktree_id=$2",
                        (path.to_str().unwrap(), &copy.worktree_id)
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap()
    };
    register_at(&temp.join("other"));
    held(&run(&service, job), id, "git_owner_unknown");
    register_at(&linked);
    assert_eq!(
        refresh(&service, &caller, id, "binding-restored").receipts[0].status,
        "revalidated"
    );
    assert_eq!(fs::read(controls.join("data")).unwrap(), b"fixture output");

    service.clock = Arc::new(FixedClock(now + time::Duration::hours(9)));
    let job = run(
        &service,
        cleanup(&service, &caller, id, "aged-exact-output", true),
    );
    assert_eq!(job.receipts[0].status, "removed");
    assert_eq!(job.refreshed_plan_ids.len(), 1);
    assert!(!controls.exists() && sibling.join("data").is_file());
    assert_eq!(
        service.job(&migrated.job_id).unwrap().receipts[0].status,
        "revalidated"
    );

    // A changed legacy output cannot acquire a fresh owner proof with
    // continuing approval, through either a targeted check or a rescan.
    let keep = rows.iter().find(|row| row.name == "keep").unwrap();
    let id = keep.artifact_id.as_str();
    service
        .register(
            api::Register {
                artifact_id: id.into(),
                expected_revision: keep.revision,
                repository_id: Some(repo.repository_id.clone()),
                effect: api::Effect::Rebuildable,
                reviewed_ignored_files: None,
                reason: "Legacy fixture".into(),
            },
            &caller,
        )
        .unwrap();
    remove_proof(id);
    fs::write(sibling.join("data"), b"new fixture contents").unwrap();
    let changed = refresh(&service, &caller, id, "old-content-changed");
    assert_eq!(
        changed.receipts[0].code.as_deref(),
        Some("activity_changed")
    );
    assert!(service.record(id).unwrap().configured_checkout.is_none());
    let rescan = service
        .scan(
            api::Scan {
                root: Some(api::ScanRoot {
                    root_id: registration.root_id,
                    expected_revision: registration.revision,
                }),
                repository_id: Some(repo.repository_id),
                idempotency_key: "observe-changed-output".into(),
            },
            &caller,
        )
        .unwrap();
    run(&service, rescan);
    let changed = service.record(id).unwrap();
    assert!(changed.configured_checkout.is_some() && !changed.disposal_approved);
    assert_eq!(
        fs::read(sibling.join("data")).unwrap(),
        b"new fixture contents"
    );
}
