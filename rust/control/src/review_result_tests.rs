use super::*;
use crate::automation_test_support::Fixture;
use crate::repository::Registry;
use serde_json::json;
use std::sync::Arc;

const BEFORE: &str = "t20260903T120718Z-57067c";
const AFTER: &str = "t20260903T120719Z-57067d";

fn run_ref(run: &str) -> EvidenceRef {
    EvidenceRef {
        kind: EvidenceKind::Run,
        reference: format!("w1111111111111111/{run}"),
    }
}

pub(super) fn applied_fixture() -> (Fixture, Record, u64) {
    applied_with_prices(None)
}

fn applied_with_prices(prices: Option<(u64, u64)>) -> (Fixture, Record, u64) {
    let mut fixture = Fixture::new();
    let mut request = super::tests::record(&fixture);
    let home = fixture.repository.parent().unwrap().join("usage-source");
    let now = 1_700_000_000_000u64;
    let peer = crate::usage_api_fixture::Peer::start(
        fixture._temporary.path(),
        &home,
        move |params| {
            let tokens = if params["fromAt"].as_u64().unwrap_or(0) >= now - 49_999 {
                60
            } else {
                100
            };
            let mut value = crate::usage_api_fixture::response(params, now, tokens);
            let task = if tokens == 100 { "spec" } else { "next" };
            let mut effort = value["review"]["outcomes"]["totals"].clone();
            if let Some((before, after)) = prices {
                let price = if task == "spec" { before } else { after };
                // Fixture prices are disjoint, and reasoning is part of output.
                effort["cost"] = json!({
                    "basis":"api_equivalent","currency":"USD","processing_tier":"standard","status":"complete",
                    "input_tokens": tokens-10, "cached_input_tokens":30,"cache_write_tokens":5,
                    "uncached_input_tokens":tokens-45,"output_tokens":10,"reasoning_tokens":7,
                    "input_usd_micros":price-15, "cached_input_usd_micros":2,
                    "cache_write_usd_micros":3,"output_usd_micros":10,
                    "estimated_usd_micros":price,"priced_observations":1,"unknown_observations":0,
                    "rate_card_refs":["fixture-price@1"]
                });
            }
            let outcomes = &mut value["review"]["outcomes"];
            outcomes["rows"] = json!([{"outcomeId":task,"workstreamId":"spec","effort":effort}]);
            outcomes["attributed"] = effort;
            outcomes["unattributed"] =
                serde_json::to_value(devcoordinator2_api::outcomes::OutcomeEffort::default())
                    .unwrap();
            outcomes["unattributedReasons"] = json!({});
            outcomes["coverage"] = json!("complete");
            outcomes["totalRows"] = json!(1);
            value["review"]["activities"][0]["total_tokens"] = json!(tokens);
            value
        },
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    fixture.usage_peer = Some(peer);
    fixture.service = ReviewService::new(
        fixture.database.clone(),
        UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
            Arc::new(crate::platform::HostClock),
        ),
    );
    let directory = fixture.repository.join(".devcoordinator/test");
    std::fs::create_dir_all(&directory).unwrap();
    let runs = [
        (BEFORE, now - 58_000, now - 52_000),
        (AFTER, now - 25_000, now - 20_000),
    ];
    fixture.database.call(move |connection| {
        let start = timestamp(now - 60_000).unwrap();
        let next = timestamp(now - 26_000).unwrap();
        connection.execute("UPDATE tasks SET created_at=$1 WHERE task_id='spec'", [&start])?;
        connection.execute("INSERT INTO tasks(task_id,repository_id,seq,position,title,outcome,kind,status,created_at,created_by,updated_at) VALUES('next','project-alpha',2,2,'Next change','Same verification','improvement','in_progress',$1,'fixture',$1)", [&next])?;
        Ok(())
    }).unwrap();
    let history = runs.iter().map(|(run,start,end)| {
        let task = if *run == BEFORE { "spec" } else { "next" };
        json!({"run_id":run,"test":"focused","status":"passed","started_at":timestamp(*start).unwrap(),
            "finished_at":timestamp(*end).unwrap(),"duration_seconds":5.0,"exit_code":0,
            "work":{"source":"request","context":{"version":1,"native_project_id":"project-alpha",
                "thread_id":"fixture-thread","workstream_id":"spec","outcome_id":task}}})
    }).collect::<Vec<_>>();
    std::fs::write(
        directory.join("history.json"),
        serde_json::to_vec(&json!({"schema":2,"runs":history})).unwrap(),
    )
    .unwrap();
    std::fs::write(directory.join("evidence.json"), serde_json::to_vec(&json!({"schema":2,"runs":runs.iter().map(|(run,_,_)| json!({"run_id":run,"test":"focused","proof":"selected","status":"passed","source_digest":"a".repeat(64),"config_digest":"b".repeat(64),"requested_tier":"development","readiness_eligible":false,"selection":[],"checks":[]})).collect::<Vec<_>>()})).unwrap()).unwrap();
    request.record.window_start_ms = now - 60_000;
    request.record.window_end_ms = now - 49_999;
    let before = fixture
        .service
        .prepare(prepare(&request.record), now)
        .unwrap();
    request.record.experiment.baseline.evidence_refs =
        vec![before.source_refs[0].clone(), run_ref(BEFORE)];
    request.record.experiment.baseline.missing_measurements = before.coverage_gaps;
    request.record.experiment.baseline.interpretation =
        "One measured model request used 100 provider-reported tokens before the change.".into();
    request.record.efficiency = Some(AgentEfficiency {
        activity: "coding".into(),
        workflow_change: "Reuse parsed configuration during agent discovery.".into(),
        comparable_work: "A change to the same configuration, with the same focused validation."
            .into(),
        owner: "implementation agent".into(),
        next_measurement:
            "At the next verified change compare wall time first, then priced token cost.".into(),
        follow_up_of: None,
        baseline: Some(OutcomeTiming {
            outcome_id: "spec".into(),
            started_at_ms: now - 60_000,
            verified_at_ms: now - 52_000,
            quality: run_ref(BEFORE),
        }),
        result: None,
    });
    request.record.experiment.disposition = Disposition::Applied;
    request
        .record
        .assessment
        .as_mut()
        .unwrap()
        .findings
        .push(Finding {
            cause: "repeat-discovery".into(),
            observation: 0,
            action: Action::Apply,
            previous: None,
            response: "Reuse the identical configuration read while still checking input identity."
                .into(),
        });
    request.record.experiment.hypothesis = "Reusing unchanged configuration removes a redundant tool read from the same bounded workload.".into();
    request.record.experiment.chosen_action =
        "Reuse parsed configuration for identical inputs while preserving all required validation."
            .into();
    request.record.experiment.success_criteria =
        "Reduce time to passing verification, then API cost at equal time.".into();
    request.record.experiment.rollback_condition =
        "Revert reuse if changed inputs become stale or the required quality verification fails."
            .into();
    request.record.experiment.reason =
        "Repeating discovery on unchanged inputs delayed the agent's accepted result.".into();
    request.record.experiment.observations[0].kind = ObservationKind::AvoidableWork;
    request.record.experiment.observations[0].interpretation = "The baseline repeats a configuration read that the result avoids. Intentional repeated quality validation is retained, not classified as waste.".into();
    (fixture, request, now)
}

pub(super) fn measured_fixture() -> (Fixture, Record, u64) {
    measured_with_prices(None)
}

fn measured_with_prices(prices: Option<(u64, u64)>) -> (Fixture, Record, u64) {
    comparison_fixture(prices, None)
}

fn comparison_fixture(
    prices: Option<(u64, u64)>,
    skipped_reason: Option<String>,
) -> (Fixture, Record, u64) {
    let (fixture, mut request, now) = applied_with_prices(prices);
    let applied = fixture
        .service
        .record(request.clone(), "fixture", now - 49_999)
        .unwrap();
    request.expected_revision = applied.revision;
    let when = timestamp(now - 21_000).unwrap();
    fixture.database.call(|c|{
        c.execute("INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,created_at,created_by) VALUES('use-decision','project-alpha',2,'process','Configuration read','Used repeat-discovery on next with matching inputs.',$1,'fixture')",[when])?;
        Ok(())
    }).unwrap();
    fixture
        .service
        .record_use(
            WorkflowUse {
                repository_id: "project-alpha".into(),
                reference: applied.reference.clone(),
                cause: "repeat-discovery".into(),
                outcome_id: "next".into(),
                note: "Used the original configuration after checking identical inputs.".into(),
                decision_id: "use-decision".into(),
                skipped_reason,
                step: None,
            },
            "fixture",
            now - 20_500,
        )
        .unwrap();
    request.record_id = Some(applied.record_id);
    let efficiency = request.record.efficiency.as_mut().unwrap();
    efficiency.follow_up_of = Some(applied.reference);
    efficiency.result = Some(OutcomeTiming {
        outcome_id: "next".into(),
        started_at_ms: now - 26_000,
        verified_at_ms: now - 20_000,
        quality: run_ref(AFTER),
    });
    request.record.experiment.result_evidence_refs = vec![
        usage_ref("project-alpha", now - 49_999, now),
        run_ref(AFTER),
    ];
    request.record.experiment.comparison = Some(Comparison { narrative: "The same focused workload took eight seconds before and six after with passing verification. API pricing is unavailable.".into(), input_change_reason: None });
    request.record.experiment.disposition = Disposition::Retained;
    let before = fixture
        .service
        .prepare(prepare(&request.record), now)
        .unwrap();
    let after = fixture
        .service
        .usage
        .review_window(
            &fixture.service.repository("project-alpha").unwrap(),
            request.record.workstream_id.as_deref(),
            now - 49_999,
            now,
            Instant::now() + QUERY_TIMEOUT,
        )
        .unwrap();
    assert_eq!(
        (before.usage.totals.total_tokens, after.totals.total_tokens),
        (Some(100), Some(60))
    );
    if after.coverage.has_gaps {
        request
            .record
            .experiment
            .baseline
            .missing_measurements
            .push("result_usage_partial_or_unavailable".into());
    }
    if after.time.summed_agent_active.unknown_intervals > 0 {
        request
            .record
            .experiment
            .baseline
            .missing_measurements
            .push("result_active_time_partial".into());
    }
    (fixture, request, now)
}

fn prepare(record: &ReviewRecord) -> Prepare {
    Prepare {
        repository_id: record.repository_id.clone(),
        workstream_id: record.workstream_id.clone(),
        window_start_ms: record.window_start_ms,
        window_end_ms: record.window_end_ms,
        offset: 0,
        limit: 10,
        before_decision_seq: None,
        outcome_cursor: None,
        outcome_limit: None,
    }
}

fn change_run(fixture: &Fixture, file: &str, field: &str, value: serde_json::Value) {
    let path = fixture.repository.join(".devcoordinator/test").join(file);
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    data["runs"][1][field] = value;
    std::fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
}

#[test]
fn review_skipped_method_cannot_claim_measured_improvement() {
    let (fixture, request, now) = comparison_fixture(
        None,
        Some("The agent could not establish matching configuration before working.".into()),
    );
    assert!(
        fixture
            .service
            .record(request, "fixture", now)
            .unwrap_err()
            .message
            .contains("review.use")
    );
}

#[test]
fn review_compares_verified_time_before_complete_task_prices_even_when_tokens_drop() {
    for (duration, prices, retain) in [
        (6000, Some((60, 90)), true),
        (9000, Some((90, 60)), false),
        (8000, None, false),
        (8000, Some((90, 60)), true),
        (8000, Some((60, 90)), false),
    ] {
        let (fixture, mut request, now) = measured_with_prices(prices);
        let sample = request
            .record
            .efficiency
            .as_mut()
            .unwrap()
            .result
            .as_mut()
            .unwrap();
        sample.started_at_ms = sample.verified_at_ms - duration;
        let start = timestamp(sample.started_at_ms).unwrap();
        fixture
            .database
            .call(move |connection| {
                connection.execute(
                    "UPDATE tasks SET created_at=$1 WHERE task_id='next'",
                    [&start],
                )?;
                Ok(())
            })
            .unwrap();
        let saved = fixture.service.record(request.clone(), "fixture", now);
        if !retain {
            assert!(saved.unwrap_err().message.contains("Retention needs"));
            request.record.experiment.disposition = Disposition::Reverted;
            assert!(
                fixture
                    .service
                    .record(request, "fixture", now)
                    .unwrap()
                    .completed
            );
            continue;
        }
        let report = fixture
            .service
            .performance_review(
                devcoordinator2_api::performance::Review {
                    repository_id: "project-alpha".into(),
                    reference: saved.unwrap().reference,
                    outcome_cursor: None,
                    outcome_limit: None,
                },
                now,
            )
            .unwrap();
        let compared = &report.comparisons[0];
        assert!(compared.verified_improvement);
        let evidence = compared.efficiency.as_ref().unwrap();
        assert_eq!(evidence.design_time_ms.after.exact, Some(duration));
        assert_eq!(
            evidence
                .api_cost_usd_micros
                .before
                .exact
                .zip(evidence.api_cost_usd_micros.after.exact),
            prices
        );
        assert_eq!(evidence.after_cost.uncached_input_tokens, Some(15));
        assert_eq!(evidence.after_cost.cached_input_tokens, Some(30));
        assert_eq!(evidence.after_cost.cache_write_tokens, Some(5));
        assert_eq!(evidence.after_cost.output_tokens, Some(10));
        assert_eq!(evidence.after_cost.reasoning_tokens, Some(7));
    }
}

#[test]
fn review_checks_plan_timestamps_and_matching_verification_for_non_delivery_work() {
    let (fixture, mut request, now) = applied_fixture();
    let done = timestamp(now - 52_000).unwrap();
    let first = timestamp(now - 59_000).unwrap();
    fixture.database.call(move |connection| {
        connection.execute("UPDATE tasks SET status='done',verification='Specification reviewed against all acceptance cases' WHERE task_id='spec'", [])?;
        connection.execute("INSERT INTO plan_events(repository_id,subject_kind,subject_id,event,to_value,actor,at)
            VALUES('project-alpha','task','spec','status','in_progress','fixture',$1),('project-alpha','task','spec','status','done','fixture',$2)",[first,done])?;
        Ok(())
    }).unwrap();
    let quality = EvidenceRef {
        kind: EvidenceKind::Outcome,
        reference: "spec".into(),
    };
    request.record.experiment.baseline.evidence_refs[1] = quality.clone();
    request
        .record
        .efficiency
        .as_mut()
        .unwrap()
        .baseline
        .as_mut()
        .unwrap()
        .quality = quality;
    assert!(
        fixture
            .service
            .record(request.clone(), "fixture", now)
            .is_err()
    );
    request
        .record
        .efficiency
        .as_mut()
        .unwrap()
        .baseline
        .as_mut()
        .unwrap()
        .started_at_ms = now - 59_000;
    assert!(
        fixture
            .service
            .record(request, "fixture", now)
            .unwrap()
            .completed
    );
}

#[test]
fn review_rejects_claimed_start_finish_or_outcome_without_matching_evidence() {
    let (fixture, request, now) = measured_fixture();
    for scenario in 0..4 {
        let mut changed = request.clone();
        let sample = changed
            .record
            .efficiency
            .as_mut()
            .unwrap()
            .result
            .as_mut()
            .unwrap();
        match scenario {
            0 => sample.started_at_ms += 1,
            1 => sample.verified_at_ms -= 1,
            2 => sample.outcome_id = "spec".into(),
            _ => {
                changed.record.experiment.result_evidence_refs[0] =
                    usage_ref("project-alpha", now - 24_000, now)
            }
        }
        assert!(
            fixture.service.record(changed, "fixture", now).is_err(),
            "{scenario}"
        );
    }
    assert!(fixture.service.record(request, "fixture", now).is_ok());
}

#[test]
fn review_result_follow_up_compares_real_windows_and_keeps_intentional_repeat_valid() {
    for disposition in [Disposition::Retained, Disposition::Reverted] {
        let (fixture, mut request, now) = measured_fixture();
        request.record.experiment.disposition = disposition;
        request.record.experiment.observations[0]
            .evidence_refs
            .push(request.record.experiment.result_evidence_refs[0].clone());
        let expected = request.record.clone();
        let result = fixture.service.record(request, "fixture", now).unwrap();
        assert!(result.completed);
        assert_eq!(result.revision, 2);
        assert_eq!(result.record, expected);
        let shown = fixture
            .service
            .performance_review(
                devcoordinator2_api::performance::Review {
                    repository_id: "project-alpha".into(),
                    reference: result.reference.clone(),
                    outcome_cursor: None,
                    outcome_limit: Some(1),
                },
                now,
            )
            .unwrap();
        assert_eq!(shown.comparisons.len(), 1);
        assert_eq!(shown.comparisons[0].metrics[0].reduction, Some(40.0));
        assert_eq!(
            shown.comparisons[0].metrics[0].reduction_percent,
            Some(40.0)
        );
        let efficiency = shown.comparisons[0].efficiency.as_ref().unwrap();
        assert_eq!(efficiency.design_time_ms.reduction, Some(2000.0));
        assert_eq!(efficiency.api_cost_usd_micros.reduction, None);
        assert_eq!(
            shown.comparisons[0].verified_improvement,
            expected.experiment.disposition == Disposition::Retained
        );
        assert!(
            shown
                .evidence
                .iter()
                .any(|item| item.source.kind == EvidenceKind::Decision && item.available)
        );
        change_run(&fixture, "history.json", "status", json!("failed"));
        let failed = fixture
            .service
            .performance_review(
                devcoordinator2_api::performance::Review {
                    repository_id: "project-alpha".into(),
                    reference: result.reference.clone(),
                    outcome_cursor: None,
                    outcome_limit: None,
                },
                now,
            )
            .unwrap();
        assert!(!failed.comparisons[0].verified_improvement);
        let zero = devcoordinator2_api::outcomes::OutcomeEffort::default();
        let changes = super::performance::metric_changes(&zero, &zero);
        assert_eq!(changes[0].reduction_percent, None);

        assert_eq!(
            fixture
                .service
                .receipt(Reference {
                    reference: result.reference.clone()
                })
                .unwrap(),
            result
        );
    }
}

#[test]
fn review_result_rejects_historical_future_failed_or_missing_quality_times() {
    for (field, value) in [
        ("finished_at", json!("1970-01-02T00:01:00Z")),
        ("finished_at", json!("2099-01-01T00:00:00Z")),
        ("finished_at", json!(null)),
        ("status", json!("failed")),
    ] {
        let (fixture, request, now) = measured_fixture();
        change_run(&fixture, "history.json", field, value);
        assert!(
            fixture.service.record(request, "fixture", now).is_err(),
            "{field}"
        );
    }
}

#[test]
fn review_result_rejects_wrong_repository_overlapping_future_or_noncanonical_usage_refs() {
    let (fixture, request, now) = measured_fixture();
    for reference in [
        format!("canonical-usage:other:{}:{now}", now - 40_000),
        format!("canonical-usage:project-alpha:{}:{now}", now - 50_000),
        format!("canonical-usage:project-alpha:{}:{}", now - 40_000, now + 1),
        format!("canonical-usage:project-alpha:0{}:{now}", now - 40_000),
        "canonical-usage:project-alpha:invalid:now".into(),
    ] {
        let mut changed = request.clone();
        changed.record.experiment.result_evidence_refs[0].reference = reference;
        assert!(fixture.service.record(changed, "fixture", now).is_err());
    }
    let mut changed = request;
    changed.record.experiment.baseline.evidence_refs[0] =
        changed.record.experiment.result_evidence_refs[0].clone();
    assert!(fixture.service.record(changed, "fixture", now).is_err());
}

#[test]
fn review_result_requires_comparison_measurements_and_quality_not_just_a_passing_run() {
    let (fixture, request, now) = measured_fixture();
    for mode in 0..3 {
        let mut changed = request.clone();
        match mode {
            0 => changed.record.experiment.comparison = None,
            1 => {
                changed.record.experiment.result_evidence_refs.remove(0);
            }
            2 => {
                changed.record.experiment.result_evidence_refs.pop();
            }
            _ => unreachable!(),
        }
        assert!(fixture.service.record(changed, "fixture", now).is_err());
    }
}

#[test]
fn review_result_checks_retained_workload_and_explains_changed_inputs_without_current_head() {
    let (fixture, mut request, now) = measured_fixture();
    change_run(
        &fixture,
        "evidence.json",
        "source_digest",
        json!("c".repeat(64)),
    );
    assert!(
        fixture
            .service
            .record(request.clone(), "fixture", now)
            .is_err()
    );
    request.record.experiment.comparison.as_mut().unwrap().input_change_reason = Some("The repository-local optimization changes the source while preserving the same workload and declared checks.".into());
    assert!(
        fixture
            .service
            .record(request.clone(), "fixture", now)
            .unwrap()
            .completed
    );
    change_run(&fixture, "history.json", "test", json!("unrelated-backup"));
    change_run(&fixture, "evidence.json", "test", json!("unrelated-backup"));
    assert!(fixture.service.record(request, "fixture", now).is_err());
}

#[test]
fn review_result_budget_is_shared_and_missing_measurements_can_only_be_inconclusive() {
    let (fixture, mut request, now) = measured_fixture();
    let prepared = fixture
        .service
        .prepare(prepare(&request.record), now)
        .unwrap();
    request
        .record
        .experiment
        .baseline
        .missing_measurements
        .extend([
            "result_usage_partial_or_unavailable".into(),
            "result_total_tokens_unavailable".into(),
            "result_usage_query_budget_exhausted".into(),
        ]);
    assert!(
        fixture
            .service
            .validate_review_evidence(&request.record, &prepared, now, Instant::now())
            .is_err()
    );
    request.record.experiment.disposition = Disposition::Inconclusive;
    fixture
        .service
        .validate_review_evidence(&request.record, &prepared, now, Instant::now())
        .unwrap();
}

#[test]
fn review_result_delivery_receipts_require_actual_timely_qualification() {
    use devcoordinator2_api::delivery::{Kind, Qualification, Receipt};
    for scenario in 0..4 {
        let (fixture, mut request, now) = measured_fixture();
        let observed = match scenario {
            1 => request.record.window_end_ms - 1,
            2 => now + 1,
            _ => now - 10_000,
        };
        let receipt = Receipt {
            receipt_id: "delivery-result".into(),
            release_id: "release-result".into(),
            repository_id: "project-alpha".into(),
            worktree_id: "w1111111111111111".into(),
            kind: Kind::Artifact,
            target: "linux-cli".into(),
            source_sha256: "a".repeat(64),
            config_sha256: "b".repeat(64),
            run_id: AFTER.into(),
            check: "focused".into(),
            artifact: "package".into(),
            artifact_sha256: "c".repeat(64),
            manifest_sha256: "d".repeat(64),
            run_metadata_sha256: "e".repeat(64),
            verification_sha256: Some("f".repeat(64)),
            qualification: if scenario == 3 {
                Qualification::PendingExternalEvidence
            } else {
                Qualification::Qualified
            },
            qualified: scenario != 3,
            verified_at_ms: Some(observed),
            checked_at_ms: now,
            delivered_at_ms: Some(observed),
            access: Some("https://example.test/download".into()),
            reason: None,
            completion_sha256: None,
            completion_claim: None,
            completion_capabilities: None,
            completion_incomplete: None,
        };
        let encoded = serde_json::to_string(&receipt).unwrap();
        fixture.database.call(move |connection| {
            connection.execute_batch("INSERT INTO releases(release_id,repository_id,seq,name,kind,status,created_at,created_by,updated_at) VALUES('release-result','project-alpha',1,'Result','preview','delivered','t','fixture','t');")?;
            connection.execute("INSERT INTO release_evidence VALUES('delivery-result','release-result','project-alpha',$1)", [encoded])?;
            Ok(())
        }).unwrap();
        if scenario == 0 {
            // Moving off the release after qualification preserves the historical association.
            let moved = timestamp(observed + 1).unwrap();
            fixture.database.call(move |c| {
                c.execute("INSERT INTO plan_events(repository_id,subject_kind,subject_id,event,from_value,actor,at) VALUES('project-alpha','task','next','release_move','release-result','fixture',$1)", [&moved])?;
                Ok(())
            }).unwrap();
            let mut sample = request
                .record
                .efficiency
                .as_ref()
                .unwrap()
                .result
                .clone()
                .unwrap();
            sample.verified_at_ms = observed;
            sample.quality = EvidenceRef {
                kind: EvidenceKind::Release,
                reference: "delivery-result".into(),
            };
            assert!(
                fixture
                    .service
                    .timed_input(&request.record, &sample)
                    .is_ok()
            );
            let moved = timestamp(observed + 2).unwrap();
            fixture.database.call(move |c| {
                c.execute("UPDATE tasks SET release_id='release-result' WHERE task_id='next'",[])?;
                c.execute("INSERT INTO plan_events(repository_id,subject_kind,subject_id,event,to_value,actor,at) VALUES('project-alpha','task','next','release_move','release-result','fixture',$1)", [&moved])?;
                Ok(())
            }).unwrap();
            // A later link cannot make a release valid during the gap between moves.
            sample.verified_at_ms += 1;
            assert!(
                fixture
                    .service
                    .timed_input(&request.record, &sample)
                    .is_err()
            );
        }
        request
            .record
            .experiment
            .result_evidence_refs
            .push(EvidenceRef {
                kind: EvidenceKind::Release,
                reference: "delivery-result".into(),
            });
        assert_eq!(
            fixture.service.record(request, "fixture", now).is_ok(),
            scenario == 0,
            "scenario {scenario}"
        );
    }
}

#[test]
fn review_result_legacy_receipt_needs_one_validated_append_not_history_rewriting() {
    let (fixture, mut request, now) = applied_fixture();
    let mut legacy = serde_json::to_value(&request.record).unwrap();
    legacy["version"] = json!(1);
    legacy["experiment"]["disposition"] = json!("retained");
    legacy.as_object_mut().unwrap().remove("efficiency");
    legacy["experiment"]
        .as_object_mut()
        .unwrap()
        .remove("comparison");
    let encoded = serde_json::to_string(&legacy).unwrap();
    let start = request.record.window_start_ms as i64;
    let end = request.record.window_end_ms as i64;
    fixture.database.call(move |connection| {
        connection.execute("INSERT INTO review_records(record_id,revision,repository_id,window_start_ms,window_end_ms,record_json,actor,recorded_at_ms) VALUES('legacy',1,'project-alpha',$1,$2,$3,'fixture',$4)", crate::database::params![start,end,encoded,now as i64])?;
        Ok(())
    }).unwrap();
    assert!(
        !fixture
            .service
            .receipt(Reference {
                reference: "legacy@1".into()
            })
            .unwrap()
            .completed
    );
    request.record_id = Some("legacy".into());
    request.expected_revision = 1;
    let appended = fixture.service.record(request, "fixture", now).unwrap();
    assert!(appended.completed);
    assert_eq!(appended.revision, 2);
    assert!(
        !fixture
            .service
            .receipt(Reference {
                reference: "legacy@1".into()
            })
            .unwrap()
            .completed
    );
}
