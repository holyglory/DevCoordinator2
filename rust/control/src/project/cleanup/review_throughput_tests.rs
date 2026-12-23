use super::*;
use std::time::{Duration, Instant};
use tokio::sync::watch;

fn add_representative_files(fixture: &CheckoutFixture) -> u64 {
    let mut total_bytes = 0u64;
    let tracked = fixture.checkout.join("models");
    fs::create_dir(&tracked).unwrap();
    // A large checkout can combine many source files and tracked models.
    for index in 0..128 {
        let path = tracked.join(format!("model-{index}.dat"));
        fs::write(path, vec![index as u8; 256 * 1024]).unwrap();
        total_bytes += 256 * 1024;
    }
    git(&fixture.checkout, &["add", "models"]);
    git(
        &fixture.checkout,
        &["commit", "-qm", "representative tracked models"],
    );
    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
    let ignored = fixture.checkout.join("ignored.bin");
    fs::File::create(&ignored)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    total_bytes += 64 * 1024 * 1024;

    total_bytes
}

async fn measure_review(
    fixture: &CheckoutFixture,
    reference: removal::JobReference,
    caller: &Caller,
    shutdown: &watch::Receiver<bool>,
    total_bytes: u64,
) -> removal::RemovalPlan {
    let started = Instant::now();
    let key = format!("storage:{}", reference.job_id);
    let mut max_attempts = 0i64;
    let mut competing_latency = None;
    let mut content_started = None;
    let mut competitor_ran_during_review = false;
    let mut last_bytes = 0;
    let final_result = loop {
        assert!(
            started.elapsed() < Duration::from_secs(300),
            "review did not finish"
        );
        let current = fixture
            .service
            .checkout_remove_plan_status(reference.clone(), caller)
            .unwrap();
        assert!(current.progress.bytes_hashed >= last_bytes);
        last_bytes = current.progress.bytes_hashed;
        let attempts = fixture
            .fixture
            .database
            .read(|connection| {
                connection.query_row(
                "SELECT COALESCE(max(attempts),0) FROM coordinator_maintenance WHERE job_key=$1",
                [&key],
                |r| r.get::<_, i64>(0),
            ).map_err(Into::into)
            })
            .unwrap();
        max_attempts = max_attempts.max(attempts);
        if last_bytes > 1024 * 1024 {
            content_started.get_or_insert_with(Instant::now);
        }
        if competing_latency.is_none()
            && last_bytes > 1024 * 1024
            && fixture.storage.capacity.snapshot().unwrap().active == 1
        {
            let competing = "distinct-test-waiter";
            let capacity = &fixture.storage.capacity;
            capacity.register_run(competing, caller.uid).unwrap();
            let requested = Instant::now();
            let permit = tokio::time::timeout(
                Duration::from_secs(5),
                capacity.admit_native(competing, "test", caller.uid, shutdown.clone()),
            )
            .await
            .unwrap()
            .unwrap();
            competing_latency = Some(requested.elapsed());
            tokio::time::timeout(Duration::from_secs(5), async {
                while capacity.snapshot().unwrap().waiting == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let during = fixture
                .service
                .checkout_remove_plan_status(reference.clone(), caller)
                .unwrap();
            competitor_ran_during_review =
                matches!(during.job.state, storage_api::JobState::Running);
            assert!(during.progress.last_progress_at_ms.is_some());
            let wait = during.progress.wait.unwrap();
            assert_eq!(wait.reason, "configured_capacity");
            assert!(!wait.resumes_when.is_empty());
            capacity.record_sample(Some(20.0), Some(91.0));
            tokio::time::sleep(Duration::from_millis(10)).await;
            let later = fixture
                .service
                .checkout_remove_plan_status(reference.clone(), caller)
                .unwrap();
            let paused = later.progress.wait.unwrap();
            assert_eq!(paused.reason, "resource_pressure");
            assert!(paused.resumes_when.contains("memory"));
            assert!(paused.elapsed_ms > wait.elapsed_ms);
            assert_eq!(
                later.progress.last_progress_at_ms,
                during.progress.last_progress_at_ms
            );
            capacity.record_sample(Some(20.0), Some(20.0));
            capacity.record_sample(Some(20.0), Some(20.0));
            assert!(!capacity.snapshot().unwrap().paused);
            drop(permit);
            capacity.unregister_run(competing).unwrap();
        }
        if current.plan.is_some() {
            break current;
        }
        assert!(
            matches!(
                current.job.state,
                storage_api::JobState::Queued | storage_api::JobState::Running
            ),
            "throughput review: {}",
            review_status(&current)
        );
        tokio::time::sleep(Duration::from_millis(12)).await;
    };
    let elapsed = started.elapsed();
    let content_elapsed = content_started.unwrap().elapsed();
    assert_eq!(final_result.progress.targets_done, 1);
    assert!(final_result.progress.wait.is_none());
    assert!(final_result.progress.last_progress_at_ms.is_some());
    assert!(final_result.progress.bytes_hashed >= total_bytes);
    let plan = final_result.expect_plan("throughput review");
    assert!(plan.blockers.is_empty() && plan.requires_approval);
    assert!(competitor_ran_during_review);
    let latency = competing_latency.unwrap();
    eprintln!(
        "checkout_review_measurement physical_bytes={total_bytes} observed_bytes={last_bytes} maintenance_attempts={max_attempts} elapsed_ms={} content_ms={} competing_wait_ms={}",
        elapsed.as_millis(),
        content_elapsed.as_millis(),
        latency.as_millis()
    );
    assert!(
        max_attempts <= 64,
        "full review required {max_attempts} maintenance grants"
    );
    plan
}

fn record_consent(
    fixture: &CheckoutFixture,
    ledger: &crate::plan::PlanService,
    plan: &removal::RemovalPlan,
    caller: &Caller,
) -> removal::ApprovalReceipt {
    let note = serde_json::json!({
        "kind": "project_checkout_data_loss_consent",
        "project_id": "product",
        "plan_id": plan.plan_id,
        "fingerprint": plan.fingerprint,
        "effect": plan.effect,
        "user_consent_source": "fixture-chat:human-message-17"
    });
    let params = devcoordinator2_api::params::DecisionRecord {
        path: None,
        repository_id: Some("project-alpha".into()),
        aspect: devcoordinator2_api::params::DecisionAspect::Data,
        title: "Remove the reviewed fixture".into(),
        body: "The fixture owner accepts the exact displayed data loss.".into(),
        technical_note: Some(note.to_string()),
        r#ref: None,
        supersedes: None,
    };
    let recorded = ledger
        .record_decision(
            "project-alpha",
            params,
            &caller.actor(),
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
    fixture
        .service
        .checkout_remove_approve(
            removal::Approve {
                project_id: "product".into(),
                plan_id: plan.plan_id.clone(),
                fingerprint: plan.fingerprint.clone(),
                idempotency_key: "throughput-approved".into(),
                consent_decision_id: Some(recorded.decision_id),
            },
            caller,
        )
        .unwrap()
}

async fn remove_ahead_of_review_backlog(
    fixture: &CheckoutFixture,
    plan: &removal::RemovalPlan,
    caller: &Caller,
    shutdown: &watch::Receiver<bool>,
) {
    // Keep the sole permit occupied while an independent checkout produces a
    // backlog of read-only work. The original signed removal must get a fair
    // turn before those reviews can exhaust its five-minute authorization.
    let capacity = &fixture.storage.capacity;
    let holder = "fixture-permit";
    capacity.register_run(holder, caller.uid).unwrap();
    let hold = capacity
        .admit_native(holder, "test", caller.uid, shutdown.clone())
        .await
        .unwrap();
    let mut backlog = Vec::new();
    for index in 0..12 {
        let queued = fixture
            .service
            .checkout_remove_plan(
                removal::Plan {
                    atomic: None,
                    project_id: "product".into(),
                    expected_project_revision: 1,
                    idempotency_key: format!("backlog-{index}"),
                    targets: vec![removal::Target {
                        retained_ignored_copy: None,
                        worktree_id: "second-checkout".into(),
                        expected_revision: 1,
                    }],
                    include_absolute_paths: false,
                },
                caller,
            )
            .unwrap();
        backlog.push(queued.job.job_id);
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while capacity.snapshot().unwrap().waiting < backlog.len() as u32 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let db = fixture.fixture.database.clone();
    let queued = fixture
        .service
        .checkout_remove_plan_status(
            removal::JobReference {
                project_id: "product".into(),
                job_id: backlog[0].clone(),
            },
            caller,
        )
        .unwrap();
    assert_eq!(queued.progress.phase.as_deref(), Some("queued"));
    assert_eq!(queued.progress.wait.unwrap().reason, "configured_capacity");
    assert!(queued.progress.last_progress_at_ms.is_none());
    let ledger = crate::plan::PlanService::new(
        db.clone(),
        Arc::new(crate::plan::PostgresDeploymentEvidence::new(
            db.clone(),
            "example.invalid",
        )),
    );
    let approval = record_consent(fixture, &ledger, plan, caller);
    let started_removal = fixture
        .service
        .checkout_remove_start(fixture.start(plan, Some(approval.receipt_id)), caller)
        .unwrap();
    let removal_ref = removal::JobReference {
        project_id: "product".into(),
        job_id: started_removal.job.job_id,
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while capacity.snapshot().unwrap().waiting < (backlog.len() + 1) as u32 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let near_expiry = plan.expires_at_ms - 60_000;
    fixture.now.store(near_expiry, Ordering::SeqCst);
    let start_wait = Instant::now();
    drop(hold);
    capacity.unregister_run(holder).unwrap();
    let removed = loop {
        let elapsed_ms = start_wait.elapsed().as_millis() as u64;
        assert!(elapsed_ms < 60_000);
        fixture
            .now
            .store(near_expiry + elapsed_ms, Ordering::SeqCst);
        let r = fixture
            .service
            .checkout_remove_job(removal_ref.clone(), caller)
            .unwrap();
        if matches!(r.job.state, storage_api::JobState::Completed) {
            break r;
        }
        assert!(
            matches!(
                r.job.state,
                storage_api::JobState::Queued | storage_api::JobState::Running
            ),
            "{:?}",
            r.job
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(removed.targets[0].fully_removed && !fixture.checkout.exists());
    assert!(
        !git(
            &fixture.fixture.repository,
            &["worktree", "list", "--porcelain"]
        )
        .contains(fixture.checkout.to_str().unwrap())
    );
    let (exists_on_disk, lifecycle) = db.read(|connection| {
        connection.query_row(
            "SELECT exists_on_disk,lifecycle FROM project_checkouts WHERE worktree_id='feature-checkout'",
            [],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?)),
        ).map_err(Into::into)
    }).unwrap();
    assert!(!exists_on_disk && lifecycle == "retired");
    // The durable event cursor shows actual grant/start order; a later sampled
    // running count also includes jobs admitted while we read back the result.
    let first = format!("storage:{}:started:0", removal_ref.job_id);
    let cutoff = db
        .read(|connection| {
            connection
                .query_row(
                    "SELECT cursor FROM owned_events WHERE dedupe_key=$1",
                    [&first],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(Into::into)
        })
        .unwrap();
    let mut started_before = 0;
    for id in &backlog {
        let key = format!("storage:{id}:started:0");
        started_before += db
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT count(*) FROM owned_events WHERE dedupe_key=$1 AND cursor<$2",
                        crate::database::params![key, cutoff],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(Into::into)
            })
            .unwrap();
    }
    eprintln!(
        "checkout_removal_measurement competing_reviews={} served_before_start={started_before} removal_ms={}",
        backlog.len(),
        start_wait.elapsed().as_millis()
    );
    assert!(
        started_before <= 1,
        "more than one background review ran ahead of the signed removal"
    );
    for id in backlog {
        fixture
            .service
            .checkout_remove_plan_cancel(
                removal::JobReference {
                    project_id: "product".into(),
                    job_id: id,
                },
                caller,
            )
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
async fn accepted_checkout_review_batches_full_bytes_and_yields_to_another_run() {
    let fixture = CheckoutFixture::new();
    add_second_checkout(&fixture);
    let total_bytes = add_representative_files(&fixture);
    let caller = caller();
    fixture
        .storage
        .capacity
        .set_cap(Some(1), "fixture")
        .unwrap();
    let scheduler = Arc::new(
        crate::maintenance::Scheduler::new(fixture.fixture.database.clone(), 1, 4).unwrap(),
    );
    fixture
        .storage
        .set_maintenance_scheduler(Arc::downgrade(&scheduler));
    let review = queued_review(&fixture, "competing-checkout-review-throughput");
    let reference = removal::JobReference {
        project_id: review.project_id.clone(),
        job_id: review.job.job_id.clone(),
    };
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn({
        let service = fixture.storage.clone();
        let shutdown = shutdown.clone();
        async move { service.serve(shutdown).await }
    });
    let plan = measure_review(&fixture, reference, &caller, &shutdown, total_bytes).await;
    remove_ahead_of_review_backlog(&fixture, &plan, &caller, &shutdown).await;
    stop.send(true).unwrap();
    worker.await.unwrap();
    scheduler.shutdown_and_join();
}

fn prepare_branch_edits(fixture: &CheckoutFixture) {
    fixture.fixture.database.transaction(|connection| {
        for name in ["feature", "other"] {
            let branch = empty_branch(name, "project-alpha", name);
            connection.execute(
                "INSERT INTO project_branches(project_id,branch_id,repository_id,branch_name,record_json,updated_at,updated_by)
                 VALUES('product',$1,'project-alpha',$1,$2::jsonb,'t','fixture')",
                params![name, json(&branch)?],
            )?;
        }
        connection.execute("INSERT INTO project_branch_observations(project_id,branch_id,physical_repository_id,head,upstream,local_present,observed_at)
            SELECT project_id,'feature',physical_repository_id,head,'origin/feature',true,'t'
            FROM project_checkouts WHERE worktree_id='feature-checkout'", [])?;
        Ok(())
    }).unwrap();
}

fn edit_branch_intent(fixture: &CheckoutFixture, name: &str, expected_revision: u32) {
    update_intent(&fixture.service, name, expected_revision);
}

fn update_intent(service: &ProjectService, name: &str, expected_revision: u32) {
    service
        .update_branch(
            api::BranchUpdate {
                project_id: "product".into(),
                branch_id: name.into(),
                expected_revision,
                intent: Some(Some(format!("Updated intent {expected_revision}"))),
                outcome: None,
                owner: None,
                next_action: None,
                task_id: None,
                lifecycle: None,
            },
            &caller(),
        )
        .unwrap();
}

// Let the real worker finish its filesystem and Git walk. Interleave an editor
// before the final maintenance turn, while there is still no plan to approve.
#[track_caller]
fn finish_observed_review(
    fixture: &CheckoutFixture,
    id: &str,
    before_issue: impl FnOnce(),
) -> Result<removal::RemovalPlan, ProtocolError> {
    fixture.storage.begin_checkout_review_for_fixture(id)?;
    let mut cursor = None;
    for _ in 0..128 {
        assert!(!fixture.storage.execute_checkout_review_step(
            id,
            &mut cursor,
            Default::default()
        )?);
        let (job, request) = fixture.storage.checkout_review(id)?;
        if request.progress.targets_done == 1 {
            assert!(job.plan_id.is_none());
            before_issue();
            assert!(fixture.storage.execute_checkout_review_step(
                id,
                &mut cursor,
                Default::default()
            )?);
            let (_, saved) = fixture.storage.checkout_review(id)?;
            assert_eq!(saved.plan, request.plan);
            assert_eq!(saved.progress.bytes_hashed, request.progress.bytes_hashed);
            let status = || {
                fixture.service.checkout_remove_plan_status(
                    removal::JobReference {
                        project_id: "product".into(),
                        job_id: id.into(),
                    },
                    &caller(),
                )
            };
            let issued = status()?.expect_plan("after original review resumed");
            assert_eq!(status()?.plan.as_ref(), Some(&issued));
            return Ok(issued);
        }
    }
    panic!("native review never finished the selected checkout");
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn issued_clean_checkout_survives_an_unrelated_branch_edit() {
    let fixture = CheckoutFixture::new();
    prepare_branch_edits(&fixture);
    let plan = fixture.plan();
    edit_branch_intent(&fixture, "other", 1);
    let removed = fixture.execute(fixture.start(&plan, None));
    check_successor(&fixture, &plan, &removed, 2);
    assert!(removed.targets[0].fully_removed, "{:?}", removed.job);
    assert!(!fixture.checkout.exists());
    assert!(fixture.fixture.repository.join("source.txt").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn late_project_edit_rechecks_only_the_unstarted_checkout() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for case in [
        "selected",
        "dirty",
        "unrelated",
        "late_selected",
        "late_unrelated",
        "expired",
    ] {
        let fixture = CheckoutFixture::new();
        prepare_branch_edits(&fixture);
        let second = add_second_checkout(&fixture);
        let plan = review_group(&fixture, &["second-checkout", "feature-checkout"]);
        assert!(plan.ready && !plan.requires_approval && !plan.atomic);
        let service = fixture.service.clone();
        let first = fixture.checkout.clone();
        let prior = second.clone();
        let clock = fixture.now.clone();
        let expires = plan.expires_at_ms;
        CHECKOUT_MUTATION.set(Some((
            "feature-checkout",
            if case.starts_with("late_") || case == "expired" {
                CheckoutStep::BeforeIntent
            } else {
                CheckoutStep::BeforeGuard
            },
            Box::new(move || {
                assert!(!prior.exists());
                if case == "expired" {
                    clock.store(expires + 1, Ordering::SeqCst);
                    return;
                }
                if case == "dirty" {
                    fs::write(first.join("source.txt"), "keep this edit\n").unwrap();
                }
                update_intent(
                    &service,
                    if matches!(case, "selected" | "late_selected") {
                        "feature"
                    } else {
                        "other"
                    },
                    1,
                );
            }),
        )));
        let result = fixture.execute(fixture.start(&plan, None));
        assert_mutation_reached(case, &result);
        assert_eq!(result.job.receipts.len(), 2);
        assert_eq!(result.job.receipts[0].status, "removed");
        assert!(result.targets[0].fully_removed && result.targets[0].receipt_id.is_some());
        assert!(!second.exists());
        if matches!(case, "unrelated" | "late_unrelated" | "expired") {
            assert!(result.targets[1].fully_removed, "{:?}", result.job);
            assert!(result.targets[1].receipt_id.is_some());
            assert!(!fixture.checkout.exists());
            assert_eq!(result.job.refreshed_plan_ids.len(), 1);
            let successor = fixture
                .storage
                .stored_plan(&result.job.refreshed_plan_ids[0])
                .unwrap();
            assert_eq!(successor.predecessor_id.as_ref(), Some(&plan.plan_id));
            let fresh = successor.checkout_removal.unwrap().public;
            assert_eq!(
                fresh.project_revision,
                if case == "expired" { 1 } else { 2 }
            );
            let original = plan
                .targets
                .iter()
                .find(|t| t.worktree_id == "feature-checkout")
                .unwrap();
            assert_eq!(&fresh.targets, std::slice::from_ref(original));
            assert!(fresh.ready && !fresh.requires_approval);
        } else {
            assert!(result.job.refreshed_plan_ids.is_empty());
            assert!(!result.targets[1].fully_removed && result.targets[1].receipt_id.is_none());
            assert!(fixture.checkout.exists());
            if case == "dirty" {
                assert_eq!(
                    fs::read_to_string(fixture.checkout.join("source.txt")).unwrap(),
                    "keep this edit\n"
                );
            } else {
                assert_eq!(
                    result.job.receipts[1].code.as_deref(),
                    Some("project_changed")
                );
            }
        }
        let (_, original) = fixture
            .storage
            .checkout_job("product", &result.job.job_id)
            .unwrap();
        assert_eq!(original.public, plan);
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn issued_clean_checkout_recovers_unchanged_after_queue_delay() {
    // A prior clean plan must not authorize deletion after this clone's
    // listing failed. Its saved metadata and revision are still readable.
    {
        let fixture = CheckoutFixture::new();
        let plan = fixture.plan();
        fixture
            .fixture
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE project_checkouts SET record_json=jsonb_build_object(
                    'can_remove',false,'protection_reasons',jsonb_build_array($1::text))
                 WHERE worktree_id='feature-checkout'",
                    [crate::project::INCOMPLETE_INVENTORY],
                )?;
                Ok(())
            })
            .unwrap();
        fixture.assert_rejected(fixture.start(&plan, None));
        assert!(fixture.checkout.join("source.txt").is_file());
    }
    for queue_delay in [1_672_930, crate::storage::SAFETY_FRESH_MS - 1] {
        let fixture = CheckoutFixture::new();
        let plan = fixture.plan();
        let start = fixture.start(&plan, None);
        let queued = fixture
            .service
            .checkout_remove_start(start.clone(), &caller())
            .unwrap();
        fixture.now.fetch_add(queue_delay, Ordering::SeqCst);
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let removed = fixture
            .service
            .checkout_remove_start(start, &caller())
            .unwrap();
        assert_eq!(removed.job.job_id, queued.job.job_id);
        check_successor(&fixture, &plan, &removed, plan.project_revision);
        assert!(removed.targets[0].fully_removed, "{:?}", removed.job);
        assert!(!fixture.checkout.exists());
        assert!(fixture.fixture.repository.join("source.txt").is_file());
        let (_, original) = fixture
            .storage
            .checkout_job("product", &queued.job.job_id)
            .unwrap();
        assert_eq!(original.public, plan);
    }
}

fn check_successor(
    fixture: &CheckoutFixture,
    plan: &removal::RemovalPlan,
    removed: &removal::RemovalJob,
    revision: u64,
) {
    assert_eq!(removed.job.plan_id.as_ref(), Some(&plan.plan_id));
    assert_eq!(removed.job.refreshed_plan_ids.len(), 1, "{:?}", removed.job);
    let id = &removed.job.refreshed_plan_ids[0];
    assert_ne!(id, &plan.plan_id);
    let saved = fixture.storage.stored_plan(id).unwrap();
    assert_eq!(saved.predecessor_id.as_ref(), Some(&plan.plan_id));
    let replacement = saved.checkout_removal.unwrap().public;
    assert_eq!(replacement.project_revision, revision);
    assert_eq!(replacement.targets, plan.targets);
    assert_eq!(
        replacement.expires_at_ms - replacement.created_at_ms,
        crate::storage::SAFETY_FRESH_MS
    );
    assert!(replacement.ready && !replacement.requires_approval);
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&replacement, None), &caller())
            .is_err()
    );
    let (_, original) = fixture
        .storage
        .checkout_job("product", &removed.job.job_id)
        .unwrap();
    assert_eq!(&original.public, plan);
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_survives_an_unrelated_branch_edit_during_review() {
    let fixture = CheckoutFixture::new();
    prepare_branch_edits(&fixture);
    let id = queued_review(&fixture, "unrelated-branch").job.job_id;
    assert_eq!(queued_review(&fixture, "unrelated-branch").job.job_id, id);
    let plan = finish_observed_review(&fixture, &id, || {
        edit_branch_intent(&fixture, "other", 1);
        // Refresh can leave a sibling clone's HEAD on the logical branch.
        fixture
            .fixture
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE project_branches SET head=repeat('a',40) WHERE branch_id='feature'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
    })
    .unwrap();
    assert_eq!(plan.project_revision, 2);
    assert_eq!(plan.targets[0].revision, 1);
    assert_eq!(plan.expires_at_ms - plan.created_at_ms, 300_000);
    assert!(plan.ready && !plan.requires_approval);
    let removed = fixture.execute(fixture.start(&plan, None));
    assert!(removed.targets[0].fully_removed);
    assert!(!fixture.checkout.exists());
    assert!(fixture.fixture.repository.join("source.txt").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_rejects_selected_metadata_changes() {
    for case in [
        "branch",
        "source",
        "target",
        "membership",
        "proof",
        "root",
        "remote",
        "local",
        "dirty",
    ] {
        let fixture = CheckoutFixture::new();
        prepare_branch_edits(&fixture);
        let id = queued_review(&fixture, "scope-change").job.job_id;
        let error = finish_observed_review(&fixture, &id, || {
            if case == "branch" {
                edit_branch_intent(&fixture, "feature", 1);
                return;
            }
            edit_branch_intent(&fixture, "other", 1);
            // Change one fact even when the checkout revision itself has not changed.
            fixture.fixture.database.transaction(|connection| {
                let sql = match case {
                    "source" => "UPDATE project_sources SET default_branch='release' WHERE project_id='product'",
                    "remote" => "UPDATE project_branches SET remote_present=false WHERE branch_id='feature'",
                    "local" => "UPDATE project_branch_observations SET upstream=NULL WHERE branch_id='feature'",
                    "dirty" => "UPDATE project_checkouts SET dirty=true WHERE worktree_id='feature-checkout'",
                    "target" => "UPDATE project_checkouts SET protected_role='deployment' WHERE worktree_id='feature-checkout'",
                    "membership" => "DELETE FROM project_repository_memberships WHERE project_id='product'",
                    "root" => "UPDATE project_roots SET label='New root' WHERE project_id='product'",
                    "proof" => {
                        let proof = IntegrationProof {
                            branch_name: "feature".into(),
                            original_head: "a".repeat(40),
                            merge_commit: "b".repeat(40),
                            integration_branch: "main".into(),
                            integration_head: "c".repeat(40),
                            remote_identity: "d".repeat(64),
                            verified_at_ms: 10,
                        };
                        let value = serde_json::json!({
                            "repository_id":"project-alpha","branch_name":"feature","proof":json(&proof)?
                        });
                        connection.execute("INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json)
                          VALUES(NULL,'checkout_integration_verified','fixture',10,$1::jsonb)", [value.to_string()])?;
                        return Ok(());
                    }
                    _ => unreachable!(),
                };
                assert_eq!(connection.execute(sql, [])?, 1);
                Ok(())
            }).unwrap();
        }).unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageConflict, "{case}");
        assert_eq!(error.message, "project_changed", "{case}");
        assert!(fixture.storage.job(&id).unwrap().plan_id.is_none());
        assert!(fixture.checkout.join("source.txt").is_file());
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_keeps_remote_and_legacy_requests_on_the_submitted_revision() {
    let fixture = CheckoutFixture::new();
    prepare_branch_edits(&fixture);
    let legacy = queued_review(&fixture, "legacy-issuance").job.job_id;
    let mut before_upgrade = fixture.storage.checkout_review(&legacy).unwrap().1;
    before_upgrade.local_witness = None;
    let legacy_bytes = serde_json::to_vec(&before_upgrade).unwrap();
    assert!(!String::from_utf8_lossy(&legacy_bytes).contains("local_witness"));
    fixture
        .fixture
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE storage_jobs SET request_json=request_json-'local_witness',request_sha256=$2 WHERE job_id=$1",
                params![legacy,crate::storage::hash(&legacy_bytes)],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        queued_review(&fixture, "legacy-issuance").job.job_id,
        legacy
    );
    let unchanged = fixture.storage.checkout_review(&legacy).unwrap().1;
    assert!(unchanged.local_witness.is_none());
    let mut remote_request = unchanged.plan;
    remote_request.idempotency_key = "remote-issuance".into();
    let remote = fixture
        .service
        .checkout_remove_plan(remote_request, &administrator())
        .unwrap()
        .job
        .job_id;
    for (index, id) in [legacy, remote].iter().enumerate() {
        let plan = finish_observed_review(&fixture, id, || {
            edit_branch_intent(&fixture, "other", index as u32 + 1)
        })
        .unwrap();
        assert_eq!(plan.project_revision, 1);
        let rejected = fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &caller())
            .unwrap_err();
        assert_eq!(rejected.message, "project_changed");
        assert!(fixture.checkout.exists());
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_never_renews_a_loss_approval_after_issuance() {
    let fixture = CheckoutFixture::new();
    prepare_branch_edits(&fixture);
    fs::write(fixture.checkout.join("ignored.bin"), "local result").unwrap();
    let id = queued_review(&fixture, "first-loss").job.job_id;
    let plan =
        finish_observed_review(&fixture, &id, || edit_branch_intent(&fixture, "other", 1)).unwrap();
    assert!(plan.requires_approval && !plan.ready);
    assert_eq!(plan.project_revision, 2);
    let missing = fixture
        .service
        .checkout_remove_start(fixture.start(&plan, None), &caller())
        .unwrap_err();
    assert_eq!(missing.message, "exact_data_loss_approval_required");
    let approval = fixture.approve(&plan);
    assert_eq!(approval.expires_at_ms, plan.created_at_ms + 300_000);
    edit_branch_intent(&fixture, "other", 2);
    let repeated = fixture.approve(&plan);
    assert_eq!(repeated.receipt_id, approval.receipt_id);
    assert_eq!(repeated.expires_at_ms, approval.expires_at_ms);
    let rejected = fixture
        .service
        .checkout_remove_start(fixture.start(&plan, Some(approval.receipt_id)), &caller())
        .unwrap_err();
    assert_eq!(rejected.message, "project_changed");
    assert!(fixture.checkout.join("ignored.bin").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_replay_after_refresh_keeps_the_original_observations() {
    let fixture = CheckoutFixture::new();
    prepare_branch_edits(&fixture);
    let id = queued_review(&fixture, "refresh-replay").job.job_id;
    let original = fixture.storage.checkout_review(&id).unwrap().1;
    assert!(original.local_witness.is_some());
    fixture
        .fixture
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE project_branch_observations SET upstream=NULL WHERE branch_id='feature'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(queued_review(&fixture, "refresh-replay").job.job_id, id);
    let retained = fixture.storage.checkout_review(&id).unwrap().1;
    assert_eq!(retained.local_witness, original.local_witness);
    let mut changed = original.plan;
    changed.include_absolute_paths = true;
    let error = fixture
        .service
        .checkout_remove_plan(changed, &caller())
        .unwrap_err();
    assert_eq!(error.message, "idempotency_key_reused");
    let error = finish_observed_review(&fixture, &id, || edit_branch_intent(&fixture, "other", 1))
        .unwrap_err();
    assert_eq!(error.message, "project_changed");
    assert!(fixture.checkout.exists());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn first_checkout_plan_rechecks_revision_and_expiry_at_approval_and_start_writes() {
    for approve in [true, false] {
        for expire in [true, false] {
            let fixture = CheckoutFixture::new();
            fs::write(fixture.checkout.join("ignored.bin"), "local result").unwrap();
            let plan = fixture.plan();
            let receipt = fixture.approve(&plan);
            let start = fixture.start(&plan, Some(receipt.receipt_id.clone()));
            let approval = removal::Approve {
                project_id: plan.project_id.clone(),
                plan_id: plan.plan_id.clone(),
                fingerprint: plan.fingerprint.clone(),
                idempotency_key: "second-approval".into(),
                consent_decision_id: None,
            };
            let service = fixture.service.clone();
            let now = fixture.now.clone();
            let database = &fixture.fixture.database;
            let deadline = plan.expires_at_ms;
            // Keep the project row locked until the normal service has passed
            // preflight and is waiting to commit its new receipt or job.
            let error = std::thread::scope(|scope| {
                let attempt = database.maintenance_transaction(move |connection| {
                    connection.query_row("SELECT revision FROM projects WHERE project_id='product' FOR UPDATE", [], |_| Ok(()))?;
                    let attempt = scope.spawn(move || {
                        if approve {
                            service.checkout_remove_approve(approval, &administrator()).map(|_| ())
                        } else {
                            service.checkout_remove_start(start, &caller()).map(|_| ())
                        }
                    });
                    let until = Instant::now() + Duration::from_secs(2);
                    while !connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
                        [], |row| row.get::<_,bool>(0),
                    )? {
                        assert!(Instant::now() < until && !attempt.is_finished(), "operation did not wait for the project lock");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if expire {
                        now.store(deadline + 1, Ordering::SeqCst);
                    } else {
                        connection.execute("UPDATE projects SET revision=revision+1 WHERE project_id='product'", [])?;
                    }
                    Ok(attempt)
                }).unwrap();
                attempt.join().unwrap().unwrap_err()
            });
            assert_eq!(
                error.message,
                if expire {
                    "plan_expired"
                } else {
                    "project_changed"
                }
            );
            assert_eq!(fixture.approve(&plan), receipt);
            let writes = database.read(|connection| {
                connection.query_row(
                    "SELECT (SELECT count(*) FROM storage_changes WHERE kind='checkout_loss_approved'),
                            (SELECT count(*) FROM storage_jobs WHERE kind='cleanup')",
                    [], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?)),
                ).map_err(Into::into)
            }).unwrap();
            assert_eq!(writes, (1, 0));
            assert!(fixture.checkout.join("ignored.bin").is_file());
        }
    }
}
