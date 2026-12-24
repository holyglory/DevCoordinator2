//! Real plans, user-scoped requests, PostgreSQL jobs and native effects.
//! Only the marked isolated checkout fixture supplies these paths.
use super::*;

/// Both authorized status reads must project the same guidance from the
/// sealed outcome. Neither may add it to durable history or change receipts.
pub(super) fn check_status_advice(
    fixture: &CheckoutFixture,
    job: &storage_api::Job,
    reason: &str,
    operation: &str,
) {
    let generic = fixture.storage.job(&job.job_id).unwrap();
    assert_eq!(job.recovery, generic.recovery);
    let advice = job
        .recovery
        .as_ref()
        .expect("next operation for a terminal hold");
    assert_eq!(advice.reason, reason);
    assert!(!advice.retryable && !advice.waitable && advice.example.is_none());
    assert_eq!(advice.options[0].operation.as_deref(), Some(operation));
    let serialized = serde_json::to_value(job).unwrap();
    let original: String = fixture
        .fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT job_json FROM storage_jobs WHERE job_id=$1",
                [&job.job_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let original: serde_json::Value = serde_json::from_str(&original).unwrap();
    assert!(original.get("recovery").is_none());
    assert_eq!(serialized["error_code"], original["error_code"]);
    assert_eq!(serialized["receipts"], original["receipts"]);
    assert_eq!(serialized["plan_id"], original["plan_id"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
async fn missing_output_ends_paced_checkout_review_with_the_original_refusal() {
    for (linked, reason, next) in [
        (
            false,
            "checkout_nested_artifact_changed",
            "project.checkout.get",
        ),
        (
            true,
            "checkout_artifact_identity_unverified",
            "project.checkout.artifact.list",
        ),
    ] {
        let fixture = CheckoutFixture::new();
        let initial = fixture.plan();
        let template = fixture
            .storage
            .stored_plan(&initial.plan_id)
            .unwrap()
            .records[0]
            .clone();
        let output = if linked {
            checkout_build_root(&fixture).join("cache")
        } else {
            fixture.checkout.join("generated")
        };
        let record = checkout_build_record(&fixture, &template, &output, "reviewed-output");
        if linked {
            bind_checkout_build(&fixture, &record, "feature-checkout", "exclusive");
        }
        let retained = fixture.fixture._temporary.path().join("retained-output");
        fs::rename(&output, &retained).unwrap();
        let queued = queued_review(&fixture, "missing-output-review");
        let reference = removal::JobReference {
            project_id: queued.project_id,
            job_id: queued.job.job_id.clone(),
        };
        fixture
            .storage
            .run_paced_observation_for_test(
                queued.job,
                caller().uid,
                std::time::Duration::from_secs(60),
            )
            .await;
        let status = fixture
            .service
            .checkout_remove_plan_status(reference.clone(), &caller())
            .unwrap();
        assert!(matches!(status.job.state, storage_api::JobState::Failed));
        assert_eq!(status.job.job_id, reference.job_id);
        assert!(status.job.completed_at_ms.is_some());
        assert_eq!(status.job.error_code.as_deref(), Some(reason));
        assert!(status.plan.is_none() && status.job.receipts.is_empty());
        assert_eq!(status.progress.phase.as_deref(), Some("git_recheck"));
        assert!(status.progress.git_commands > 0 && status.progress.entries_hashed > 0);
        assert!(status.progress.wait.is_none());
        check_status_advice(&fixture, &status.job, reason, next);
        let replay = queued_review(&fixture, "missing-output-review");
        assert_eq!(replay.job.job_id, reference.job_id);
        assert_eq!(replay.job.completed_at_ms, status.job.completed_at_ms);
        assert_eq!(replay.job.error_code, status.job.error_code);
        assert!(fixture.checkout.join("source.txt").is_file());
        assert!(retained.join("check-report.json").is_file());
        assert!(!output.exists());
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn changed_membership_during_review_and_after_admission_requires_a_new_review() {
    for when in ["review", "admitted", "project_revision"] {
        let fixture = CheckoutFixture::new();
        let change_members = || {
            let extra = fixture.fixture._temporary.path().join("another-checkout");
            git(
                &fixture.fixture.repository,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    extra.to_str().unwrap(),
                    "HEAD",
                ],
            );
        };
        if when == "review" {
            let review = queued_review(&fixture, "delayed-membership-review");
            let id = &review.job.job_id;
            fixture
                .storage
                .begin_checkout_review_for_fixture(id)
                .unwrap();
            let mut cursor = None;
            let mut changed = false;
            for _ in 0..128 {
                match fixture.storage.execute_checkout_review_step(
                    id,
                    &mut cursor,
                    Default::default(),
                ) {
                    Ok(false) => {
                        let (_, request) = fixture.storage.checkout_review(id).unwrap();
                        if !changed && request.progress.phase.as_deref() == Some("contents") {
                            change_members();
                            changed = true;
                        }
                    }
                    Err(error) => {
                        assert!(changed);
                        assert_eq!(error.message, "checkout_git_membership_changed");
                        fixture
                            .storage
                            .fail_checkout_review_for_fixture(id, error)
                            .unwrap();
                        break;
                    }
                    Ok(true) => panic!("a changed membership produced a plan"),
                }
            }
            let status = fixture
                .service
                .checkout_remove_plan_status(
                    removal::JobReference {
                        project_id: review.project_id,
                        job_id: id.clone(),
                    },
                    &caller(),
                )
                .unwrap();
            assert!(status.plan.is_none() && status.job.receipts.is_empty());
            assert!(matches!(status.job.state, storage_api::JobState::Failed));
            check_status_advice(
                &fixture,
                &status.job,
                "checkout_git_membership_changed",
                "project.refresh",
            );
            let replay = queued_review(&fixture, "delayed-membership-review");
            assert_eq!(replay.job.job_id, status.job.job_id);
            assert!(replay.plan.is_none());
            let fresh = fixture.reviewed_checkout();
            assert_ne!(fresh.job.job_id, status.job.job_id);
            assert_eq!(
                fresh.expect_plan("after membership change").targets[0].worktree_id,
                "feature-checkout"
            );
        } else {
            if when == "project_revision" {
                fs::write(fixture.checkout.join("draft"), "keep the reviewed contents").unwrap();
            }
            let plan = fixture.plan();
            let approval = plan
                .requires_approval
                .then(|| fixture.approve(&plan).receipt_id);
            let job = fixture
                .service
                .checkout_remove_start(fixture.start(&plan, approval), &caller())
                .unwrap();
            let (reason, next) = if when == "admitted" {
                change_members();
                ("checkout_git_membership_changed", "project.refresh")
            } else {
                fixture
                    .fixture
                    .database
                    .transaction(|c| {
                        c.execute(
                            "UPDATE projects SET revision=revision+1 WHERE project_id='product'",
                            [],
                        )?;
                        Ok(())
                    })
                    .unwrap();
                ("project_changed", "project.checkout.remove.plan")
            };
            fixture
                .storage
                .execute_queued_job_for_fixture(&job.job.job_id)
                .unwrap();
            let status = fixture
                .service
                .checkout_remove_job(
                    removal::JobReference {
                        project_id: job.project_id,
                        job_id: job.job.job_id,
                    },
                    &caller(),
                )
                .unwrap();
            assert!(matches!(status.job.state, storage_api::JobState::Failed));
            assert_eq!(
                status.job.error_code.as_deref(),
                Some("cleanup_has_blocked_items")
            );
            assert_eq!(status.job.receipts[0].code.as_deref(), Some(reason));
            assert!(!status.targets[0].fully_removed);
            check_status_advice(&fixture, &status.job, reason, next);
        }
        assert!(fixture.checkout.join("source.txt").is_file());
    }
}

#[track_caller]
fn review_pair(
    fixture: &CheckoutFixture,
    atomic: Option<bool>,
    actor: &Caller,
) -> removal::RemovalPlan {
    fixture
        .review(
            removal::Plan {
                project_id: "product".into(),
                idempotency_key: format!("batch-{}", REVIEW_KEY.fetch_add(1, Ordering::Relaxed)),
                expected_project_revision: 1,
                targets: ["feature-checkout", "second-checkout"]
                    .into_iter()
                    .map(|id| removal::Target {
                        retained_ignored_copy: None,
                        worktree_id: id.into(),
                        expected_revision: 1,
                    })
                    .collect(),
                atomic,
                include_absolute_paths: false,
            },
            actor,
        )
        .expect_plan("checkout pair")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
async fn temporary_claim_yields_capacity_and_preserves_receipts_and_deadlines() {
    use std::time::Duration;
    use tokio::time::{sleep, timeout};
    for mode in ["intent", "resume", "database", "cancel", "loss"] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        if mode == "loss" {
            fs::write(second.join("draft"), "unpublished change").unwrap();
        }
        own_fixture_tree(fixture.fixture._temporary.path());
        let caller = caller();
        let plan = review_pair(&fixture, None, &caller);
        let approval = (mode == "loss").then(|| fixture.approve(&plan).receipt_id);
        let request = fixture.start(&plan, approval);
        let queued = fixture
            .service
            .checkout_remove_start(request.clone(), &caller)
            .unwrap();
        let service = &fixture.storage;
        let records = service.stored_plan(&plan.plan_id).unwrap().records;
        let db = &fixture.fixture.database;
        let scheduler = Arc::new(crate::maintenance::Scheduler::new(db.clone(), 1, 4).unwrap());
        service.set_maintenance_scheduler(Arc::downgrade(&scheduler));
        service.capacity.set_cap(Some(1), "fixture").unwrap();
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        // Let startup recovery settle before modelling another worker's
        // still-owned inode fence at the regular single-slot boundary.
        let barrier = "hold-before-dispatch";
        service.capacity.register_run(barrier, caller.uid).unwrap();
        let permit = service
            .capacity
            .admit_native(barrier, "storage", caller.uid, shutdown.clone())
            .await
            .unwrap();
        let worker = tokio::spawn({
            let service = service.clone();
            async move { service.serve(shutdown).await }
        });
        timeout(Duration::from_secs(30), async {
            while service.capacity.snapshot().unwrap().waiting == 0 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let resource = if mode == "intent" {
            &records[0].artifact.artifact_id
        } else {
            &records[0].resource_key
        };
        let database_failure = matches!(mode, "database" | "intent");
        db.call(|c| {
            if database_failure {
                // Force the claim or pre-removal intent to roll back on this
                // target until the isolated PostgreSQL fixture releases it.
                c.execute_batch(
                    "CREATE TABLE unavailable_claim (key TEXT PRIMARY KEY);
                     CREATE FUNCTION fixture_claim_failure() RETURNS trigger LANGUAGE plpgsql AS $$
                       BEGIN
                         IF EXISTS(SELECT 1 FROM unavailable_claim
                                   WHERE key=COALESCE(to_jsonb(NEW)->>'resource_key',to_jsonb(NEW)->>'artifact_id')) THEN
                           RAISE EXCEPTION 'fixture contention' USING ERRCODE='55P03';
                         END IF;
                         RETURN NEW;
                       END $$;
                     CREATE TRIGGER unavailable_intent BEFORE INSERT ON storage_item_intents
                       FOR EACH ROW EXECUTE FUNCTION fixture_claim_failure();
                     CREATE TRIGGER unavailable_claim BEFORE INSERT ON storage_resource_locks
                       FOR EACH ROW EXECUTE FUNCTION fixture_claim_failure();"
                )?;
                c.execute("INSERT INTO unavailable_claim VALUES($1)",[resource])?;
                return Ok(());
            }
            let inserted = c.execute(
                "INSERT INTO storage_resource_locks(resource_key,job_id,exclusive)
                 SELECT $1,job_id,1 FROM storage_jobs WHERE kind='checkout_review' AND job_json->>'plan_id'=$2",
                params![resource,plan.plan_id],
            )?;
            assert_eq!(inserted, 1);
            Ok(())
        }).unwrap();
        drop(permit);
        service.capacity.unregister_run(barrier).unwrap();
        let waiting = timeout(Duration::from_secs(30), async {
            loop {
                let job = service.job(&queued.job.job_id).unwrap();
                if job.completed_at_ms.is_some()
                    || (matches!(job.state, storage_api::JobState::Running)
                        && (mode == "loss" || !job.receipts.is_empty())
                        && service.capacity.snapshot().unwrap().active == 0)
                {
                    break job;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            matches!(waiting.state, storage_api::JobState::Running),
            "{mode}: {waiting:?}"
        );
        assert!(fixture.checkout.join("source.txt").is_file());
        if mode == "loss" {
            assert!(waiting.receipts.is_empty());
        } else {
            assert_eq!(waiting.receipts.len(), 1);
            assert_eq!(
                waiting.receipts[0].artifact_id,
                records[1].artifact.artifact_id
            );
            assert_eq!(waiting.receipts[0].status, "removed");
            assert!(!second.exists());
            // A status read must not invalidate the original batch revision.
            fixture
                .service
                .checkout_remove_start(request.clone(), &caller)
                .unwrap();
        }
        if mode == "cancel" {
            service
                .cancel(
                    storage_api::JobReference {
                        job_id: queued.job.job_id.clone(),
                    },
                    &caller,
                )
                .unwrap();
        }
        fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
        if mode != "loss" {
            db.call(|c| {
                let release = if database_failure {
                    "DELETE FROM unavailable_claim WHERE key=$1"
                } else {
                    "DELETE FROM storage_resource_locks WHERE resource_key=$1"
                };
                assert_eq!(c.execute(release, [resource])?, 1);
                Ok(())
            })
            .unwrap();
        }
        timeout(Duration::from_secs(30), async {
            while service
                .job(&queued.job.job_id)
                .unwrap()
                .completed_at_ms
                .is_none()
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap();
        scheduler.shutdown_and_join();
        let result = fixture
            .service
            .checkout_remove_start(request, &caller)
            .unwrap();
        let job = result.job;
        assert_eq!(job.job_id, queued.job.job_id);
        assert_eq!(job.receipts.len(), 2);
        assert_eq!(
            serde_json::to_value(&job.receipts[..waiting.receipts.len()]).unwrap(),
            serde_json::to_value(&waiting.receipts).unwrap()
        );
        match mode {
            "resume" | "database" | "intent" => {
                assert!(
                    matches!(job.state, storage_api::JobState::Completed),
                    "{job:?}"
                );
                assert_eq!(job.refreshed_plan_ids.len(), 1);
                assert!(!fixture.checkout.exists());
                assert!(result.targets.iter().all(|t| t.fully_removed));
            }
            "cancel" => {
                assert!(
                    matches!(job.state, storage_api::JobState::Cancelled),
                    "{job:?}"
                );
                assert!(job.refreshed_plan_ids.is_empty());
                assert_eq!(job.receipts[1].status, "cancelled");
                assert!(fixture.checkout.join("source.txt").is_file());
            }
            "loss" => {
                assert!(
                    matches!(job.state, storage_api::JobState::Failed),
                    "{job:?}"
                );
                assert!(job.refreshed_plan_ids.is_empty());
                assert!(
                    job.receipts
                        .iter()
                        .all(|r| r.code.as_deref() == Some("plan_expired"))
                );
                assert!(fixture.checkout.join("source.txt").is_file());
                assert_eq!(
                    fs::read_to_string(second.join("draft")).unwrap(),
                    "unpublished change"
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn expired_clean_plan_before_start_requires_the_original_local_operator() {
    let fixture = CheckoutFixture::new();
    let plan = fixture.plan();
    assert!(!plan.atomic && plan.ready);
    fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
    assert_eq!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &administrator())
            .unwrap_err()
            .message,
        "plan_expired"
    );
    assert!(fixture.checkout.is_dir());
    let removed = fixture.execute(fixture.start(&plan, None));
    assert!(removed.targets[0].fully_removed, "{:?}", removed.job);
    assert_eq!(removed.job.refreshed_plan_ids.len(), 1);
    let fresh = fixture
        .storage
        .stored_plan(&removed.job.refreshed_plan_ids[0])
        .unwrap();
    assert!(fresh.public.created_at_ms > plan.expires_at_ms);
    assert!(!fixture.checkout.exists());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn expired_queued_cleanup_never_reissues_changed_or_untrusted_checkouts() {
    for case in [
        "edge",
        "owner",
        "pin",
        "draft",
        "substitution",
        "credential",
    ] {
        let fixture = CheckoutFixture::new();
        let plan = fixture.plan();
        let actor = if case == "edge" {
            administrator()
        } else {
            caller()
        };
        let start = fixture.start(&plan, None);
        let queued = fixture
            .service
            .checkout_remove_start(start.clone(), &actor)
            .unwrap();
        let mut original = fixture.checkout.clone();
        let mut pin = None;
        match case {
            "owner"=>fixture.fixture.database.transaction(|c|{
                c.execute("UPDATE repositories SET registered_by_uid=registered_by_uid+1 WHERE repository_id='project-alpha'",[])?;
                c.execute("UPDATE projects SET revision=revision+1 WHERE project_id='product'",[])?;
                Ok(())
            }).unwrap(),
            "pin"=>{
                let record=fixture.storage.stored_plan(&plan.plan_id).unwrap().records.remove(0);
                pin=Some(fixture.storage.protect(storage_api::Protection{
                    artifact_id:record.artifact.artifact_id,expected_revision:record.artifact.revision,protected:true,
                },&caller()).unwrap());
            }
            "draft"=>fs::write(original.join("draft"),"preserve new work").unwrap(),
            "credential"=>fs::write(original.join(".env"),"test fixture").unwrap(),
            "substitution"=>{
                original=fixture.fixture._temporary.path().join("original");
                fs::rename(&fixture.checkout,&original).unwrap();
                std::os::unix::fs::symlink(&original,&fixture.checkout).unwrap();
            }
            "edge"=>{},
            _=>unreachable!(),
        }
        fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let held = fixture.storage.job(&queued.job.job_id).unwrap();
        assert!(
            matches!(held.state, storage_api::JobState::Failed),
            "{case}: {held:?}"
        );
        assert_eq!(held.receipts.len(), 1);
        assert_eq!(held.receipts[0].status, "blocked");
        assert!(held.receipts[0].code.is_some());
        assert_eq!(held.reclaimed_bytes, 0);
        assert!(held.refreshed_plan_ids.is_empty(), "{case}: {held:?}");
        assert!(original.join("source.txt").is_file());
        if let Some(pin) = pin {
            let current = fixture.storage.artifact(&pin.artifact_id).unwrap();
            assert!(current.protected);
            assert_eq!(current.revision, pin.revision);
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn independently_clean_siblings_progress_without_approving_loss() {
    for (actor, atomic) in [(caller(), None), (administrator(), Some(false))] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        fs::write(second.join("draft"), "unpublished draft").unwrap();
        own_fixture_tree(fixture.fixture._temporary.path());
        let plan = review_pair(&fixture, atomic, &actor);
        assert!(
            plan.ready && plan.requires_approval && !plan.atomic,
            "{plan:?}"
        );
        let start = fixture.start(&plan, None);
        let queued = fixture
            .service
            .checkout_remove_start(start.clone(), &actor)
            .unwrap();
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let result = fixture
            .service
            .checkout_remove_start(start, &actor)
            .unwrap();
        assert!(
            matches!(result.job.state, storage_api::JobState::Partial),
            "{:?}",
            result.job
        );
        assert_eq!(result.job.receipts.len(), 2);
        assert!(result.targets[0].fully_removed && !result.targets[1].fully_removed);
        assert_eq!(
            result.job.receipts[1].code.as_deref(),
            Some("exact_data_loss_approval_required")
        );
        assert!(!fixture.checkout.exists());
        assert_eq!(
            fs::read_to_string(second.join("draft")).unwrap(),
            "unpublished draft"
        );
        assert!(
            fixture
                .service
                .verified_checkout_removal("product", &queued.job.job_id, "second-checkout")
                .is_err()
        );
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn peer_advances_never_change_atomic_approved_client_or_legacy_authority() {
    for change in [
        "approved_alias",
        "atomic",
        "approved",
        "unapproved",
        "client",
        "other_starter",
        "legacy",
    ] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        let peer = add_sibling(&fixture, "ongoing", "ongoing", "ongoing-checkout");
        let loss = matches!(change, "approved" | "unapproved" | "approved_alias");
        if change == "approved_alias" {
            git(
                &peer,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/main",
                ],
            );
        }
        if loss {
            fs::write(second.join("draft"), "reviewed work").unwrap();
            own_fixture_tree(&second);
        }
        let reviewer = if change == "client" {
            administrator()
        } else {
            caller()
        };
        let starter = if change == "other_starter" {
            administrator()
        } else {
            reviewer.clone()
        };
        let plan = review_pair(&fixture, Some(change == "atomic"), &reviewer);
        assert!(plan.ready);
        assert_eq!(plan.requires_approval, loss);
        let approval = (loss && change != "unapproved").then(|| fixture.approve(&plan).receipt_id);
        if change == "legacy" {
            // Older ordered-roster plans predate the optional batch proof.
            fixture.fixture.database.transaction(|connection| {
                assert_eq!(connection.execute(
                    "UPDATE storage_plans SET plan_json=plan_json #- '{checkout_removal,targets,0,member,batch}'
                        #- '{checkout_removal,targets,1,member,batch}'
                        #- '{checkout_removal,targets,0,member,aliases}'
                        #- '{checkout_removal,targets,1,member,aliases}' WHERE plan_id=$1",
                    [&plan.plan_id],
                )?, 1);
                Ok(())
            }).unwrap();
        }
        let queued = fixture
            .service
            .checkout_remove_start(fixture.start(&plan, approval), &starter)
            .unwrap();
        if change == "approved_alias" {
            git(
                &peer,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/ongoing",
                ],
            );
        } else {
            git(&peer, &["commit", "--allow-empty", "-qm", "later peer"]);
        }
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let result = fixture.storage.job(&queued.job.job_id).unwrap();
        assert!(
            matches!(result.state, storage_api::JobState::Failed),
            "{change}: {result:?}"
        );
        assert!(
            result
                .receipts
                .iter()
                .any(|r| r.code.as_deref() == Some("checkout_git_changed")),
            "{change}: {result:?}"
        );
        assert!(
            result
                .receipts
                .iter()
                .all(|r| r.status == "blocked" && r.space_change.is_none())
        );
        assert!(result.refreshed_plan_ids.is_empty());
        assert!(fixture.checkout.is_dir() && second.is_dir());
        if loss {
            assert_eq!(
                fs::read_to_string(second.join("draft")).unwrap(),
                "reviewed work"
            );
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn console_atomic_and_approved_batches_preflight_every_checkout_before_removal() {
    for (actor, atomic, loss) in [
        (caller(), Some(true), false),
        (administrator(), None, false),
        (caller(), None, true),
    ] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        if loss {
            fs::write(second.join("draft"), "reviewed work").unwrap();
        }
        own_fixture_tree(fixture.fixture._temporary.path());
        let plan = review_pair(&fixture, atomic, &actor);
        assert_eq!(plan.atomic, !loss);
        assert_eq!(plan.requires_approval, loss);
        let approval = loss.then(|| fixture.approve(&plan).receipt_id);
        let queued = fixture
            .service
            .checkout_remove_start(fixture.start(&plan, approval), &actor)
            .unwrap();
        fs::write(second.join("draft"), "different work").unwrap();
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let result = fixture.storage.job(&queued.job.job_id).unwrap();
        assert!(
            matches!(result.state, storage_api::JobState::Failed),
            "{result:?}"
        );
        assert_eq!(result.receipts.len(), 2);
        assert_eq!(
            result.receipts[0].code.as_deref(),
            Some("atomic_selection_blocked")
        );
        assert!(
            result
                .receipts
                .iter()
                .all(|r| r.status == "blocked" && r.removed_at_ms.is_none())
        );
        assert!(result.refreshed_plan_ids.is_empty());
        assert!(fixture.checkout.join("source.txt").is_file());
        assert_eq!(
            fs::read_to_string(second.join("draft")).unwrap(),
            "different work"
        );
    }
}

fn cache_inventory(
    fixture: &CheckoutFixture,
    names: &[&str],
) -> (PathBuf, BTreeMap<String, storage_api::Artifact>) {
    let path = fixture.fixture._temporary.path().join("adopted-cache");
    fs::create_dir(&path).unwrap();
    for name in names {
        fs::create_dir(path.join(name)).unwrap();
        fs::write(path.join(name).join("output"), vec![77; 16 * 1024]).unwrap();
    }
    own_fixture_tree(fixture.fixture._temporary.path());
    let root = fixture
        .storage
        .set_root(
            storage_api::RootSet {
                root_id: None,
                repository_id: Some("project-alpha".into()),
                expected_revision: 0,
                label: "Generated test outputs".into(),
                path: path.to_string_lossy().into_owned(),
                kind: storage_api::Kind::DependencyCache,
            },
            &caller(),
        )
        .unwrap();
    let scan = fixture
        .storage
        .scan(
            storage_api::Scan {
                root: Some(storage_api::ScanRoot {
                    root_id: root.root_id,
                    expected_revision: root.revision,
                }),
                repository_id: Some("project-alpha".into()),
                idempotency_key: "initial-native-cache".into(),
            },
            &caller(),
        )
        .unwrap();
    fixture
        .storage
        .execute_queued_job_for_fixture(&scan.job_id)
        .unwrap();
    let rows = fixture
        .storage
        .inventory(storage_api::List {
            repository_id: Some("project-alpha".into()),
            ..Default::default()
        })
        .unwrap();
    let mut adopted = BTreeMap::new();
    for name in names {
        let row = rows
            .artifacts
            .iter()
            .find(|row| row.name == *name)
            .unwrap_or_else(|| panic!("{name} missing from {rows:?}"));
        let registered = fixture
            .storage
            .register(
                storage_api::Register {
                    artifact_id: row.artifact_id.clone(),
                    expected_revision: row.revision,
                    repository_id: row.repository_id.clone(),
                    effect: storage_api::Effect::Rebuildable,
                    reviewed_ignored_files: None,
                    reason: "Generated, disposable fixture output".into(),
                },
                &caller(),
            )
            .unwrap();
        assert!(registered.deletable, "{registered:?}");
        adopted.insert((*name).to_owned(), registered);
    }
    (path, adopted)
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn generated_output_renewal_detects_writes_with_restored_timestamps_and_needs_prior_proof() {
    use std::io::Write;
    let fixture = CheckoutFixture::new();
    let (path, rows) = cache_inventory(
        &fixture,
        &[
            "restored",
            "same",
            "legacy-accepted",
            "legacy-unverified",
            "legacy-rescanned",
        ],
    );
    let service = &fixture.storage;
    let plan = |name: &str| {
        service
            .plan(
                storage_api::PlanRequest {
                    artifact_ids: vec![rows[name].artifact_id.clone()],
                    atomic: None,
                    automatic: false,
                    include_persistent_data: false,
                },
                &caller(),
            )
            .unwrap()
    };
    let start = |plan: &storage_api::CleanupPlan| {
        service.start(
            storage_api::Start {
                plan_id: plan.plan_id.clone(),
                idempotency_key: format!("renew-{}", plan.plan_id),
            },
            &caller(),
        )
    };
    let execute = |plan: &storage_api::CleanupPlan| {
        let job = start(plan).unwrap();
        service.execute_queued_job_for_fixture(&job.job_id).unwrap();
        service.job(&job.job_id).unwrap()
    };
    let delay = |plan: &storage_api::CleanupPlan| {
        fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst)
    };
    let reviewed = plan("restored");
    let directory = path.join("restored");
    let output = directory.join("output");
    let modified = output.metadata().unwrap().modified().unwrap();
    let before = crate::storage::fs::measure(&directory).unwrap();
    {
        let mut file = fs::OpenOptions::new().write(true).open(&output).unwrap();
        file.write_all(&[15; 16 * 1024]).unwrap();
        file.set_modified(modified).unwrap();
        file.sync_all().unwrap();
    }
    let after = crate::storage::fs::measure(&directory).unwrap();
    assert_eq!(
        (before.newest_modified_ns, before.bytes, before.entries),
        (after.newest_modified_ns, after.bytes, after.entries)
    );
    delay(&reviewed);
    let held = execute(&reviewed);
    assert!(
        matches!(held.state, storage_api::JobState::Failed),
        "{held:?}"
    );
    assert_eq!(held.receipts[0].code.as_deref(), Some("activity_changed"));
    assert_eq!(held.reclaimed_bytes, 0);
    assert!(held.refreshed_plan_ids.is_empty());
    assert_eq!(fs::read(&output).unwrap(), vec![15; 16 * 1024]);
    let unchanged = plan("same");
    delay(&unchanged);
    let renewed = execute(&unchanged);
    assert!(
        matches!(renewed.state, storage_api::JobState::Completed),
        "{renewed:?}"
    );
    assert_eq!(renewed.refreshed_plan_ids.len(), 1);
    assert!(!path.join("same").exists());
    // Historical records remain valid for their original explicit review,
    // but no new authorization can be inferred from a missing baseline.
    fixture.fixture.database.call(|c| {
        for name in ["legacy-accepted","legacy-unverified","legacy-rescanned"] {
            c.execute("UPDATE storage_artifacts SET record_json=record_json-'directory_baseline' WHERE artifact_id=$1",
                [&rows[name].artifact_id])?;
        }
        Ok(())
    }).unwrap();
    let prior = execute(&plan("legacy-accepted"));
    assert!(
        matches!(prior.state, storage_api::JobState::Completed),
        "{prior:?}"
    );
    assert!(prior.refreshed_plan_ids.is_empty());
    let legacy = plan("legacy-unverified");
    delay(&legacy);
    assert_eq!(start(&legacy).unwrap_err().message, "plan_expired");
    assert!(path.join("legacy-unverified/output").is_file());
    let original = &rows["legacy-unverified"];
    let refresh = service
        .revalidate(
            storage_api::Revalidate {
                artifact_id: original.artifact_id.clone(),
                expected_revision: original.revision,
                idempotency_key: "capture-current-directory-proof".into(),
            },
            &caller(),
        )
        .unwrap();
    service
        .execute_queued_job_for_fixture(&refresh.job_id)
        .unwrap();
    assert!(matches!(
        service.job(&refresh.job_id).unwrap().state,
        storage_api::JobState::Completed
    ));
    let reviewed = plan("legacy-unverified");
    delay(&reviewed);
    let removed = execute(&reviewed);
    assert!(
        matches!(removed.state, storage_api::JobState::Completed),
        "{removed:?}"
    );
    assert_eq!(removed.refreshed_plan_ids.len(), 1);
    assert!(!path.join("legacy-unverified").exists());
    // A routine scan can add the new proof while an older unexpired
    // request is waiting. The original review still applies, but this
    // evidence alone cannot renew that old request.
    let earlier = plan("legacy-rescanned");
    fixture.now.fetch_add(120_000, Ordering::SeqCst);
    let active = plan("legacy-rescanned");
    let root = service.roots().unwrap().roots.remove(0);
    let rescan = service
        .scan(
            storage_api::Scan {
                root: Some(storage_api::ScanRoot {
                    root_id: root.root_id,
                    expected_revision: root.revision,
                }),
                repository_id: Some("project-alpha".into()),
                idempotency_key: "refresh-existing-observation".into(),
            },
            &caller(),
        )
        .unwrap();
    service
        .execute_queued_job_for_fixture(&rescan.job_id)
        .unwrap();
    let observed = service
        .record(&rows["legacy-rescanned"].artifact_id)
        .unwrap();
    assert!(observed.directory_baseline.is_some());
    assert_eq!(observed.artifact.revision, active.items[0].revision);
    delay(&earlier);
    assert_eq!(start(&earlier).unwrap_err().message, "plan_expired");
    assert!(active.expires_at_ms > fixture.now.load(Ordering::SeqCst));
    let completed = execute(&active);
    assert!(
        matches!(completed.state, storage_api::JobState::Completed),
        "{completed:?}"
    );
    assert!(completed.refreshed_plan_ids.is_empty());
    legacy_next_observation_requires_continuous_proof(&fixture);
}

// Exercise a change during the native walk. The public job can be paused at
// the last safety check, but cannot deterministically interrupt this earlier probe.
fn legacy_next_observation_requires_continuous_proof(fixture: &CheckoutFixture) {
    use crate::storage::native::{DiscoveryBudget, ReobserveCursor};
    let root = &fixture.fixture.repository;
    let service = &fixture.storage;
    let config = root.join("next.config.mjs");
    let clean = "export default {distDir: '.next', output: 'standalone'};\n";
    fs::write(&config, clean).unwrap();
    fs::write(
        root.join("package.json"),
        r#"{"dependencies":{"next":"16.0.4"}}"#,
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".next/\n.devcoordinator/\n").unwrap();
    git(
        root,
        &["add", ".gitignore", "package.json", "next.config.mjs"],
    );
    git(root, &["commit", "-qm", "bind the Next build inputs"]);
    let output = root.join(".next");
    fs::create_dir_all(output.join("server")).unwrap();
    fs::create_dir_all(output.join("standalone")).unwrap();
    for (name, body) in [
        ("BUILD_ID", "test-build"),
        ("routes-manifest.json", r#"{"version":3}"#),
        ("build-manifest.json", r#"{"pages":{}}"#),
        ("server/pages-manifest.json", "{}"),
        ("standalone/package.json", "{}"),
        ("standalone/server.js", "original()"),
        (
            "required-server-files.json",
            r#"{"version":1,"config":{"distDir":".next","configFileName":"next.config.mjs","output":"standalone"},"files":[".next/BUILD_ID",".next/routes-manifest.json",".next/build-manifest.json",".next/server/pages-manifest.json"]}"#,
        ),
    ] {
        fs::write(output.join(name), body).unwrap();
    }
    let edited = format!("{clean}// local edit\n");
    fs::write(&config, &edited).unwrap();
    own_fixture_tree(fixture.fixture._temporary.path());
    let scan = service
        .scan(
            storage_api::Scan {
                repository_id: Some("project-alpha".into()),
                root: None,
                idempotency_key: "legacy-next-observation".into(),
            },
            &caller(),
        )
        .unwrap();
    service
        .execute_queued_job_for_fixture(&scan.job_id)
        .unwrap();
    let row = service
        .records()
        .unwrap()
        .into_values()
        .find(|r| r.artifact.name == ".next")
        .expect("untyped project output");
    assert!(row.next_output_baseline.is_none());
    let owned = service
        .register(
            storage_api::Register {
                artifact_id: row.artifact.artifact_id,
                expected_revision: row.artifact.revision,
                repository_id: row.artifact.repository_id,
                effect: storage_api::Effect::Rebuildable,
                reviewed_ignored_files: None,
                reason: "Disposable isolated build".into(),
            },
            &caller(),
        )
        .unwrap();
    let bound = service.record(&owned.artifact_id).unwrap();
    fs::write(&config, clean).unwrap();
    let context = service.context().unwrap();
    let server = output.join("standalone/server.js");
    for rewrite in [false, true] {
        let mut cursor = ReobserveCursor::default();
        let step = |cursor: &mut ReobserveCursor| {
            service
                .backend
                .reobserve_step(&bound, &context, cursor, DiscoveryBudget::default())
        };
        assert!(step(&mut cursor).unwrap().is_none());
        if rewrite {
            let at = fs::metadata(&server).unwrap().modified().unwrap();
            fs::write(&server, "modified()").unwrap();
            fs::File::open(&server).unwrap().set_modified(at).unwrap();
            fs::write(&config, &edited).unwrap();
        }
        let mut result = step(&mut cursor);
        for _ in 0..64 {
            if !matches!(result, Ok(None)) || cursor.needs_context() {
                break;
            }
            result = step(&mut cursor);
        }
        fs::write(&config, clean).unwrap();
        if matches!(result, Ok(None)) && cursor.needs_context() {
            result = step(&mut cursor);
        }
        if rewrite {
            assert_eq!(
                result.as_ref().err().map(|e| e.message.as_str()),
                Some("next_build_inputs_changed"),
                "an unverified middle observation was accepted after restoring the producer"
            );
            assert_eq!(fs::read(&server).unwrap(), b"modified()");
        } else {
            assert!(result.unwrap().unwrap().next_output_baseline.is_some());
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn storage_targeted_revalidation_holds_drift_and_pins_without_stopping_safe_caches() {
    let fixture = CheckoutFixture::new();
    let names = [
        "pinned",
        "changed",
        "unchanged",
        "expired",
        "edge",
        "atomic",
        "drift-atomic",
        "protected",
        "consumer",
        "dependency",
        "sibling",
        "owner",
    ];
    let (path, rows) = cache_inventory(&fixture, &names);
    let select = |names: &[&str], atomic, actor: &Caller| {
        fixture
            .storage
            .plan(
                storage_api::PlanRequest {
                    artifact_ids: names
                        .iter()
                        .map(|name| rows[*name].artifact_id.clone())
                        .collect(),
                    atomic,
                    automatic: false,
                    include_persistent_data: false,
                },
                actor,
            )
            .unwrap()
    };
    let pin = |name: &str| {
        fixture
            .storage
            .protect(
                storage_api::Protection {
                    artifact_id: rows[name].artifact_id.clone(),
                    expected_revision: rows[name].revision,
                    protected: true,
                },
                &caller(),
            )
            .unwrap()
    };
    let execute = |plan: &storage_api::CleanupPlan, actor: &Caller| {
        let request = storage_api::Start {
            plan_id: plan.plan_id.clone(),
            idempotency_key: format!("start-{}", plan.plan_id),
        };
        let queued = fixture.storage.start(request.clone(), actor).unwrap();
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job_id)
            .unwrap();
        let result = fixture.storage.start(request, actor).unwrap();
        assert_eq!(queued.job_id, result.job_id);
        assert_eq!(result.plan_id.as_ref(), Some(&plan.plan_id));
        result
    };
    let protected = pin("protected");
    let pair = ["edge", "protected"];
    for (actor, atomic) in [(administrator(), None), (caller(), Some(true))] {
        let review = select(&pair, atomic, &actor);
        assert!(review.atomic && !review.ready);
        assert_eq!(review.reclaimable_bytes, 0);
        assert_eq!(review.items[0].blockers, ["atomic_selection_blocked"]);
    }
    let review = select(&pair, Some(false), &administrator());
    assert!(!review.atomic && review.ready);
    let partial = execute(&review, &caller());
    assert!(
        matches!(partial.state, storage_api::JobState::Partial),
        "{partial:?}"
    );
    assert!(!path.join("edge").exists());
    assert!(
        fixture
            .storage
            .job(&partial.job_id)
            .unwrap()
            .recovery
            .is_none()
    );
    assert_eq!(
        fixture
            .storage
            .artifact(&protected.artifact_id)
            .unwrap()
            .revision,
        protected.revision
    );
    // Both members of a dependency closure must stay intact if the later
    // member acquires a pin after review, including when it is visited last.
    let mut consumer = fixture
        .storage
        .record(&rows["consumer"].artifact_id)
        .unwrap();
    consumer
        .artifact
        .dependencies
        .push(rows["dependency"].artifact_id.clone());
    fixture
        .storage
        .save_changed(
            consumer,
            rows["consumer"].revision,
            "dependency",
            &caller().actor(),
        )
        .unwrap();
    let graph = select(&["consumer", "sibling"], None, &caller());
    assert!(graph.ready && graph.items.len() == 3);
    fixture
        .storage
        .protect(
            storage_api::Protection {
                artifact_id: rows["consumer"].artifact_id.clone(),
                expected_revision: rows["consumer"].revision + 1,
                protected: true,
            },
            &caller(),
        )
        .unwrap();
    let result = execute(&graph, &caller());
    assert!(
        matches!(result.state, storage_api::JobState::Partial),
        "{result:?}"
    );
    assert_eq!(
        result.receipts[0].code.as_deref(),
        Some("coupled_item_blocked")
    );
    assert_eq!(
        result.receipts[1].code.as_deref(),
        Some("explicitly_protected")
    );
    assert_eq!(result.receipts[2].status, "removed");
    assert!(path.join("dependency/output").is_file() && path.join("consumer/output").is_file());
    assert!(!path.join("sibling").exists());
    let all = select(&["atomic", "drift-atomic"], Some(true), &caller());
    fs::write(path.join("drift-atomic/output"), "new work").unwrap();
    let result = execute(&all, &caller());
    assert!(
        matches!(result.state, storage_api::JobState::Failed),
        "{result:?}"
    );
    assert!(path.join("atomic/output").is_file());
    assert_eq!(
        result.receipts[0].code.as_deref(),
        Some("atomic_selection_blocked")
    );
    assert_eq!(result.receipts[1].code.as_deref(), Some("activity_changed"));
    let current = |name: &str| fixture.storage.artifact(&rows[name].artifact_id).unwrap();
    assert_eq!(current("atomic").revision, rows["atomic"].revision);
    assert!(current("atomic").deletable);
    let drifted = current("drift-atomic");
    assert!(
        !drifted.deletable && drifted.verified_at_ms.is_none(),
        "{drifted:?}"
    );
    assert!(drifted.reasons.iter().any(|r| r == "activity_changed"));

    let review = select(&["expired"], None, &caller());
    fixture
        .now
        .store(review.expires_at_ms + 1, Ordering::SeqCst);
    assert_eq!(
        fixture
            .storage
            .start(
                storage_api::Start {
                    plan_id: review.plan_id.clone(),
                    idempotency_key: "edge-local-plan".into()
                },
                &administrator()
            )
            .unwrap_err()
            .message,
        "plan_expired"
    );
    let result = execute(&review, &caller());
    assert!(
        matches!(result.state, storage_api::JobState::Completed),
        "{result:?}"
    );
    assert_eq!(result.refreshed_plan_ids.len(), 1);
    assert!(!path.join("expired").exists());
    let original = fixture.storage.stored_plan(&review.plan_id).unwrap();
    assert_eq!(original.public.expires_at_ms, review.expires_at_ms);
    assert_eq!(
        fixture
            .storage
            .stored_plan(&result.refreshed_plan_ids[0])
            .unwrap()
            .predecessor_id,
        Some(review.plan_id)
    );

    fixture.now.fetch_add(3 * 60 * 60 * 1000, Ordering::SeqCst);
    let review = select(&["pinned", "changed", "unchanged"], None, &caller());
    fs::write(path.join("changed/output"), "new work").unwrap();
    assert!(
        review.ready && review.items.iter().all(|item| item.requires_revalidation),
        "{review:?}"
    );
    let pinned = pin("pinned");
    let result = execute(&review, &caller());
    assert!(
        matches!(result.state, storage_api::JobState::Partial),
        "{result:?}"
    );
    assert_eq!(result.refreshed_plan_ids.len(), 1);
    assert_eq!(result.receipts.len(), 3);
    assert_eq!(
        result.receipts[0].code.as_deref(),
        Some("explicitly_protected")
    );
    assert_eq!(result.receipts[1].code.as_deref(), Some("activity_changed"));
    assert_eq!(result.receipts[2].status, "removed");
    let status = fixture.storage.job(&result.job_id).unwrap();
    check_status_advice(
        &fixture,
        &status,
        "activity_changed",
        "storage.artifact.get",
    );
    let options = &status.recovery.as_ref().unwrap().options;
    assert_eq!(options.len(), 1);
    assert_eq!(
        options[0].target.as_ref(),
        Some(&rows["changed"].artifact_id)
    );
    assert!(!path.join("unchanged").exists());
    assert_eq!(
        fs::read_to_string(path.join("changed/output")).unwrap(),
        "new work"
    );
    assert_eq!(
        fixture
            .storage
            .artifact(&pinned.artifact_id)
            .unwrap()
            .revision,
        pinned.revision
    );
    assert!(path.join("pinned/output").is_file());

    let review = select(&["owner"], None, &caller());
    fixture.fixture.database.transaction(|c| {
        c.execute("UPDATE repositories SET registered_by_uid=registered_by_uid+1 WHERE repository_id='project-alpha'",[])?;
        Ok(())
    }).unwrap();
    let result = execute(&review, &caller());
    assert!(
        matches!(result.state, storage_api::JobState::Failed),
        "{result:?}"
    );
    assert!(result.refreshed_plan_ids.is_empty());
    assert!(path.join("owner/output").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn storage_worktree_revalidation_compares_the_original_git_binding() {
    for edit in [
        "--skip-worktree",
        "--assume-unchanged",
        "large-inventory",
        "late-masked-write",
        "upstream",
        "unchanged",
    ] {
        let fixture = CheckoutFixture::new();
        let hidden = edit.starts_with("--");
        let large = edit == "large-inventory";
        if large {
            let (staged, tree) = tracked_listing_bytes(&fixture, 720);
            assert!(staged.max(tree) < crate::repository::GIT_AUDIT_OUTPUT_LIMIT);
            assert!(
                git(&fixture.checkout, &["ls-files", "-v", "-z", "--cached"]).len()
                    > crate::repository::WORKTREE_LIST_OUTPUT_LIMIT
            );
        }
        if hidden {
            git(
                &fixture.checkout,
                &["update-index", edit, "--", "source.txt"],
            );
            fs::write(fixture.checkout.join("source.txt"), "invisible source\n").unwrap();
            assert!(git(&fixture.checkout, &["status", "--porcelain=v1"]).is_empty());
        }
        fixture.fixture.database.transaction(|c|{
            c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('feature-checkout','project-alpha',$1,'t','t')",[fixture.checkout.to_string_lossy().as_ref()])?;
            Ok(())
        }).unwrap();
        let scan = fixture
            .storage
            .scan(
                storage_api::Scan {
                    root: None,
                    repository_id: Some("project-alpha".into()),
                    idempotency_key: "native-worktree".into(),
                },
                &caller(),
            )
            .unwrap();
        fixture
            .storage
            .execute_queued_job_for_fixture(&scan.job_id)
            .unwrap();
        let rows = fixture
            .storage
            .inventory(storage_api::List {
                repository_id: Some("project-alpha".into()),
                kind: Some(storage_api::Kind::Worktree),
                ..Default::default()
            })
            .unwrap();
        let row = rows
            .artifacts
            .first()
            .expect("native worktree in scoped scan");
        let target = fixture
            .storage
            .register(
                storage_api::Register {
                    artifact_id: row.artifact_id.clone(),
                    expected_revision: row.revision,
                    repository_id: row.repository_id.clone(),
                    effect: storage_api::Effect::SourceWorktree,
                    reviewed_ignored_files: None,
                    reason: "Published test worktree".into(),
                },
                &caller(),
            )
            .unwrap();
        if hidden || large {
            let ordinary = fixture.plan();
            if hidden {
                assert!(
                    !ordinary.ready && ordinary.requires_approval,
                    "{ordinary:?}"
                );
                assert!(
                    ordinary.targets[0]
                        .possible_data_loss
                        .iter()
                        .any(|reason| reason == "masked_tracked_files")
                );
                assert_eq!(
                    fs::read_to_string(fixture.checkout.join("source.txt")).unwrap(),
                    "invisible source\n"
                );
            } else {
                assert!(
                    ordinary.ready && !ordinary.requires_approval,
                    "{ordinary:?}"
                );
            }
            assert!(!target.deletable, "{target:?}");
            assert!(
                target
                    .reasons
                    .iter()
                    .any(|r| r == "worktree_index_review_required"),
                "{target:?}"
            );
            continue;
        }
        assert!(target.deletable, "{target:?}");
        fixture.now.fetch_add(3 * 60 * 60 * 1000, Ordering::SeqCst);
        let plan = fixture
            .storage
            .plan(
                storage_api::PlanRequest {
                    artifact_ids: vec![target.artifact_id],
                    atomic: None,
                    automatic: false,
                    include_persistent_data: true,
                },
                &caller(),
            )
            .unwrap();
        assert!(
            plan.ready && plan.items[0].requires_revalidation,
            "{plan:?}"
        );
        let masked = edit == "late-masked-write";
        let changed = edit != "unchanged";
        if masked {
            // A tracked write can leave the Git status, public Git binding,
            // allocated space, latest mtime and entry count unchanged.
            let source = fixture.checkout.join("source.txt");
            let modified = source.metadata().unwrap().modified().unwrap();
            git(
                &fixture.checkout,
                &["update-index", "--skip-worktree", "--", "source.txt"],
            );
            let before = crate::storage::fs::measure(&fixture.checkout).unwrap();
            fs::write(&source, "invisible source\n").unwrap();
            fs::File::open(&source)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            let after = crate::storage::fs::measure(&fixture.checkout).unwrap();
            assert_eq!(
                (before.newest_modified_ns, before.bytes, before.entries),
                (after.newest_modified_ns, after.bytes, after.entries)
            );
            assert!(
                git(
                    &fixture.checkout,
                    &["--no-optional-locks", "status", "--porcelain=v1"]
                )
                .is_empty()
            );
        } else if changed {
            // Same SHA and files. Upstream metadata lives outside the worktree.
            git(
                &fixture.checkout,
                &["branch", "--set-upstream-to=origin/main", "feature"],
            );
        }
        let queued = fixture
            .storage
            .start(
                storage_api::Start {
                    plan_id: plan.plan_id,
                    idempotency_key: "worktree-removal".into(),
                },
                &caller(),
            )
            .unwrap();
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job_id)
            .unwrap();
        let result = fixture.storage.job(&queued.job_id).unwrap();
        assert_eq!(fixture.checkout.exists(), changed, "{result:?}");
        if masked {
            assert_eq!(
                fs::read_to_string(fixture.checkout.join("source.txt")).unwrap(),
                "invisible source\n"
            );
            assert_eq!(result.reclaimed_bytes, 0);
        }
        assert_eq!(
            result.refreshed_plan_ids.len(),
            usize::from(!changed),
            "{result:?}"
        );
        assert!(fixture.fixture.repository.join("source.txt").is_file());
    }
}
