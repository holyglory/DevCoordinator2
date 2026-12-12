use super::*;
use std::time::{Duration, Instant};
use tokio::sync::watch;

fn add_representative_files(fixture: &CheckoutFixture) -> u64 {
    let mut total_bytes = 0u64;
    let tracked = fixture.checkout.join("models");
    fs::create_dir(&tracked).unwrap();
    // Files typical of a KiCad checkout include many sources and large tracked models.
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
            let during = fixture
                .service
                .checkout_remove_plan_status(reference.clone(), caller)
                .unwrap();
            competitor_ran_during_review =
                matches!(during.job.state, storage_api::JobState::Running);
            drop(permit);
            capacity.unregister_run(competing).unwrap();
        }
        if current.plan.is_some() {
            break current;
        }
        assert!(matches!(
            current.job.state,
            storage_api::JobState::Queued | storage_api::JobState::Running
        ));
        tokio::time::sleep(Duration::from_millis(12)).await;
    };
    let elapsed = started.elapsed();
    let content_elapsed = content_started.unwrap().elapsed();
    assert_eq!(final_result.progress.targets_done, 1);
    assert!(final_result.progress.bytes_hashed >= total_bytes);
    let plan = final_result.plan.unwrap();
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
                    project_id: "product".into(),
                    expected_project_revision: 1,
                    idempotency_key: format!("backlog-{index}"),
                    targets: vec![removal::Target {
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
