use super::*;
use devcoordinator2_api::ProtocolError;
use serde_json::{Value, json};

pub(super) const TWO_CHECKS: &str = r#"
schema = 2
[test.all]
[[test.all.check]]
name = "unit"
tier = "development"
command = ["true"]
[[test.all.check]]
name = "other"
tier = "release"
command = ["true"]
"#;

impl LifecycleWorld {
    pub(super) fn start_selection(&self, mut args: Value) -> Result<TestStarted, ProtocolError> {
        args["path"] = json!(self.worktree);
        self.lifecycle
            .start(serde_json::from_value(args).unwrap(), &self.caller)
    }

    pub(super) fn failed_origin(&self) -> TestStarted {
        self.systemd.next_exit.store(1, Ordering::SeqCst);
        let failed = self.start_selection(json!({})).unwrap();
        self.systemd.finish(&failed.unit);
        self.wait_status(TestStatus::Failed);
        failed
    }

    fn retry_selection(
        &self,
        origin: &TestStarted,
        mut args: Value,
    ) -> Result<TestStarted, ProtocolError> {
        args["path"] = json!(self.worktree);
        args["run_id"] = json!(origin.run_id);
        self.lifecycle
            .retry(serde_json::from_value(args).unwrap(), &self.caller)
    }

    pub(super) fn assert_held_by(
        &self,
        result: Result<TestStarted, ProtocolError>,
        owner: &TestStarted,
    ) {
        let err = result.unwrap_err();
        assert_eq!(err.code, ErrorCode::WorktreeBusy);
        let guidance = err.recovery.unwrap();
        assert_eq!(guidance.run_id.as_deref(), Some(owner.run_id.as_str()));
        assert!(guidance.waitable);
        assert!(
            guidance
                .options
                .iter()
                .any(|option| option.operation.as_deref() == Some("test.wait"))
        );
        assert_eq!(self.wait_status(TestStatus::Running).run_id, owner.run_id);
    }
}

#[test]
fn selected_run_never_claims_another_check_a_complete_run_or_a_different_tier() {
    let world = LifecycleWorld::new();
    std::fs::write(world.worktree.join(".devcoordinator.toml"), TWO_CHECKS).unwrap();
    let unit = world.start_selection(json!({"checks":["unit"]})).unwrap();
    assert!(unit.timed_checks.is_empty());
    assert!(
        serde_json::to_value(&unit)
            .unwrap()
            .get("timed_checks")
            .is_none()
    );
    let attached = world
        .start_selection(json!({"test":"all", "checks":["unit"]}))
        .unwrap();
    assert!(attached.attached);
    assert_eq!(attached.run_id, unit.run_id);
    for args in [
        json!({"checks":["other"]}),
        json!({}),
        json!({"checks":["unit"],"tier":"development"}),
        json!({"checks":["unit"],"timed_checks":["unit"]}),
    ] {
        world.assert_held_by(world.start_selection(args), &unit);
    }
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
    world.systemd.finish(&unit.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn timed_checks_keep_release_proof_and_conflicts_do_not_stop_another_run() {
    let world = LifecycleWorld::new();
    std::fs::write(world.worktree.join(".devcoordinator.toml"), TWO_CHECKS).unwrap();
    let request = json!({"timed_checks":["unit","other"]});
    world.systemd.fail_spawn.store(true, Ordering::SeqCst);
    assert_eq!(
        world.start_selection(request.clone()).unwrap_err().code,
        ErrorCode::TestStartFailed
    );
    assert!(
        world
            .lifecycle
            .admission_status()
            .unwrap()
            .active_runs
            .is_empty()
    );
    world.systemd.fail_spawn.store(false, Ordering::SeqCst);

    let release = world.start_selection(request).unwrap();
    assert!(release.readiness_eligible);
    assert_eq!(release.proof, ApiProofKind::Complete);
    assert!(release.selection.is_empty());
    assert_eq!(release.timed_checks, ["other", "unit"]);
    let active = world.wait_status(TestStatus::Running);
    assert_eq!(active.timed_checks, release.timed_checks);
    let same = world
        .start_selection(json!({"timed_checks":["other","unit"]}))
        .unwrap();
    assert!(same.attached);
    assert_eq!(same.run_id, release.run_id);
    assert_eq!(same.timed_checks, release.timed_checks);
    world.assert_held_by(world.start_selection(json!({})), &release);
    world.assert_held_by(
        world.start_selection(json!({"timed_checks":["unit"]})),
        &release,
    );

    let (path, ordinary) = world.start_other();
    let replace_other = serde_json::from_value(json!({
        "path":path,"mode":"replace","replace_run_id":ordinary.run_id,
        "timed_checks":["unit"]
    }))
    .unwrap();
    assert_eq!(
        world
            .lifecycle
            .start(replace_other, &world.caller)
            .unwrap_err()
            .code,
        ErrorCode::Busy
    );
    assert_eq!(
        world.wait_status_at(&path, TestStatus::Running).run_id,
        ordinary.run_id
    );
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);

    let successor = world
        .start_selection(json!({
            "mode":"replace","replace_run_id":release.run_id,
            "checks":["unit"],"timed_checks":["unit"]
        }))
        .unwrap();
    assert_eq!(successor.superseded_run_id, Some(release.run_id));
    assert_eq!(successor.proof, ApiProofKind::Selected);
    assert!(!successor.readiness_eligible);
    world.systemd.finish(&successor.unit);
    assert_eq!(world.wait_status(TestStatus::Passed).timed_checks, ["unit"]);
    world.systemd.finish(&ordinary.unit);
    let terminal = world.wait_status_at(&path, TestStatus::Passed);
    assert!(
        serde_json::to_value(terminal)
            .unwrap()
            .get("timed_checks")
            .is_none()
    );
}

#[test]
fn invalid_timed_checks_are_rejected_before_replacing_the_named_owner() {
    let world = LifecycleWorld::new();
    let config = format!(
        r#"{TWO_CHECKS}
[[test.all.check]]
name="server"
tier="release"
command=["true"]
completion="event"
[[test.all.check]]
name="build"
tier="release"
phase="build"
command=["true"]
[[test.all.check]]
name="cases"
tier="release"
case_command=["true"]
cases=[{{id="one",args=[]}}]
[[test.all.check]]
name="cached"
tier="release"
cacheable=true
cache_inputs=["input"]
produces=["output"]
command=["true"]
"#
    );
    std::fs::write(world.worktree.join(".devcoordinator.toml"), config).unwrap();
    let owner = world.start_selection(json!({"checks":["unit"]})).unwrap();
    for mut args in [
        json!({"timed_checks":["unit","unit"]}),
        json!({"timed_checks":["unknown"]}),
        json!({"timed_checks":["unit","0-3,24-27"]}),
        json!({"timed_checks":["x".repeat(65)]}),
        json!({"timed_checks":vec!["unit";257]}),
        json!({"timed_checks":["other"],"tier":"development"}),
        json!({"timed_checks":["unit"],"checks":["other"]}),
        json!({"timed_checks":["server"]}),
        json!({"timed_checks":["build"]}),
        json!({"timed_checks":["cases"]}),
        json!({"timed_checks":["cached"]}),
    ] {
        args["mode"] = json!("replace");
        args["replace_run_id"] = json!(owner.run_id);
        let error = world.start_selection(args.clone()).unwrap_err();
        assert_eq!(error.code, ErrorCode::ParamsInvalid, "{args}: {error:?}");
    }
    assert!(
        serde_json::from_value::<StartTest>(json!({
            "path":world.worktree,"timed_checks":["unit"],"cpus":"0-3"
        }))
        .is_err()
    );
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    assert_eq!(world.wait_status(TestStatus::Running).run_id, owner.run_id);
    world.systemd.finish(&owner.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn edited_source_never_attaches_to_an_earlier_release_run() {
    let world = LifecycleWorld::new();
    let release = world.start_selection(json!({})).unwrap();
    assert!(release.readiness_eligible);
    std::fs::write(world.worktree.join("NOTES.md"), "edited during run").unwrap();
    world.assert_held_by(world.start_selection(json!({})), &release);
    world.systemd.finish(&release.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn retry_of_an_earlier_failure_preserves_a_newer_active_run() {
    let world = LifecycleWorld::new();
    let origin = world.failed_origin();
    let active = world.start_selection(json!({"checks":["unit"]})).unwrap();
    world.assert_held_by(
        world.retry_selection(&origin, json!({"check":"unit"})),
        &active,
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
    let replace = json!({"check":"unit","mode":"replace","replace_run_id":active.run_id});
    let retry = world.retry_selection(&origin, replace.clone()).unwrap();
    assert_eq!(retry.superseded_run_id, Some(active.run_id));
    assert_eq!(retry.proof, ApiProofKind::Retry);
    assert_eq!(retry.origin_run_id.as_ref(), Some(&origin.run_id));
    assert!(!retry.readiness_eligible);
    let equivalent = world
        .retry_selection(&origin, json!({"check":"unit"}))
        .unwrap();
    assert!(equivalent.attached);
    assert_eq!(equivalent.run_id, retry.run_id);
    let stale = world.retry_selection(&origin, replace).unwrap_err();
    assert_eq!(
        stale.recovery.unwrap().state.as_deref(),
        Some("replacement_changed")
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 3);
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 1);
    world.systemd.finish(&retry.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn stale_retry_runs_a_fresh_diagnostic_and_preserves_old_evidence() {
    let world = LifecycleWorld::new();
    let failed = world.failed_origin();
    let retained = || {
        TestRunStore
            .find_evidence(&world.worktree, &failed.run_id)
            .unwrap()
            .unwrap()
    };
    let before = retained();
    std::fs::write(world.worktree.join("NOTES.md"), "new source").unwrap();
    let fresh = world
        .retry_selection(&failed, json!({"check":"unit"}))
        .unwrap();
    assert_ne!(fresh.run_id, failed.run_id);
    assert!(!fresh.readiness_eligible);
    assert_eq!(fresh.proof, ApiProofKind::Selected);
    assert_eq!(fresh.selection, ["unit"]);
    assert_eq!(fresh.origin_run_id, None);
    assert_eq!(fresh.fresh_from_run_id.as_ref(), Some(&failed.run_id));
    world.systemd.finish(&fresh.unit);
    let passed = world.wait_status(TestStatus::Passed);
    assert!(!passed.readiness_eligible);
    assert_eq!(passed.proof, ApiProofKind::Selected);
    assert_eq!(passed.fresh_from_run_id.as_ref(), Some(&failed.run_id));
    assert_eq!(retained(), before);
}

#[test]
fn retry_checks_artifacts_even_when_git_ignores_changed_or_removed_build_outputs() {
    let world = LifecycleWorld::new();
    let artifact = world.worktree.join("build.bin");
    std::fs::write(world.worktree.join(".gitignore"), "build.bin\n").unwrap();
    std::fs::write(&artifact, b"earlier").unwrap();
    std::fs::write(
        world.worktree.join(".devcoordinator.toml"),
        r#"
schema = 2
[[test.all.check]]
name = "build"
tier = "release"
command = ["true"]
produces = ["build.bin"]
[[test.all.check]]
name = "unit"
tier = "release"
requires = ["build"]
command = ["true"]
"#,
    )
    .unwrap();
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let origin = world.start();
    let current = world.worktree.join(".devcoordinator/test/current");
    let path = current.join(REPORT_FILE);
    let mut report = ExecutionReport::from_json(&std::fs::read(&path).unwrap()).unwrap();
    let build = report
        .checks
        .iter_mut()
        .find(|row| row.name == "build")
        .unwrap();
    build.status = LeafStatus::Passed;
    build.exit.code = Some(0);
    build.artifacts =
        devcoordinator2_executor_core::artifact_receipts(&world.worktree, &["build.bin".into()])
            .unwrap();
    report.counts.insert("passed".into(), 1);
    report.counts.insert("failed".into(), 1);
    report.validate().unwrap();
    std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
    world.systemd.finish(&origin.unit);
    world.wait_status(TestStatus::Failed);
    let retry = || {
        world
            .retry_selection(&origin, json!({"check":"unit"}))
            .unwrap()
    };
    let plan = || {
        ExecutionPlan::from_json(&std::fs::read(current.join("check-plan.json")).unwrap()).unwrap()
    };
    let same = retry();
    assert_eq!(same.proof, ApiProofKind::Retry);
    assert_eq!(same.origin_run_id.as_ref(), Some(&origin.run_id));
    assert!(plan().reused.contains_key("build"));
    world
        .command
        .edit_while_hashing_receipts
        .store(true, Ordering::SeqCst);
    let edited = world.retry_selection(&origin, json!({"check":"unit"}));
    world.systemd.finish(&same.unit);
    world.wait_status(TestStatus::Passed);
    let refused = edited.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Busy);
    assert_eq!(
        refused.recovery.unwrap().state.as_deref(),
        Some("test_inputs_changed")
    );
    std::fs::remove_file(world.worktree.join("NOTES.md")).unwrap();
    for remove in [false, true] {
        if remove {
            std::fs::remove_file(&artifact).unwrap();
        } else {
            std::fs::write(&artifact, b"changed").unwrap();
        }
        let fresh = retry();
        assert_eq!(fresh.source_digest, origin.source_digest);
        assert_eq!(fresh.proof, ApiProofKind::Selected);
        assert_eq!(fresh.fresh_from_run_id.as_ref(), Some(&origin.run_id));
        assert!(fresh.origin_run_id.is_none());
        assert!(!fresh.readiness_eligible);
        let current_plan = plan();
        assert!(current_plan.reused.is_empty());
        assert_eq!(
            current_plan
                .checks
                .iter()
                .map(|check| check.name.as_str())
                .collect::<Vec<_>>(),
            ["build", "unit"]
        );
        world.systemd.finish(&fresh.unit);
        world.wait_status(TestStatus::Passed);
    }
}

#[test]
fn composed_retry_preserves_targets_and_tier_when_the_composition_name_changes() {
    let world = LifecycleWorld::new();
    let file = world.worktree.join(".devcoordinator.toml");
    let config = r#"
schema = 2
[[test.alpha.check]]
name = "unit"
tier = "development"
command = ["true"]
[[test.beta.check]]
name = "unit"
tier = "development"
command = ["true"]
"#;
    std::fs::write(&file, config).unwrap();
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let failed = world
        .start_selection(json!({
            "targets":["beta","alpha"],"tier":"development","timed_checks":["alpha/unit"]
        }))
        .unwrap();
    let resolved = &failed.timed_checks[0];
    assert!(resolved.starts_with("alpha-unit-"));
    let repeated = world
        .start_selection(json!({
            "targets":["alpha","beta"],"tier":"development","timed_checks":["alpha/unit", resolved],
            "mode":"replace","replace_run_id":failed.run_id
        }))
        .unwrap_err();
    assert_eq!(repeated.code, ErrorCode::ParamsInvalid);
    let same = world
        .start_selection(json!({
            "targets":["alpha","beta"],"tier":"development","timed_checks":[resolved]
        }))
        .unwrap();
    assert!(same.attached);
    assert_eq!(same.run_id, failed.run_id);
    world.systemd.finish(&failed.unit);
    world.wait_status(TestStatus::Failed);
    std::fs::write(&file, format!("{config}\n# edited\n")).unwrap();
    let fresh = world
        .retry_selection(&failed, json!({"check":"alpha/unit"}))
        .unwrap();
    assert_ne!(fresh.test, failed.test);
    assert!(fresh.timed_checks.is_empty());
    assert_eq!(fresh.requested_tier, ApiValidationTier::Development);
    assert_eq!(fresh.fresh_from_run_id.as_ref(), Some(&failed.run_id));
    assert_eq!(fresh.targets, ["alpha", "beta"]);
    assert!(!fresh.readiness_eligible);
    assert_eq!(fresh.proof, ApiProofKind::Selected);
    assert!(fresh.selection[0].starts_with("alpha-unit-"));
    let alias = world
        .retry_selection(&failed, json!({"check":fresh.selection[0]}))
        .unwrap();
    assert!(alias.attached);
    assert_eq!(alias.run_id, fresh.run_id);
    world.assert_held_by(
        world.retry_selection(&failed, json!({"check":"beta/unit"})),
        &fresh,
    );
    world.systemd.finish(&fresh.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn explicit_replacement_requires_the_exact_owner_even_after_a_concurrent_launch() {
    use std::sync::Barrier;
    let world = LifecycleWorld::new();
    let first = world.start_selection(json!({})).unwrap();
    for invalid in [
        json!({"mode":"replace"}),
        json!({"replace_run_id":first.run_id}),
    ] {
        assert_eq!(
            world.start_selection(invalid).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }
    let replace = json!({"mode":"replace","replace_run_id":first.run_id});
    world.systemd.fail_stop.store(true, Ordering::SeqCst);
    assert!(world.start_selection(replace.clone()).is_err());
    world.systemd.fail_stop.store(false, Ordering::SeqCst);
    let still_owned = world.start_selection(json!({})).unwrap();
    assert!(still_owned.attached);
    assert_eq!(still_owned.run_id, first.run_id);

    let barrier = Barrier::new(2);
    let mut results = std::thread::scope(|scope| {
        let start = || {
            barrier.wait();
            world.start_selection(replace.clone())
        };
        let request = scope.spawn(start);
        [start(), request.join().unwrap()]
    });
    results.sort_by_key(Result::is_err);
    let [accepted, stale] = results;
    let successor = accepted.unwrap();
    let error = stale.unwrap_err();
    assert_eq!(error.code, ErrorCode::WorktreeBusy);
    let guidance = error.recovery.unwrap();
    assert_eq!(guidance.state.as_deref(), Some("replacement_changed"));
    assert!(!guidance.retryable && !guidance.waitable);
    assert_eq!(guidance.run_id.as_ref(), Some(&successor.run_id));
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 1);
    assert_eq!(successor.superseded_run_id.as_ref(), Some(&first.run_id));
    world.systemd.finish(&successor.unit);
    world.wait_status(TestStatus::Passed);
    assert_eq!(
        world.start_selection(replace).unwrap_err().code,
        ErrorCode::WorktreeBusy
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
}

#[test]
fn edits_during_launch_inventory_cannot_receive_an_earlier_source_digest() {
    let world = LifecycleWorld::new();
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    *world.systemd.recovery_gate.lock().unwrap() = Some(gate.clone());
    let outcome = std::thread::scope(|scope| {
        let first = scope.spawn(|| world.start_selection(json!({})));
        let (state, timed) = gate
            .1
            .wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(8), |state| {
                !state.0
            })
            .unwrap();
        drop(state);
        assert!(!timed.timed_out());
        let refused = world
            .start_selection(json!({"wait_for_slot":false}))
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Busy);
        let guidance = refused.recovery.unwrap();
        assert_eq!(guidance.state.as_deref(), Some("test_launch_pending"));
        assert!(guidance.run_id.is_none());
        let deadline = (OffsetDateTime::now_utc() + time::Duration::milliseconds(250))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let expired = world
            .start_selection(json!({"deadline_at":deadline}))
            .unwrap_err();
        assert_eq!(expired.code, ErrorCode::WaitDeadlineReached);
        std::fs::write(world.worktree.join("NOTES.md"), "edit during inventory").unwrap();
        gate.0.lock().unwrap().1 = true;
        gate.1.notify_all();
        first.join().unwrap()
    });
    let launched = match outcome {
        Ok(started) => started,
        Err(error) => {
            assert_eq!(error.code, ErrorCode::Busy);
            assert_eq!(
                error.recovery.unwrap().state.as_deref(),
                Some("test_inputs_changed")
            );
            world.start_selection(json!({})).unwrap()
        }
    };
    world.systemd.finish(&launched.unit);
    world.wait_status(TestStatus::Passed);
    assert_eq!(
        launched.source_digest,
        devcoordinator2_executor_core::source_digest(&world.worktree).unwrap()
    );
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn retry_preserves_original_check_and_resolves_current_prerequisites_across_a_default_change() {
    let world = LifecycleWorld::new();
    std::fs::write(world.worktree.join(".gitignore"), ".devcoordinator.toml\n").unwrap();
    let failed = world.failed_origin();
    std::fs::write(
        world.worktree.join(".devcoordinator.toml"),
        r#"
schema = 2
[test]
default = "new"
[[test.new.check]]
name="unit"
tier="release"
command=["true"]
[[test.all.check]]
name="setup"
tier="release"
command=["true"]
[[test.all.check]]
name="unit"
tier="release"
requires=["setup"]
command=["true"]
"#,
    )
    .unwrap();
    let fresh = world
        .retry_selection(&failed, json!({"check":"unit"}))
        .unwrap();
    assert_eq!(fresh.test, "all");
    assert_eq!(fresh.source_digest, failed.source_digest);
    assert_ne!(fresh.config_digest, failed.config_digest);
    assert_eq!(fresh.fresh_from_run_id.as_ref(), Some(&failed.run_id));
    assert_eq!(fresh.proof, ApiProofKind::Selected);
    assert_eq!(fresh.selection, ["unit"]);
    let plan = ExecutionPlan::from_json(
        &std::fs::read(
            world
                .worktree
                .join(".devcoordinator/test/current/check-plan.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(plan.reused.is_empty());
    assert_eq!(
        plan.checks
            .iter()
            .map(|check| check.name.as_str())
            .collect::<Vec<_>>(),
        ["setup", "unit"]
    );
    let duplicate = world
        .retry_selection(&failed, json!({"check":"unit"}))
        .unwrap();
    assert!(duplicate.attached);
    assert_eq!(duplicate.run_id, fresh.run_id);
    world.assert_held_by(
        world.start_selection(json!({"test":"all","checks":["unit"]})),
        &fresh,
    );
    world.systemd.finish(&fresh.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn removed_check_and_wrong_origin_are_refused_before_replacement() {
    let world = LifecycleWorld::new();
    let failed = world.failed_origin();
    std::fs::write(
        world.worktree.join(".devcoordinator.toml"),
        TWO_CHECKS.replace("unit", "renamed"),
    )
    .unwrap();
    let newer = world.start_selection(json!({})).unwrap();
    let refused = world
        .retry_selection(
            &failed,
            json!({"mode":"replace","replace_run_id":newer.run_id,"check":"unit"}),
        )
        .unwrap_err();
    let guidance = refused.recovery.unwrap();
    assert_eq!(guidance.run_id.as_ref(), Some(&failed.run_id));
    assert_eq!(guidance.state.as_deref(), Some("retry_selection_invalid"));
    assert!(!guidance.retryable && !guidance.waitable);
    for args in [
        json!({"check":"renamed"}),
        json!({"check":"other"}),
        json!({"check":"unit","test":"another"}),
    ] {
        assert!(world.retry_selection(&failed, args).is_err());
    }
    assert_eq!(world.wait_status(TestStatus::Running).run_id, newer.run_id);
    world.systemd.finish(&newer.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn corrupt_retry_receipts_cannot_authorize_fresh_execution_or_replacement() {
    let world = LifecycleWorld::new();
    let origin = world.failed_origin();
    let active = world.start_selection(json!({"checks":["unit"]})).unwrap();
    let path = world.worktree.join(".devcoordinator/test/evidence.json");
    let original = std::fs::read(&path).unwrap();
    let baseline: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(baseline["runs"][0]["run_id"], origin.run_id);
    for field in ["source_digest", "config_digest", "checks", "duplicate-run"] {
        let mut damaged = baseline.clone();
        let receipt = &mut damaged["runs"][0];
        if field == "duplicate-run" {
            let duplicate = receipt.clone();
            damaged["runs"].as_array_mut().unwrap().push(duplicate);
        } else if field == "checks" {
            let duplicate = receipt["checks"][0].clone();
            receipt["checks"].as_array_mut().unwrap().push(duplicate);
        } else {
            receipt[field] = json!("broken");
        }
        std::fs::write(&path, serde_json::to_vec(&damaged).unwrap()).unwrap();
        let result = world.retry_selection(
            &origin,
            json!({
                "check":"unit", "mode":"replace","replace_run_id":active.run_id
            }),
        );
        std::fs::write(&path, &original).unwrap();
        let refusal = result.unwrap_err();
        assert_eq!(refusal.code, ErrorCode::TestStartFailed);
        let recovery = refusal.recovery.unwrap();
        assert_eq!(recovery.state.as_deref(), Some("retry_origin_invalid"));
        assert_eq!(recovery.run_id.as_ref(), Some(&origin.run_id));
        assert_eq!(
            recovery.options[0].operation.as_deref(),
            Some("test.history")
        );
        assert!(!recovery.retryable && !recovery.waitable);
    }
    assert_eq!(world.wait_status(TestStatus::Running).run_id, active.run_id);
    assert_eq!(world.systemd.stops.load(Ordering::SeqCst), 0);
    world.systemd.finish(&active.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn a_selected_or_foreign_origin_cannot_be_promoted_on_changed_source() {
    let world = LifecycleWorld::new();
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let diagnostic = world.start_selection(json!({"checks":["unit"]})).unwrap();
    world.systemd.finish(&diagnostic.unit);
    world.wait_status(TestStatus::Failed);
    std::fs::write(world.worktree.join("NOTES.md"), "new edit").unwrap();
    let refused = world
        .retry_selection(&diagnostic, json!({"check":"unit"}))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::TestStartFailed);
    let (other_path, other) = world.start_other();
    let refused = world
        .retry_selection(&other, json!({"check":"unit"}))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::TestStartFailed);
    assert_eq!(
        world
            .start_selection(json!({"expected_worktree_id":other.worktree_id}))
            .unwrap_err()
            .code,
        ErrorCode::ConfigurationConflict
    );
    world.systemd.finish(&other.unit);
    world.wait_status_at(&other_path, TestStatus::Passed);
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 2);
}
