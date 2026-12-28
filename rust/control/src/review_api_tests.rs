use super::*;
use crate::access::{Caller, RouteAccessSection};
use crate::automation_test_support::{Fixture, FixtureClock, START, WEEK};
use crate::control_plane::ControlPlane;
use crate::daemon::OperationExecutor;
use crate::usage_api_fixture::{KEY, Peer, capability, response};
use devcoordinator2_api::work_context::{WorkAttribution, WorkContext, WorkSource};
use serde_json::{Value, json};
use std::sync::Arc;

fn input() -> Prepare {
    Prepare {
        repository_id: "project-alpha".into(),
        workstream_id: Some("spec".into()),
        window_start_ms: START,
        window_end_ms: START + WEEK,
        offset: 0,
        limit: 10,
        before_decision_seq: None,
        outcome_cursor: None,
        outcome_limit: None,
    }
}

fn caller() -> Caller {
    Caller {
        via_edge: false,
        pid: 1,
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        client_kind: devcoordinator2_api::ClientKind::Codex,
        model: None,
        effort: None,
        client_session: Some("fixture-thread".into()),
        identity: None,
        work: Some(WorkAttribution {
            source: WorkSource::Request,
            diagnostic: None,
            context: Some(WorkContext {
                version: 1,
                alarm: None,
                native_project_id: "fixture-project".into(),
                thread_id: "fixture-thread".into(),
                turn_id: Some("fixture-turn".into()),
                operation_id: Some("governed-op".into()),
                workstream_id: Some("spec".into()),
                outcome_id: Some("spec".into()),
                experiment_ref: Some("experiment@1".into()),
            }),
        }),
    }
}

fn service(fixture: &Fixture, source: crate::config::CodexUsageSource) -> ReviewService {
    let mut config = fixture.config.clone();
    config.codex_usage_sources = vec![source];
    ReviewService::new(
        fixture.database.clone(),
        UsageService::with_clock(
            config,
            fixture.database.clone(),
            crate::repository::Registry::new(fixture.database.clone()),
            Arc::new(FixtureClock),
        ),
    )
}

fn priced_response(params: &Value) -> Value {
    let mut value = response(params, START + WEEK, 135);
    value["report"]["cost"] = json!({
        "basis":"api_equivalent", "currency":"USD", "status":"complete", "processingTier":"standard",
        "estimatedUsdMicros":135, "inputUsdMicros":135, "cachedInputUsdMicros":0, "cacheWriteUsdMicros":0, "outputUsdMicros":0,
        "inputTokens":135, "uncachedInputTokens":135, "cachedInputTokens":0, "cacheWriteTokens":0, "outputTokens":0, "reasoningTokens":0,
        "providerTotalTokens":135, "pricedObservations":2, "unknownObservations":0, "rateCardRefs":["fixture-standard"]
    });
    value
}

#[test]
fn performance_cost_components_accept_scalar_null_and_measured_transport_values() {
    let cases = [
        (
            "unknown",
            json!({"measured":0,"exact":null,"unknown":2}),
            None,
            "unavailable",
            2,
        ),
        (
            "exact-zero",
            json!({"measured":0,"exact":0,"unknown":0}),
            Some(0),
            "complete",
            0,
        ),
        (
            "partial",
            json!({"measured":17,"exact":null,"unknown":1}),
            Some(17),
            "partial",
            1,
        ),
        ("scalar", json!(17), Some(17), "complete", 0),
        ("scalar-zero", json!(0), Some(0), "complete", 0),
        ("null", Value::Null, None, "unavailable", 2),
    ];
    let mut failures = Vec::new();
    for (name, component, expected, status, unknown) in cases {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let remainder = if component.is_object() {
            if expected.is_none() {
                component.clone()
            } else {
                json!({"measured":0,"exact":0,"unknown":0})
            }
        } else if expected.is_some() {
            json!(0)
        } else {
            Value::Null
        };
        let expected_remainder = expected.map(|_| 0);
        let wire_component = component.clone();
        let wire_remainder = remainder.clone();
        let peer = Peer::start(root, &root.join(name), move |params| {
            let mut value = priced_response(params);
            let cost = &mut value["report"]["cost"];
            cost["status"] = json!(status);
            cost["estimatedUsdMicros"] = json!(expected);
            cost["inputUsdMicros"] = wire_component.clone();
            for key in [
                "cachedInputUsdMicros",
                "cacheWriteUsdMicros",
                "outputUsdMicros",
            ] {
                cost[key] = wire_remainder.clone();
            }
            cost["unknownObservations"] = json!(unknown);
            cost["reasoningUsdMicros"] = if status == "complete" {
                json!({"measured":0,"exact":0,"unknown":0})
            } else {
                json!({"measured":0,"exact":null,"unknown":unknown})
            };
            cost["pricedObservations"] = json!(if expected.is_none() { 0 } else { 2 - unknown });
            cost["rateCardRefs"] = if expected.is_some() {
                json!(["fixture-standard"])
            } else {
                json!([])
            };
            let reasoning_component = if status == "complete" {
                json!({"measured":0,"exact":0,"unknown":0})
            } else {
                json!({"measured":0,"exact":null,"unknown":unknown})
            };
            let review_cost = json!({
                "status":status,"basis":"api_equivalent","currency":"USD","processing_tier":"standard",
                "estimated_usd_micros":expected,"input_usd_micros":wire_component,
                "cached_input_usd_micros":wire_remainder,"cache_write_usd_micros":wire_remainder,"output_usd_micros":wire_remainder,
                "reasoning_usd_micros":reasoning_component,
                "unknown_observations":unknown,"rate_card_refs":["fixture-standard"],"model_requests":2,
            });
            value["review"]["totals"]["cost"] = review_cost.clone();
            value["review"]["activities"][0]["cost"] = review_cost.clone();
            value["review"]["outcomes"]["totals"]["cost"] = review_cost.clone();
            let mut attributed_cost = review_cost.clone();
            let mut unattributed_cost = review_cost;
            attributed_cost["unknown_observations"] = json!(unknown.min(1));
            unattributed_cost["unknown_observations"] = json!(u64::from(expected.is_none()));
            unattributed_cost["status"] = json!(if expected.is_some() {
                "complete"
            } else {
                "unavailable"
            });
            unattributed_cost["estimated_usd_micros"] = json!(expected.map(|_| 0));
            if expected.is_some() {
                unattributed_cost["reasoning_usd_micros"] =
                    json!({"measured":0,"exact":0,"unknown":0});
            }
            for field in [
                "input_usd_micros",
                "cached_input_usd_micros",
                "cache_write_usd_micros",
                "output_usd_micros",
            ] {
                if expected.is_none() && attributed_cost[field].is_object() {
                    attributed_cost[field]["unknown"] = json!(1);
                }
                unattributed_cost[field] = if expected.is_none() {
                    attributed_cost[field].clone()
                } else if wire_component.is_object() {
                    json!({"measured":0,"exact":0,"unknown":0})
                } else {
                    json!(0)
                };
            }
            value["review"]["outcomes"]["attributed"]["cost"] = attributed_cost.clone();
            value["review"]["outcomes"]["unattributed"]["cost"] = unattributed_cost;
            for row in value["review"]["outcomes"]["rows"].as_array_mut().unwrap() {
                row["effort"]["cost"] = attributed_cost.clone();
            }
            value
        });
        let authorized = caller();
        crate::usage_context::ingest(
            &fixture.database,
            authorized.uid,
            "project-alpha",
            authorized.work.as_ref().unwrap(),
            START + 1,
        )
        .unwrap();
        fixture.service = service(&fixture, peer.source.clone());
        let params = || devcoordinator2_api::performance::Overview {
            repository_id: "project-alpha".into(),
            window_start_ms: START,
            window_end_ms: START + WEEK,
            outcome_cursor: None,
            outcome_limit: Some(5),
            totals_only: false,
            wait_for_refresh: true,
        };
        let _ = fixture
            .service
            .performance_overview(params(), START + WEEK)
            .unwrap();
        assert!(
            fixture
                .service
                .usage
                .wait_for_collector_refresh(Instant::now() + std::time::Duration::from_secs(3))
        );
        let result = fixture
            .service
            .performance_overview(params(), START + WEEK)
            .unwrap();
        if result.coverage.available_collectors != 1 {
            failures.push(format!(
                "{name}: source rejected with {:?}",
                result.coverage.unavailable_reasons
            ));
            continue;
        }
        assert_eq!(result.total_tokens.measured, 135, "{name}");
        assert_eq!(result.cost.input_usd_micros, expected, "{name}");
        assert_eq!(
            result.cost.cached_input_usd_micros, expected_remainder,
            "{name}"
        );
        assert_eq!(result.cost.status, status, "{name}");
        assert_eq!(result.cost.unknown_observations, Some(unknown), "{name}");
        let usage = result.usage.unwrap();
        assert_eq!(usage.activities.len(), 1, "{name}");
        let activity = &usage.activities[0].cost;
        assert_eq!(activity.input_usd_micros, expected, "{name}");
        assert_eq!(
            activity.cached_input_usd_micros, expected_remainder,
            "{name}"
        );
        assert_eq!(activity.unknown_observations, Some(unknown), "{name}");
        assert_eq!(usage.outcomes.rows.len(), 1, "{name}");
        assert_eq!(
            usage.outcomes.totals.cost.unknown_observations,
            Some(unknown),
            "{name}"
        );
        for cost in [
            &usage.outcomes.attributed.cost,
            &usage.outcomes.rows[0].effort.cost,
        ] {
            assert_eq!(cost.input_usd_micros, expected, "{name}");
            assert_eq!(cost.cached_input_usd_micros, expected_remainder, "{name}");
            assert_eq!(cost.status, status, "{name}");
            assert_eq!(cost.unknown_observations, Some(unknown.min(1)), "{name}");
        }
        let cost = &usage.outcomes.unattributed.cost;
        assert_eq!(cost.input_usd_micros, expected.map(|_| 0), "{name}");
        assert_eq!(cost.cached_input_usd_micros, expected_remainder, "{name}");
        assert_eq!(
            cost.unknown_observations,
            Some(u64::from(expected.is_none())),
            "{name}"
        );
        let requests = peer.requests.lock().unwrap();
        let summary = requests
            .iter()
            .find(|request| request["method"] == "localUsage/summary")
            .unwrap();
        assert_eq!(summary["params"]["includeReview"], true);
        assert_eq!(summary["params"]["fromAt"], START);
        assert_eq!(summary["params"]["toAt"], START + WEEK);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn performance_headlines_preserve_exact_components_and_nullable_deferred_counts() {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let peer = Peer::with_capability(root, &root.join("headlines"), Some(cap), |params| {
        if params["includeReview"] == false {
            let mut value = crate::usage_api_fixture::headline_response(params, START + WEEK);
            value["snapshot"]["freshness"] = json!("stale");
            value["snapshot"]["pendingEntries"] = json!(97);
            value
        } else {
            let mut value = response(params, START + WEEK, 135);
            value["snapshot"]["journalWatermark"] = json!(11);
            value
        }
    });
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let authorized = Caller {
        work: None,
        ..caller()
    };
    let mut period = Value::Null;
    for start in [START, 0] {
        let result = plane
            .execute(
                "performance.overview",
                json!({
                    "repository_id":"project-alpha","window_start_ms":start,
                    "window_end_ms":START + WEEK,"totals_only":true,
                }),
                &authorized,
            )
            .unwrap();
        assert_eq!(result["total_tokens"]["measured"], 120);
        assert_eq!(result["total_tokens"]["exact"], 120);
        assert_eq!(result["totals"]["input_tokens"], 100);
        assert_eq!(result["totals"]["cached_input_tokens"], 80);
        assert_eq!(result["totals"]["output_tokens"], 20);
        assert_eq!(result["totals"]["reasoning_tokens"], 5);
        for count in ["model_requests", "tool_calls", "operations"] {
            assert!(result["totals"].get(count).is_some_and(Value::is_null));
        }
        assert_eq!(result["cost"]["status"], "unavailable");
        for amount in [
            "estimated_usd_micros",
            "input_usd_micros",
            "cached_input_usd_micros",
            "cache_write_usd_micros",
            "output_usd_micros",
        ] {
            assert!(result["cost"][amount].is_null());
        }
        assert_eq!(result["cost"]["input_tokens"], 100);
        assert_eq!(result["cost"]["uncached_input_tokens"], Value::Null);
        assert_eq!(result["cost"]["cache_write_tokens"], Value::Null);
        assert_eq!(
            result["coverage"]["state"], "complete",
            "deferred counts/cost and an optional unknown cache-write component must not erase a known provider total"
        );
        assert_eq!(result["coverage"]["sources"][0]["format_version"], 3);
        assert_eq!(result["coverage"]["sources"][0]["generation"], 7);
        assert_eq!(result["coverage"]["sources"][0]["watermark"], 42);
        assert_eq!(result["coverage"]["sources"][0]["journal_watermark"], 42);
        assert_eq!(result["coverage"]["sources"][0]["pending_entries"], 97);
        assert!(
            result["coverage"]["sources"][0]["source_watermark"]
                .as_str()
                .unwrap()
                .starts_with("usage-v2:headline:")
        );
        assert_eq!(
            result["coverage"]["snapshot"]["updated_at_ms"],
            START + WEEK
        );
        assert_eq!(result["coverage"]["loading"], Value::Null);
        assert_eq!(
            result["usage"],
            Value::Null,
            "no empty rich graphs are manufactured from a headline"
        );
        if start == START {
            period = result;
        }
    }
    let params = json!({"repository_id":"project-alpha","window_start_ms":START,"window_end_ms":START + WEEK});
    let rich = plane
        .execute("performance.overview", params, &authorized)
        .unwrap();
    assert_eq!(rich["total_tokens"]["measured"], 135);
    assert_eq!(rich["totals"]["model_requests"], 2);
    assert_eq!(rich["totals"]["tool_calls"], 0);
    assert_eq!(rich["totals"]["operations"], 2);
    assert!(rich["usage"].is_object());
    let again = plane.execute("performance.overview", json!({"repository_id":"project-alpha","window_start_ms":START,"window_end_ms":START + WEEK,"totals_only":true}), &authorized).unwrap();
    assert_eq!(
        again, period,
        "rich and headline cache entries never replace each other"
    );
    let summaries = peer
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "localUsage/summary")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries[0]["params"]["includeReview"], false);
    assert_eq!(summaries[1]["params"]["includeReview"], false);
    assert_eq!(summaries[2]["params"]["includeReview"], true);
    for (request, start) in summaries.iter().zip([START, 0, START]) {
        assert_eq!(request["params"]["repositoryKey"], KEY);
        assert_eq!(request["params"]["fromAt"], start);
        assert_eq!(request["params"]["toAt"], START + WEEK);
    }
    let schema = (devcoordinator2_api::operation("performance.overview")
        .unwrap()
        .output_schema)();
    for count in ["model_requests", "tool_calls", "operations"] {
        assert!(
            schema["$defs"]["UsageTotals"]["properties"][count]["type"]
                .as_array()
                .is_some_and(|types| types.contains(&json!("null")))
        );
    }
}

#[test]
fn mixed_headline_and_rich_sources_keep_deferred_counts_unknown() {
    for headlined in [false, true] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let modern = root.join("modern");
        let compatible = root.join("compatible");
        std::fs::create_dir(&modern).unwrap();
        std::fs::create_dir(&compatible).unwrap();
        let mut cap = capability();
        cap["supportsTokenHeadlines"] = json!(headlined);
        let modern = Peer::with_capability(&modern, &modern.join("home"), Some(cap), |params| {
            if params["includeReview"] == false {
                crate::usage_api_fixture::headline_response(params, START + WEEK)
            } else {
                response(params, START + WEEK, 135)
            }
        });
        let compatible = Peer::start(&compatible, &compatible.join("home"), |params| {
            assert_eq!(params["includeReview"], true);
            response(params, START + WEEK, 135)
        });
        fixture.config.codex_usage_sources = vec![modern.source.clone(), compatible.source.clone()];
        let plane = ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap();
        let result = plane.execute("performance.overview", json!({"repository_id":"project-alpha", "window_start_ms":START,"window_end_ms":START + WEEK,"totals_only":true}), &Caller { work: None, ..caller() }).unwrap();
        assert_eq!(result["coverage"]["available_collectors"], 2);
        assert_eq!(
            result["total_tokens"]["measured"],
            if headlined { 255 } else { 270 }
        );
        assert_eq!(
            result["coverage"]["state"], "partial",
            "the rich source's existing partial token coverage is preserved independently of deferred counts"
        );
        if headlined {
            for count in ["operations", "model_requests", "tool_calls"] {
                assert!(
                    result["totals"][count].is_null(),
                    "{count} cannot present a measured subset as the full aggregate"
                );
            }
        } else {
            assert_eq!(result["totals"]["operations"], 4);
            assert_eq!(result["totals"]["model_requests"], 4);
            assert_eq!(result["totals"]["tool_calls"], 0);
        }
        assert_eq!(result["cost"]["estimated_usd_micros"], Value::Null);
    }
}

#[test]
fn signed_components_survive_headline_and_rich_transport_without_changing_totals_or_prices() {
    for totals_only in [true, false] {
        for (source_count, output) in [(1, -3), (2, -3), (2, i64::MAX)] {
            let mut fixture = Fixture::new();
            let root = fixture._temporary.path();
            let mut peers = Vec::new();
            for index in 0..source_count {
                let path = root.join(format!("signed-{index}"));
                std::fs::create_dir(&path).unwrap();
                let mut cap = capability();
                cap["supportsTokenHeadlines"] = json!(true);
                peers.push(Peer::with_capability(
                    &path,
                    &path.join("home"),
                    Some(cap),
                    move |params| {
                        let mut value = if params["includeReview"] == false {
                            crate::usage_api_fixture::headline_response(params, START + WEEK)
                        } else {
                            priced_response(params)
                        };
                        value["report"]["providerTokens"] = json!([
                        ("total_tokens",135), ("input_tokens",-4),
                        ("input_tokens_details.cached_tokens",-2),
                            ("output_tokens",output), ("output_tokens_details.reasoning_tokens",-1),
                        ("cache_write_input_tokens",7),
                    ].map(|(category, quantity)| json!({
                        "category":category,"repositoryBucket":params["repositoryKey"],
                        "measurementProvenance":"provider_reported","measuredTokens":quantity,
                        "exactTokens":quantity,"unknownObservations":0,"observationCount":1,
                    })));
                        if params["includeReview"] != false {
                            for (field, quantity) in [
                                ("inputTokens", -4),
                                ("cachedInputTokens", -2),
                                ("uncachedInputTokens", -9),
                                ("outputTokens", output),
                                ("reasoningTokens", -1),
                                ("cacheWriteTokens", 7),
                            ] {
                                value["report"]["cost"][field] = json!(quantity);
                            }
                        }
                        value
                    },
                ));
            }
            fixture.config.codex_usage_sources =
                peers.iter().map(|peer| peer.source.clone()).collect();
            let plane = ControlPlane::with_adapters(
                fixture.config.clone(),
                fixture.database.clone(),
                Arc::new(|_: &RouteAccessSection| Ok(())),
                Arc::new(FixtureClock),
            )
            .unwrap();
            let result = plane
                .execute(
                    "performance.overview",
                    json!({
                        "repository_id":"project-alpha","window_start_ms":START,
                        "window_end_ms":START+WEEK,"totals_only":totals_only,
                    }),
                    &Caller {
                        work: None,
                        ..caller()
                    },
                )
                .unwrap();
            assert_eq!(result["total_tokens"]["measured"], source_count * 135);
            for (field, quantity) in [
                ("input_tokens", -4),
                ("cached_input_tokens", -2),
                ("output_tokens", output),
                ("reasoning_tokens", -1),
            ] {
                let expected = quantity
                    .checked_mul(source_count)
                    .map_or(Value::Null, |v| json!(v));
                assert_eq!(result["totals"][field], expected);
                assert_eq!(result["cost"][field], expected);
            }
            assert_eq!(result["cost"]["uncached_input_tokens"], -9 * source_count);
            assert_eq!(result["cost"]["cache_write_tokens"], 7 * source_count);
            assert_eq!(
                result["cost"]["estimated_usd_micros"],
                if totals_only {
                    Value::Null
                } else {
                    json!(135 * source_count)
                }
            );
            assert_eq!(
                result["coverage"]["sources"][0]["updated_at_ms"],
                START + WEEK
            );
            if output == i64::MAX {
                assert_eq!(result["coverage"]["events"]["token_quantity_overflow"], 1);
                if !totals_only {
                    assert_eq!(
                        result["cost"]["unavailable_reasons"]["quantity_overflow"],
                        1
                    );
                }
            }
            for peer in &peers {
                let requests = peer.requests.lock().unwrap();
                let request = requests
                    .iter()
                    .find(|request| request["method"] == "localUsage/summary")
                    .unwrap();
                assert_eq!(request["params"]["fromAt"], START);
                assert_eq!(request["params"]["toAt"], START + WEEK);
                assert_eq!(request["params"]["repositoryKey"], KEY);
                assert_eq!(request["params"]["includeReview"], !totals_only);
            }
        }
    }
    let schema = (devcoordinator2_api::operation("performance.overview")
        .unwrap()
        .output_schema)();
    for (definition, fields) in [
        (
            "UsageTotals",
            &[
                "input_tokens",
                "cached_input_tokens",
                "output_tokens",
                "reasoning_tokens",
            ][..],
        ),
        (
            "UsageCost",
            &[
                "input_tokens",
                "cached_input_tokens",
                "uncached_input_tokens",
                "output_tokens",
                "reasoning_tokens",
            ][..],
        ),
    ] {
        for field in fields {
            let property = &schema["$defs"][definition]["properties"][*field];
            assert_eq!(property["format"], "int64");
            assert!(
                property.get("minimum").is_none(),
                "{definition}.{field} accepts signed corrections"
            );
            assert!(
                property["type"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("null"))
            );
        }
    }
    assert_eq!(
        schema["$defs"]["UsageTotals"]["properties"]["total_tokens"]["minimum"],
        0
    );
    assert_eq!(
        schema["$defs"]["UsageCost"]["properties"]["cache_write_tokens"]["minimum"],
        0
    );
}

#[test]
fn rich_execution_unions_preserve_source_measurements_without_summing_sources() {
    // The source supplies scalar unions, not interval positions. A second
    // positive union can overlap the first; a known empty union adds nothing.
    for (sources, expected_wall, expected_elapsed, expected_exact, expected_unknown) in [
        (vec![(1000, 0, 800, Some(800), 0)], 1000, 800, Some(800), 0),
        (vec![(0, 0, 0, Some(0), 0)], 0, 0, Some(0), 0),
        (vec![(0, 3, 0, None, 3)], 0, 0, None, 3),
        (vec![(1000, 2, 800, None, 2)], 1000, 800, None, 2),
        (
            vec![(1000, 0, 800, Some(800), 0), (1500, 0, 1200, Some(1200), 0)],
            1500,
            1200,
            None,
            1,
        ),
        (
            vec![(1000, 0, 800, Some(800), 0), (0, 0, 0, Some(0), 0)],
            1000,
            800,
            Some(800),
            0,
        ),
        (
            vec![(0, 0, 0, Some(0), 0), (1000, 0, 800, Some(800), 0)],
            1000,
            800,
            Some(800),
            0,
        ),
        (
            vec![(0, 0, 0, Some(0), 0), (0, 0, 0, Some(0), 0)],
            0,
            0,
            Some(0),
            0,
        ),
        (
            vec![(1000, 0, 800, Some(800), 0), (0, 2, 0, None, 2)],
            1000,
            800,
            None,
            2,
        ),
    ] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let mut peers = Vec::new();
        for (index, (wall, unknown_wall, elapsed, exact, unknown_elapsed)) in
            sources.iter().copied().enumerate()
        {
            let path = root.join(format!("union-{index}"));
            std::fs::create_dir(&path).unwrap();
            peers.push(Peer::start(&path, &path.join("home"), move |params| {
                let mut value = response(params, START + WEEK, 135);
                value["review"]["time"]["execution_wall"] =
                    json!({"measured_ms":wall,"unknown_intervals":unknown_wall});
                value["review"]["time"]["request_to_delivery"] =
                    json!({"measured_ms":wall + 5,"unknown_intervals":unknown_wall});
                value["review"]["time"]["phases"] =
                    json!([{"phase":"testing","measured_ms":wall,"unknown_intervals":unknown_wall}]);
                value["review"]["time"]["summed_agent_active"] =
                    json!({"measured_ms":wall * 2,"unknown_intervals":unknown_wall});
                value["review"]["outcomes"]["totals"]["elapsedExecutionMs"] =
                    json!({"measured":elapsed,"exact":exact,"unknown":unknown_elapsed});
                value["review"]["outcomes"]["unattributed"]["elapsedExecutionMs"] =
                    json!({"measured":elapsed,"exact":exact,"unknown":unknown_elapsed});
                value["report"]["measuredExecutionIntervalSumMs"] = json!(9_000);
                value["report"]["timingByActivity"] = json!([
                    {"phase":"implementation","activity":"coding","timing":{
                        "activeMs":{"measured":wall*2,"exact":(unknown_wall == 0).then_some(wall*2),"unknown":unknown_wall},
                        "elapsedMs":{"measured":elapsed,"exact":exact,"unknown":unknown_elapsed},
                        "waitMs":{"measured":elapsed/10,"exact":exact.map(|ms| ms/10),"unknown":unknown_elapsed},
                        "unknownReasons":{}
                    }},
                    {"phase":"testing","activity":"integration_testing","timing":{
                        "activeMs":{"measured":0,"exact":null,"unknown":0},
                        "elapsedMs":{"measured":0,"exact":null,"unknown":0},
                        "waitMs":{"measured":21,"exact":null,"unknown":1},
                        "unknownReasons":{"wait:missing_end":1}
                    }}
                ]);
                value["report"]["operationsByActivity"] = json!([
                    {"phase":"implementation","activity":"coding","provenance":"declared",
                        "count":1,"retryOperations":1,"reworkOperations":0,"measuredIntervalSumMs":9_000},
                    {"phase":"implementation","activity":"coding","provenance":"inferred",
                        "count":1,"retryOperations":0,"reworkOperations":1,"measuredIntervalSumMs":9_000}
                ]);
                value["review"]["activities"][0]["operations"] = json!(2);
                value
            }));
        }
        fixture.config.codex_usage_sources = peers.iter().map(|peer| peer.source.clone()).collect();
        let plane = ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap();
        let prepared: Prepared = serde_json::from_value(
            plane
                .execute(
                    "review.prepare",
                    serde_json::to_value(input()).unwrap(),
                    &Caller {
                        work: None,
                        ..caller()
                    },
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            prepared.usage.time.execution_wall.measured_ms,
            expected_wall
        );
        assert_eq!(
            prepared.usage.time.execution_wall.unknown_intervals,
            expected_unknown
        );
        assert_eq!(
            prepared.usage.time.request_to_delivery.measured_ms,
            expected_wall + 5
        );
        assert_eq!(
            prepared.usage.time.request_to_delivery.unknown_intervals,
            sources
                .iter()
                .map(|s| s.1)
                .sum::<u64>()
                .max(u64::from(sources.len() > 1))
        );
        assert_eq!(prepared.usage.time.phases.len(), 1);
        assert_eq!(prepared.usage.time.phases[0].phase, "testing");
        assert_eq!(prepared.usage.time.phases[0].measured_ms, expected_wall);
        assert_eq!(
            prepared.usage.time.phases[0].unknown_intervals,
            expected_unknown
        );
        assert_eq!(
            prepared.usage.time.summed_agent_active.measured_ms,
            sources.iter().map(|source| source.0 * 2).sum::<u64>()
        );
        assert_eq!(
            prepared.usage.time.summed_agent_active.unknown_intervals,
            sources.iter().map(|source| source.1).sum::<u64>()
        );
        assert_eq!(
            prepared.usage.outcomes.totals.active_agent_ms.measured, 0,
            "repository active time is not allocated into an outcome/workstream aggregate"
        );
        let measured = &prepared.usage.outcomes.totals.elapsed_execution_ms;
        assert_eq!(measured.measured, expected_elapsed);
        assert_eq!(measured.exact, expected_exact);
        assert_eq!(measured.unknown, expected_unknown);
        assert_eq!(prepared.usage.activities.len(), 2);
        let coding = &prepared.usage.activities[0];
        let collectors = sources.len() as u64;
        assert_eq!(coding.activity, "coding");
        assert_eq!(coding.operations, Some(2 * collectors));
        assert_eq!(coding.retry_operations, Some(collectors));
        assert_eq!(coding.rework_operations, Some(collectors));
        let timing = coding.timing.as_ref().unwrap();
        assert_eq!(timing.elapsed_execution_ms, *measured);
        assert_eq!(
            timing.active_agent_ms.measured,
            sources.iter().map(|s| s.0 * 2).sum::<u64>()
        );
        assert_eq!(
            timing.active_agent_ms.exact,
            sources
                .iter()
                .all(|s| s.1 == 0)
                .then_some(timing.active_agent_ms.measured)
        );
        assert_eq!(timing.recorded_wait_ms.measured, expected_elapsed / 10);
        assert_eq!(
            timing.recorded_wait_ms.exact,
            expected_exact.map(|ms| ms / 10)
        );
        assert_eq!(timing.recorded_wait_ms.unknown, expected_unknown);
        let wait_only = &prepared.usage.activities[1];
        assert_eq!(wait_only.total_tokens, 0);
        assert_eq!(wait_only.activity, "integration_testing");
        assert_eq!(wait_only.operations, None);
        assert_eq!(wait_only.retry_operations, None);
        assert_eq!(wait_only.rework_operations, None);
        let timing = wait_only.timing.as_ref().unwrap();
        assert_eq!(timing.active_agent_ms.exact, None);
        assert_eq!(timing.elapsed_execution_ms.exact, None);
        assert_eq!(timing.recorded_wait_ms.measured, 21);
        assert_eq!(timing.recorded_wait_ms.unknown, collectors);
        assert_eq!(timing.recorded_wait_ms.exact, None);
        assert_eq!(timing.unknown_reasons["wait:missing_end"], collectors);
        assert!(
            prepared
                .usage
                .coverage
                .sources
                .iter()
                .all(|source| source.measured_execution_interval_sum_ms == Some(9_000)),
            "diagnostic operation sums remain separate from wall unions"
        );
        let performance = plane.execute("performance.overview", json!({
            "repository_id":"project-alpha","window_start_ms":START,"window_end_ms":START + WEEK
        }), &Caller { work: None, ..caller() }).unwrap();
        assert_eq!(
            performance["usage"]["activities"],
            serde_json::to_value(&prepared.usage.activities).unwrap()
        );
        assert_eq!(
            performance["usage"]["time"]["execution_wall"]["measured_ms"],
            expected_wall
        );
        assert_eq!(
            performance["usage"]["outcomes"]["totals"]["elapsedExecutionMs"]["measured"],
            expected_elapsed
        );
        assert_eq!(
            performance["usage"]["outcomes"]["totals"]["elapsedExecutionMs"]["exact"],
            json!(expected_exact)
        );
        assert_eq!(
            performance["usage"]["outcomes"]["totals"]["elapsedExecutionMs"]["unknown"],
            expected_unknown
        );
    }
}

#[test]
fn rich_cost_reasons_and_observation_units_survive_real_transport() {
    for source_count in [1, 2] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let mut peers = Vec::new();
        for index in 0..source_count {
            let path = root.join(format!("cost-{index}"));
            std::fs::create_dir(&path).unwrap();
            peers.push(Peer::start(&path, &path.join("home"), |params| {
                let mut value = response(params, START + WEEK, 135);
                value["report"]["cost"] = json!({
                    "basis":"api_equivalent","currency":"USD","status":"unavailable","processingTier":"standard",
                    "estimatedUsdMicros":null,"inputUsdMicros":null,"cachedInputUsdMicros":null,"cacheWriteUsdMicros":null,"outputUsdMicros":null,
                    "inputTokens":135,"uncachedInputTokens":135,"cachedInputTokens":0,"cacheWriteTokens":0,"outputTokens":0,"reasoningTokens":0,"providerTotalTokens":135,
                    "pricedObservations":0,"unknownObservations":3,"unknownRequests":3,
                    "rateCardRefs":[],"unavailableReasons":{"rate_card_missing":3}
                }); value
            }));
        }
        fixture.config.codex_usage_sources = peers.iter().map(|peer| peer.source.clone()).collect();
        let plane = ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap();
        let prepared = plane
            .execute(
                "review.prepare",
                serde_json::to_value(input()).unwrap(),
                &Caller {
                    work: None,
                    ..caller()
                },
            )
            .unwrap();
        let cost = &prepared["usage"]["totals"]["cost"];
        assert_eq!(cost["status"], "unavailable");
        assert_eq!(cost["estimated_usd_micros"], Value::Null);
        assert_eq!(
            cost["unavailable_reasons"]["rate_card_missing"],
            source_count * 3
        );
        assert_eq!(
            cost["model_requests"],
            source_count * 2,
            "only the exact repository report count establishes unique model requests"
        );
        assert_eq!(cost["priced_requests"], Value::Null);
        assert_eq!(
            cost["unknown_requests"],
            Value::Null,
            "pricing observations are not unique requests"
        );
        assert_eq!(cost["priced_observations"], 0);
        assert_eq!(cost["unknown_observations"], source_count * 3);
        let schema = (devcoordinator2_api::operation("review.prepare")
            .unwrap()
            .output_schema)();
        for counter in [
            "model_requests",
            "priced_requests",
            "unknown_requests",
            "priced_observations",
            "unknown_observations",
        ] {
            assert!(
                schema["$defs"]["UsageCost"]["properties"][counter]["type"]
                    .as_array()
                    .is_some_and(|types| types.contains(&json!("null"))),
                "{counter} must represent unavailable counts in the public schema"
            );
        }
        assert_eq!(
            prepared["usage"]["outcomes"]["totals"]["cost"]["model_requests"],
            Value::Null,
            "repository request counts cannot allocate an outcome/workstream cost denominator"
        );
    }
}

#[test]
fn rich_scoped_cost_preserves_measured_request_counts_and_known_zero_estimate() {
    use devcoordinator2_api::results::UsageCost;
    let mut fixture = Fixture::new();
    let authorized = caller();
    crate::usage_context::ingest(
        &fixture.database,
        authorized.uid,
        "project-alpha",
        authorized.work.as_ref().unwrap(),
        START + 1,
    )
    .unwrap();
    let root = fixture._temporary.path();
    let peer = Peer::start(root, &root.join("known-cost"), |params| {
        let mut value = response(params, START + WEEK, 135);
        assert_eq!(
            value["review"]["outcomes"]["rows"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        value["review"]["outcomes"]["rows"][0]["effort"]["cost"] =
            serde_json::to_value(UsageCost {
                status: "complete".into(),
                basis: "api_equivalent".into(),
                currency: "USD".into(),
                processing_tier: "standard".into(),
                estimated_usd_micros: Some(0),
                input_usd_micros: Some(0),
                cached_input_usd_micros: Some(0),
                cache_write_usd_micros: Some(0),
                output_usd_micros: Some(0),
                input_tokens: Some(120),
                uncached_input_tokens: Some(120),
                cached_input_tokens: Some(0),
                cache_write_tokens: Some(0),
                output_tokens: Some(0),
                model_requests: Some(1),
                priced_requests: Some(1),
                unknown_requests: Some(0),
                priced_observations: Some(3),
                unknown_observations: Some(0),
                rate_card_ref: Some("fixture-free-rate".into()),
                rate_card_refs: vec!["fixture-free-rate".into()],
                ..Default::default()
            })
            .unwrap();
        value
    });
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let result = plane
        .execute(
            "review.prepare",
            serde_json::to_value(input()).unwrap(),
            &Caller {
                work: None,
                ..authorized
            },
        )
        .unwrap();
    let cost = &result["usage"]["outcomes"]["rows"][0]["effort"]["cost"];
    assert_eq!(cost["model_requests"], 1);
    assert_eq!(cost["priced_requests"], 1);
    assert_eq!(cost["unknown_requests"], 0);
    assert_eq!(
        cost["priced_observations"], 3,
        "unique requests and pricing observations retain their separate units"
    );
    assert_eq!(cost["unknown_observations"], 0);
    assert_eq!(
        cost["estimated_usd_micros"], 0,
        "a measured zero estimate must not become unavailable"
    );
    assert_eq!(
        result["usage"]["totals"]["cost"]["estimated_usd_micros"],
        Value::Null
    );
}

#[test]
fn rich_cost_reason_labels_and_count_map_remain_bounded_and_private() {
    for reasons in [
        json!({"/private/source/secret":1}),
        json!({"private\nsource":1}),
        Value::Object(
            (0..65)
                .map(|index| (format!("reason_{index}"), json!(1)))
                .collect(),
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::start(
            directory.path(),
            &directory.path().join("home"),
            move |params| {
                let mut value = priced_response(params);
                value["report"]["cost"]["unavailableReasons"] = reasons.clone();
                value
            },
        );
        let fixture = Fixture::new();
        let prepared = service(&fixture, peer.source.clone())
            .prepare(input(), START + WEEK)
            .unwrap();
        assert_eq!(prepared.usage.totals.total_tokens, None);
        assert_eq!(
            prepared.usage.coverage.unavailable_reasons["api_contract_unsupported"],
            1
        );
        let wire = serde_json::to_string(&prepared).unwrap();
        assert!(!wire.contains("/private/source/secret"));
    }
}

fn activity_response(params: &Value, count: usize) -> Value {
    use devcoordinator2_api::outcomes::OutcomeMeasurement;
    use devcoordinator2_api::results::{UsageActivity, UsageCost};

    let total = count as u64 * 20;
    let mut value = response(params, START + WEEK, total);
    let phases = [
        "planning",
        "implementation",
        "testing",
        "deployment",
        "reporting",
    ];
    let activities = [
        "coding",
        "research",
        "requirements",
        "repository_analysis",
        "unit_testing",
        "integration_testing",
        "build_validation",
        "documentation_authoring",
    ];
    let rows = (0..count).map(|index| {
        let activity = if count == 40 { activities[index % activities.len()].to_owned() } else { format!("activity_{index:03}") };
        json!({"phase":phases[index / activities.len() % phases.len()], "activity":activity, "attributionProvenance":"declared", "measuredTokens":20, "exactTokens":null, "unknownObservations":0})
    }).collect::<Vec<_>>();
    let mut review: ReviewUsage = serde_json::from_value(value["review"].clone()).unwrap();
    review.activities = rows
        .iter()
        .map(|row| UsageActivity {
            phase: row["phase"].as_str().unwrap().into(),
            activity: row["activity"].as_str().unwrap().into(),
            total_tokens: 20,
            share: None,
            operations: None,
            retry_operations: None,
            rework_operations: None,
            timing: None,
            provenance: [("declared".into(), 20)].into(),
            cost: UsageCost::default(),
        })
        .collect();
    if count == 40 {
        review.activities[0].operations = Some(2);
        review.activities[0].cost = UsageCost {
            basis: "api_equivalent".into(),
            currency: "USD".into(),
            processing_tier: "standard".into(),
            status: "unavailable".into(),
            input_tokens: Some(17),
            cached_input_tokens: Some(8),
            cache_write_tokens: Some(2),
            uncached_input_tokens: Some(7),
            output_tokens: Some(3),
            reasoning_tokens: Some(1),
            unknown_observations: Some(1),
            unavailable_reasons: [("rate_card_missing".into(), 1)].into(),
            ..Default::default()
        };
        review.tools.outcomes[0].count = 13;
        review.tools.families = (0..13)
            .map(|i| devcoordinator2_api::results::ToolFamily {
                family: if i == 0 {
                    "/private/tool".into()
                } else {
                    format!("tool_{i}")
                },
                count: 1,
            })
            .collect();
        value["report"]["counts"]["tools"] = json!(13);
    }
    if let Some(first) = review.outcomes.rows.first_mut() {
        first.effort.provider_total_tokens = OutcomeMeasurement {
            measured: total - 25,
            exact: Some(total - 25),
            unknown: 0,
        };
        let mut next = first.clone();
        next.outcome_id = "other-outcome".into();
        next.effort.provider_total_tokens = OutcomeMeasurement {
            measured: 10,
            exact: Some(10),
            unknown: 0,
        };
        next.effort
            .activities
            .insert("coding".into(), next.effort.provider_total_tokens.clone());
        first.effort.activities.insert(
            "research".into(),
            first.effort.provider_total_tokens.clone(),
        );
        review.outcomes.rows.push(next);
        review.outcomes.total_rows = 2;
        review.outcomes.attributed.operations = 2;
        review.outcomes.totals.operations = 3;
    }
    if params["fromAt"] == START + 2 {
        review.outcomes.totals.activities.insert(
            "coding".into(),
            OutcomeMeasurement {
                measured: 7,
                exact: None,
                unknown: 0,
            },
        );
    }
    if params["workstreamId"].as_str().is_some() {
        review.outcomes.totals.provider_total_tokens = OutcomeMeasurement {
            measured: 100,
            exact: None,
            unknown: 0,
        };
    }
    value["review"] = serde_json::to_value(review).unwrap();
    value["report"]["providerTokensByActivity"] = json!(rows);
    value["snapshot"]["freshness"] = json!("stale");
    value["snapshot"]["pendingEntries"] = json!(97);
    value
}

#[test]
fn performance_activity_breakdowns_survive_paging_and_keep_review_scope() {
    let mut fixture = Fixture::new();
    let saved = fixture
        .service
        .record(super::tests::record(&fixture), "fixture", START + WEEK)
        .unwrap();
    let root = fixture._temporary.path();
    let peer = Peer::start(root, &root.join("activity-source"), |params| {
        activity_response(params, 40)
    });
    let authorized = caller();
    crate::usage_context::ingest(
        &fixture.database,
        authorized.uid,
        "project-alpha",
        authorized.work.as_ref().unwrap(),
        START + 1,
    )
    .unwrap();
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let authorized = Caller {
        work: None,
        ..authorized
    };
    let params = json!({"repository_id":"project-alpha", "window_start_ms":START, "window_end_ms":START + WEEK, "outcome_limit":1});
    let result = plane
        .execute("performance.overview", params.clone(), &authorized)
        .unwrap();
    let shown: devcoordinator2_api::performance::OverviewResult =
        serde_json::from_value(result.clone()).unwrap();
    let usage = shown.usage.unwrap();
    assert_eq!(
        usage.activities.len(),
        40,
        "Performance must retain the source's activity matrix"
    );
    assert!(
        serde_json::to_vec(&usage).unwrap().len() > 16 * 1024,
        "fixture must cross the compact review ceiling"
    );
    assert_eq!(shown.total_tokens.measured, 800);
    assert_eq!(usage.outcomes.totals.activities.len(), 8);
    for measurement in usage.outcomes.totals.activities.values() {
        assert_eq!(measurement.measured, 100);
        assert_eq!(measurement.exact, None);
    }
    assert!(!usage.coverage.events.is_empty());
    assert!(!usage.coverage.token_observations.is_empty());
    assert!(usage.coverage.snapshot.as_ref().unwrap().refreshing);
    assert!(!usage.coverage.snapshot.as_ref().unwrap().refresh_failed);
    assert!(
        usage
            .activities
            .iter()
            .all(|activity| activity.cost.status == "unavailable"
                && activity.cost.estimated_usd_micros.is_none())
    );
    for activity in &usage.activities {
        assert!(activity.timing.is_none());
        assert_eq!(activity.retry_operations, None);
        assert_eq!(activity.rework_operations, None);
        if activity.phase == "planning" && activity.activity == "coding" {
            assert_eq!(activity.operations, Some(2));
            assert_eq!(activity.cost.input_tokens, Some(17));
            assert_eq!(activity.cost.cached_input_tokens, Some(8));
            assert_eq!(activity.cost.cache_write_tokens, Some(2));
            assert_eq!(activity.cost.uncached_input_tokens, Some(7));
            assert_eq!(activity.cost.output_tokens, Some(3));
            assert_eq!(activity.cost.reasoning_tokens, Some(1));
            assert_eq!(activity.cost.unavailable_reasons["rate_card_missing"], 1);
        } else {
            assert_eq!(activity.operations, None);
        }
        assert_eq!(
            activity.cost.model_requests, None,
            "activity token observations do not establish unique request counts"
        );
        assert_eq!(activity.cost.priced_requests, None);
        assert_eq!(activity.cost.unknown_requests, None);
    }
    assert_eq!(
        usage.totals.model_requests,
        Some(2),
        "the independently measured repository request count remains available"
    );
    assert_eq!(shown.cost.model_requests, Some(2));
    assert_eq!(shown.cost.estimated_usd_micros, None);
    let envelope =
        devcoordinator2_api::ResponseEnvelope::success("activity-regression", result.clone())
            .unwrap();
    let wire = devcoordinator2_api::encode_response(&envelope);
    assert!(wire.len() < devcoordinator2_api::MAX_RESPONSE_BYTES);
    let envelope: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(
        envelope["data"]["usage"]["activities"]
            .as_array()
            .unwrap()
            .len(),
        40
    );

    let mut next_params = params.clone();
    next_params["outcome_cursor"] = json!(usage.outcomes.next_cursor.unwrap());
    let next: devcoordinator2_api::performance::OverviewResult = serde_json::from_value(
        plane
            .execute("performance.overview", next_params, &authorized)
            .unwrap(),
    )
    .unwrap();
    let next = next.usage.unwrap();
    assert_eq!(next.activities.len(), 40);
    assert_eq!(next.outcomes.totals.activities.len(), 8);
    assert_eq!(next.outcomes.rows[0].outcome_id, "other-outcome");

    let mut request = input();
    request.outcome_limit = Some(1);
    let prepare = |request: &Prepare| {
        let result = plane
            .execute(
                "review.prepare",
                serde_json::to_value(request).unwrap(),
                &authorized,
            )
            .unwrap();
        let envelope = devcoordinator2_api::ResponseEnvelope::success("review", result).unwrap();
        let wire: Value =
            serde_json::from_slice(&devcoordinator2_api::encode_response(&envelope)).unwrap();
        assert_eq!(wire["ok"], true);
        serde_json::from_value::<Prepared>(wire["data"].clone()).unwrap()
    };
    let packet = prepare(&request);
    assert!(serde_json::to_vec(&packet.usage).unwrap().len() > 16 * 1024);
    assert_eq!(packet.usage.activities, usage.activities);
    assert!(!packet.usage.coverage.token_observations.is_empty());
    assert!(!packet.usage.coverage.events.is_empty());
    assert!(!packet.usage.outcomes.kinds.is_empty());
    assert_eq!(
        packet.usage.outcomes.rows[0].effort.activities["research"].measured,
        775
    );
    assert_eq!(packet.usage.tools.families.len(), 13);
    assert!(
        packet
            .usage
            .tools
            .families
            .iter()
            .any(|row| row.family == "unknown")
    );
    assert!(
        !serde_json::to_string(&packet)
            .unwrap()
            .contains("/private/tool")
    );
    assert!(
        packet
            .usage
            .tools
            .outcomes
            .iter()
            .any(|row| row.outcome == "completed" && row.count == 13)
    );
    assert!(packet.usage.outcomes.totals.activities.is_empty());
    let scoped: devcoordinator2_api::performance::ReviewResult = serde_json::from_value(plane.execute("performance.review", json!({"repository_id":"project-alpha", "reference":saved.reference, "outcome_limit":1}), &authorized).unwrap()).unwrap();
    let mut same_window = scoped.usage.clone();
    same_window
        .outcomes
        .next_cursor
        .clone_from(&packet.usage.outcomes.next_cursor);
    assert_eq!(packet.usage, same_window);
    request.outcome_cursor = Some(packet.usage.outcomes.next_cursor.unwrap());
    let last = prepare(&request).usage;
    assert_eq!(last.activities, scoped.usage.activities);
    assert_eq!(last.coverage, scoped.usage.coverage);
    assert_eq!(last.outcomes.kinds, scoped.usage.outcomes.kinds);
    assert_eq!(last.outcomes.rows[0].outcome_id, "other-outcome");
    assert_eq!(
        last.outcomes.rows[0].effort.activities["coding"].measured,
        10
    );
    assert!(last.outcomes.next_cursor.is_none());
    assert_eq!(scoped.usage.activities.len(), 40);
    assert!(
        scoped.usage.outcomes.totals.activities.is_empty(),
        "repository activity cannot allocate named-workstream effort"
    );
    assert_eq!(
        scoped.usage.outcomes.totals.provider_total_tokens.measured,
        100
    );

    let mut explicit_params = params;
    explicit_params["window_start_ms"] = json!(START + 2);
    let explicit: devcoordinator2_api::performance::OverviewResult = serde_json::from_value(
        plane
            .execute("performance.overview", explicit_params, &authorized)
            .unwrap(),
    )
    .unwrap();
    let activities = explicit.usage.unwrap().outcomes.totals.activities;
    assert_eq!(
        activities.len(),
        1,
        "an explicit producer map must not be overwritten"
    );
    assert_eq!(activities["coding"].measured, 7);
}

#[test]
fn oversized_activity_matrices_continue_without_duplicate_or_missing_categories() {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let peer = Peer::start(root, &root.join("large-source"), |params| {
        if params["workstreamId"].is_null() {
            return activity_response(params, 450);
        }
        let mut response = activity_response(params, 180);
        let mix = response["review"]["outcomes"]["rows"][1]["effort"]["activities"]
            .as_object_mut()
            .unwrap();
        for i in 0..1400 {
            mix.insert(
                format!("category_{i}"),
                json!({"measured":0,"exact":null,"unknown":1}),
            );
        }
        response
    });
    let authorized = caller();
    crate::usage_context::ingest(
        &fixture.database,
        authorized.uid,
        "project-alpha",
        authorized.work.as_ref().unwrap(),
        START + 1,
    )
    .unwrap();
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let caller = Caller {
        work: None,
        ..authorized
    };
    for operation in ["review.prepare", "performance.overview"] {
        let mut params = json!({"repository_id":"project-alpha", "window_start_ms":START + 3, "window_end_ms":START + WEEK, "outcome_limit":1});
        let mut names = std::collections::BTreeSet::new();
        let mut count = 0;
        let mut pages = 0;
        loop {
            let result = plane.execute(operation, params.clone(), &caller).unwrap();
            let envelope = devcoordinator2_api::ResponseEnvelope::success(
                "x".repeat(devcoordinator2_api::MAX_REQUEST_BYTES),
                result,
            )
            .unwrap();
            let wire = devcoordinator2_api::encode_response(&envelope);
            let reply: Value = serde_json::from_slice(&wire).unwrap();
            assert_eq!(reply["ok"], true);
            let usage = &reply["data"]["usage"];
            assert_eq!(usage["activity_page"]["offset"], count);
            assert_eq!(usage["activity_page"]["total_rows"], 450);
            assert_eq!(usage["totals"]["total_tokens"], 9000);
            let rows = usage["activities"].as_array().unwrap();
            assert!(!rows.is_empty());
            for row in rows {
                assert!(names.insert(row["activity"].as_str().unwrap().to_owned()));
                assert_eq!(row["provenance"]["declared"], 20);
                assert_eq!(row["total_tokens"], 20);
            }
            count += rows.len();
            pages += 1;
            let cursor = &usage["outcomes"]["nextCursor"];
            if cursor.is_null() {
                break;
            }
            if pages == 1 {
                let id = cursor.as_str().unwrap().split_once(':').unwrap().0;
                let mut invalid = params.clone();
                for position in ["0", "0:0", "0:450", "0:451", "1:0", "0::1"] {
                    invalid["outcome_cursor"] = json!(format!("{id}:{position}"));
                    assert_eq!(
                        plane
                            .execute(operation, invalid.clone(), &caller)
                            .unwrap_err()
                            .code,
                        ErrorCode::ParamsInvalid
                    );
                }
                invalid["outcome_cursor"] = cursor.clone();
                invalid["window_start_ms"] = json!(START + 1);
                assert_eq!(
                    plane.execute(operation, invalid, &caller).unwrap_err().code,
                    ErrorCode::ParamsInvalid
                );
            }
            params["outcome_cursor"] = cursor.clone();
        }
        assert!(pages > 1);
        assert_eq!(count, 450);
        assert_eq!(
            names,
            (0..450).map(|i| format!("activity_{i:03}")).collect()
        );
    }

    // The bulk snapshot must return the same whole matrix with no repeated totals.
    let mut params = json!({"repository_id":"project-alpha","window_start_ms":START+3,"window_end_ms":START+WEEK});
    let head = plane
        .execute("review.snapshot", params.clone(), &caller)
        .unwrap();
    assert_eq!(head["activity_count"], 450);
    assert_eq!(head["summary"]["usage"]["totals"]["total_tokens"], 9000);
    params["section"] = json!("activities");
    params["snapshot_id"] = head["snapshot_id"].clone();
    let mut names = std::collections::BTreeSet::new();
    let mut sum = 0;
    loop {
        let rows = plane
            .execute("review.snapshot", params.clone(), &caller)
            .unwrap();
        for row in rows["rows"].as_array().unwrap() {
            assert!(names.insert(row["activity"].as_str().unwrap().to_owned()));
            sum += row["total_tokens"].as_u64().unwrap();
        }
        if rows["next_offset"].is_null() {
            break;
        }
        params["offset"] = rows["next_offset"].clone();
    }
    assert_eq!((names.len(), sum), (450, 9000));

    // The full table fits beside the first outcome. A larger second row
    // must continue without repeating the table or losing its own mix.
    let mut params = serde_json::to_value(input()).unwrap();
    let first = plane
        .execute("review.prepare", params.clone(), &caller)
        .unwrap();
    assert_eq!(first["usage"]["activities"].as_array().unwrap().len(), 180);
    assert!(first["usage"]["activity_page"].is_null());
    assert_eq!(
        first["usage"]["outcomes"]["rows"].as_array().unwrap().len(),
        1
    );
    params["outcome_cursor"] = first["usage"]["outcomes"]["nextCursor"].clone();
    let last = plane.execute("review.prepare", params, &caller).unwrap();
    let usage = &last["usage"];
    assert_eq!(
        usage["activity_page"],
        json!({"offset":180,"total_rows":180})
    );
    assert_eq!(usage["activities"], json!([]));
    assert_eq!(usage["outcomes"]["rows"][0]["outcomeId"], "other-outcome");
    assert_eq!(
        usage["outcomes"]["rows"][0]["effort"]["activities"]
            .as_object()
            .unwrap()
            .len(),
        1401
    );
    assert!(usage["outcomes"]["nextCursor"].is_null());
}

#[test]
fn usage_identity_empty_window_is_unobserved_without_fabricated_tokens_or_prices() {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let peer = Peer::start(root, &root.join("usage-home"), |params| {
        crate::usage_api_fixture::empty_response(params, START + WEEK)
    });
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let detail = plane
        .execute(
            "usage.repository",
            json!({"repository_id":"project-alpha","wait_for_refresh":true}),
            &Caller {
                work: None,
                ..caller()
            },
        )
        .unwrap();
    assert_eq!(detail["coverage"]["state"], "unobserved");
    assert_eq!(detail["coverage"]["available_collectors"], 1);
    assert_eq!(detail["coverage"]["unavailable_reasons"], json!({}));
    assert_eq!(detail["totals"]["total_tokens"], Value::Null);
    assert_eq!(detail["totals"]["input_tokens"], Value::Null);
    assert_eq!(detail["totals"]["cost"]["status"], "unavailable");
    assert_eq!(detail["totals"]["cost"]["processing_tier"], "unknown");
    assert_eq!(
        detail["totals"]["cost"]["estimated_usd_micros"],
        Value::Null
    );
    let series = detail["series"].as_array().unwrap();
    assert_eq!(series.len(), 24);
    assert!(series.iter().all(|point| point["total_tokens"].is_null()));
}

fn check_cleared_worktrees(plane: &ControlPlane, user: &Caller, range: &str, buckets: usize) {
    let read = |wait| {
        plane
            .execute(
                "usage.repository",
                json!({"repository_id":"project-alpha","range":range,"wait_for_refresh":wait,
                    "worktree_ids":[],"include_unassigned":false}),
                user,
            )
            .unwrap()
    };
    let started = std::time::Instant::now();
    let cold = read(false);
    let settled = read(true);
    eprintln!(
        "cleared {range} in {:?} for both reads, first attribution={}, refreshing={}, settled reasons={}",
        started.elapsed(),
        cold["worktree_scope"]["attribution_available"],
        cold["coverage"]["snapshot"]["refreshing"],
        settled["coverage"]["unavailable_reasons"]
    );
    for detail in [cold, settled] {
        let scope = &detail["worktree_scope"];
        assert_eq!(scope["selected_worktree_ids"], json!([]));
        assert_eq!(scope["include_unassigned"], false);
        assert_eq!(scope["attribution_available"], false);
        assert_eq!(scope["worktrees"][0]["worktree_id"], "w1111111111111111");
        let coverage = &detail["coverage"];
        assert_eq!(coverage["state"], "unobserved");
        assert_eq!(coverage["configured_collectors"], 1);
        assert_eq!(coverage["available_collectors"], 0);
        assert_eq!(coverage["contributing_collectors"], 0);
        assert_eq!(coverage["unavailable_reasons"], json!({}));
        assert!(coverage["snapshot"].is_null() && coverage["loading"].is_null());
        assert!(coverage["freshest_at_ms"].is_null());
        assert_eq!(detail["range"], range);
        for field in [
            "total_tokens",
            "input_tokens",
            "model_requests",
            "operations",
            "tool_calls",
        ] {
            assert!(detail["totals"][field].is_null(), "{field}");
        }
        assert_eq!(detail["totals"]["cost"]["status"], "unavailable");
        assert_eq!(detail["totals"]["cost"]["processing_tier"], "unknown");
        assert!(detail["totals"]["cost"]["estimated_usd_micros"].is_null());
        let series = detail["series"].as_array().unwrap();
        assert_eq!(series.len(), buckets);
        assert!(
            series
                .iter()
                .all(|point| point["total_tokens"].is_null() && point["coverage"] == "unobserved")
        );
    }
}

// wait_for_refresh covers one foreground interval. A real producer can still
// own the query after that interval. Keep verifying the selection on every
// reply and only continue a pending read, never a failed or completed one.
fn settled_repository_detail(
    plane: &ControlPlane,
    user: &Caller,
    mut params: Value,
    check: impl Fn(&Value),
) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    params["wait_for_refresh"] = json!(false);
    check(
        &plane
            .execute("usage.repository", params.clone(), user)
            .unwrap(),
    );
    params["wait_for_refresh"] = json!(true);
    loop {
        let detail = plane
            .execute("usage.repository", params.clone(), user)
            .unwrap();
        check(&detail);
        let coverage = &detail["coverage"];
        if coverage["unavailable_reasons"] != json!({"api_refresh_pending":1})
            && !matches!(
                coverage["snapshot"]["progress_stage"].as_str(),
                Some("cache_refresh" | "source_read")
            )
        {
            return detail;
        }
        assert_ne!(coverage["snapshot"]["refresh_failed"], true);
        assert!(
            std::time::Instant::now() < deadline
                && plane.usage().wait_for_display_refresh(deadline)
                && plane.usage().wait_for_collector_refresh(deadline),
            "repository detail did not settle"
        );
    }
}

fn check_worktree_gap(
    plane: &ControlPlane,
    user: &Caller,
    ids: Value,
    include_unassigned: bool,
    range: &str,
    reason: &str,
) {
    let detail = settled_repository_detail(
        plane,
        user,
        json!({"repository_id":"project-alpha","range":range,
            "worktree_ids":ids,"include_unassigned":include_unassigned}),
        |detail| {
            let scope = &detail["worktree_scope"];
            assert_eq!(scope["selected_worktree_ids"], ids);
            assert_eq!(scope["include_unassigned"], include_unassigned);
            assert_eq!(scope["attribution_available"], false);
            assert!(detail["totals"]["total_tokens"].is_null());
            assert!(!detail.to_string().contains("fixture-private"));
        },
    );
    assert_eq!(
        detail["coverage"]["unavailable_reasons"],
        json!({(reason):1})
    );
    assert_eq!(
        detail["coverage"]["snapshot"]["refresh_failed"],
        reason == "api_params_invalid"
    );
}

fn check_unavailable_worktrees(plane: &ControlPlane, user: &Caller) {
    let gap = |ids, include, reason| check_worktree_gap(plane, user, ids, include, "24h", reason);
    gap(
        json!(["w1111111111111111"]),
        false,
        "worktree_mapping_unavailable",
    );
    gap(json!([]), true, "worktree_attribution_unavailable");
    gap(Value::Null, false, "worktree_attribution_unavailable");
}

#[test]
fn usage_repository_keeps_clear_distinct_from_unassigned_assigned_subset_and_all() {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let linked = root.join("linked").to_string_lossy().into_owned();
    fixture.database.transaction(|tx| {
        tx.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('w2222222222222222','project-alpha',$1,'1970-01-01T00:16:40Z','1970-01-01T00:16:40Z')", [&linked])?;
        Ok(())
    }).unwrap();
    let peer = Peer::with_interleaved_messages(
        root,
        &root.join("usage-home"),
        Some(capability()),
        Vec::new(),
        |params| {
            // Legacy peers can serve the repository. No filtered request is safe.
            if !params["worktreeKeys"].is_null() || params["includeUnassigned"] == false {
                return Err(json!({"code":-32602,"message":"fixture-private"}));
            }
            Ok(response(params, START + WEEK, 135))
        },
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let _drain = DrainUsage(plane.usage());
    let user = Caller {
        work: None,
        ..caller()
    };
    for (range, buckets) in [("24h", 24), ("7d", 28), ("30d", 30)] {
        check_cleared_worktrees(&plane, &user, range, buckets);
    }
    let read = |params| plane.execute("usage.repository", params, &user);
    for (params, error) in [
        (
            json!({"repository_id":"missing","worktree_ids":[],"include_unassigned":false}),
            ErrorCode::RepositoryNotFound,
        ),
        (
            json!({"repository_id":"project-alpha","worktree_ids":["w1111111111111111","unknown"],"include_unassigned":false}),
            ErrorCode::ParamsInvalid,
        ),
        (
            json!({"repository_id":"project-alpha","worktree_ids":[],"include_unassigned":false,"range":"bad"}),
            ErrorCode::ParamsInvalid,
        ),
    ] {
        assert_eq!(read(params).unwrap_err().code, error);
    }
    assert!(peer.requests.lock().unwrap().is_empty());
    // A shared chart can be populated without worktree metadata. Reuse
    // its measurement, but keep the worktree choices.
    let repository = crate::usage::RepositoryRecord {
        repository_id: "project-alpha".into(),
        display_name: "Project Alpha".into(),
        root_path: fixture.repository.clone(),
    };
    plane
        .usage()
        .usage()
        .repository_tokens(
            &repository,
            devcoordinator2_api::params::UsageRange::Hours24,
        )
        .unwrap();
    let all = || read(json!({"repository_id":"project-alpha","wait_for_refresh":true})).unwrap();
    let consolidated = all();
    assert_eq!(consolidated["totals"]["total_tokens"], 135);
    assert_eq!(
        consolidated["worktree_scope"]["worktrees"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        consolidated["worktree_scope"]["attribution_available"],
        false
    );
    let before = peer.requests.lock().unwrap().len();
    check_cleared_worktrees(&plane, &user, "24h", 24);
    assert_eq!(peer.requests.lock().unwrap().len(), before);
    check_unavailable_worktrees(&plane, &user);
    check_worktree_gap(
        &plane,
        &user,
        json!(["w1111111111111111", "w2222222222222222"]),
        false,
        "24h",
        "worktree_mapping_unavailable",
    );
    check_worktree_gap(
        &plane,
        &user,
        Value::Null,
        false,
        "30d",
        "worktree_attribution_unavailable",
    );
    assert_eq!(all()["totals"]["total_tokens"], 135);
    let assigned = |wait| {
        read(json!({"repository_id":"project-alpha","range":"7d",
        "wait_for_refresh":wait,"include_unassigned":false}))
        .unwrap()
    };
    assert_eq!(
        assigned(false)["worktree_scope"]["attribution_available"],
        false
    );
    let legacy = assigned(true);
    assert_eq!(legacy["worktree_scope"]["attribution_available"], false);
    assert!(legacy["totals"]["total_tokens"].is_null());
    let calls = peer.requests.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|call| call["params"]["worktreeKeys"].is_null())
    );
    assert!(
        calls
            .iter()
            .all(|call| call["params"]["includeUnassigned"] != false)
    );
}

#[test]
fn usage_repository_verifies_exact_checkout_sets_through_dispatch() {
    const PRIMARY: &str = "w1111111111111111";
    const LINKED: &str = "w2222222222222222";
    const OTHER: &str = "w3333333333333333";
    const A: &str = "checkout_private_a";
    const B: &str = "checkout_private_b";
    const C: &str = "checkout_private_c";
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let primary = fixture.repository.clone();
    let linked = root.join("copies/repo");
    let other = root.join("different/repo");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir(primary.join(".git")).unwrap();
    std::fs::write(linked.join(".git"), "first").unwrap();
    fixture.database.transaction(|tx| {
        for (id, path) in [(LINKED, &linked), (OTHER, &other)] {
            tx.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,'project-alpha',$2,'1970-01-01T00:16:40Z','1970-01-01T00:16:40Z')", [id, path.to_str().unwrap()])?;
        }
        Ok(())
    }).unwrap();
    let mut cap = capability();
    cap["worktreeAttributionVersion"] = json!(1);
    cap["supportsTokenHeadlines"] = json!(true);
    let copy = linked.clone();
    let peer = Peer::with_identity_response(
        root,
        &root.join("usage-home"),
        Some(cap),
        Vec::new(),
        || true,
        move |path| {
            let (repo, key) = if path == primary {
                (KEY, A)
            } else if path == copy {
                (
                    KEY,
                    if std::fs::read(path.join(".git")).unwrap() == b"first" {
                        B
                    } else {
                        C
                    },
                )
            } else {
                assert_eq!(path, other);
                ("repo_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", B)
            };
            Ok(
                json!({"contractVersion":1,"formatVersion":3,"source":"usage-v2",
                "repositoryId":repo,"worktreeAttributionVersion":1,"worktreeKey":key}),
            )
        },
        |params| {
            if params["fromAt"] == 0 {
                return Err(json!({"code":-32602,"message":"fixture-private"}));
            }
            if params["fromAt"] == 6 * 3_600_000 {
                assert_eq!(params["worktreeKeys"], json!([A]));
                assert_eq!(params["includeUnassigned"], false);
                if params["includeReview"] == true {
                    return Err(json!({"code":-32603,"message":"fixture-private"}));
                }
                let mut value = crate::usage_api_fixture::headline_response(params, START + WEEK);
                value["report"]["worktreeAttributionVersion"] = json!(1);
                value["report"]["filters"] =
                    json!({"repositoryId":KEY,"worktreeKeys":[A],"includeUnassigned":false});
                value["report"]["coverage"]["worktrees"] = json!("deferred");
                return Ok(value);
            }
            let selected = params["worktreeKeys"].as_array();
            let unassigned = u64::from(params["includeUnassigned"] == true);
            let mut rows = vec![];
            let mut total = 7 * unassigned;
            for (key, tokens) in [(A, 120), (B, 31), (C, 11)] {
                if !selected.map_or(key != C, |keys| keys.iter().any(|entry| entry == key)) {
                    continue;
                }
                total += tokens;
                rows.push(
                    json!({"worktreeKey":key,"repositoryKey":KEY,"label":"fixture-private",
                    "operationCount":1,"modelRequestCount":1,"toolCount":0,
                    "totalTokens":tokens,"unknownTokenObservations":0}),
                );
            }
            let assigned = rows.len() as u64;
            let count = assigned + unassigned;
            let mut value = response(params, START + WEEK, total);
            value["review"]["time"]["execution_wall"] =
                json!({"measured_ms":1000,"unknown_intervals":0});
            let report = &mut value["report"];
            let mut cost = priced_response(params)["report"]["cost"].take();
            for component in [
                "inputTokens",
                "uncachedInputTokens",
                "providerTotalTokens",
                "inputUsdMicros",
                "estimatedUsdMicros",
            ] {
                cost[component] = json!(total);
            }
            cost["pricedObservations"] = json!(count);
            report["cost"] = cost;
            report["worktreeAttributionVersion"] = json!(1);
            report["filters"] = json!({"repositoryId":KEY,"worktreeKeys":params["worktreeKeys"],
                "includeUnassigned":params["includeUnassigned"]});
            report["worktrees"] = json!(rows);
            report["worktreeCoverage"] = json!({"assignedOperationCount":assigned,"unassignedOperationCount":unassigned,
                "assignedTokenObservationCount":assigned,"unassignedTokenObservationCount":unassigned});
            report["counts"] = json!({"operations":count,"modelRequests":count,"tools":0});
            for token in report["providerTokens"].as_array_mut().unwrap() {
                token["observationCount"] = json!(count);
            }
            value["review"]["totals"]["operations"] = json!(count);
            Ok(value)
        },
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let _drain = DrainUsage(plane.usage());
    let user = Caller {
        work: None,
        ..caller()
    };
    let check = |ids: Value, include: bool, expected: u64| {
        let detail = settled_repository_detail(
            &plane,
            &user,
            json!({"repository_id":"project-alpha","worktree_ids":ids,"include_unassigned":include}),
            |reply| {
                let wire = reply.to_string();
                for private in [
                    KEY,
                    "fixture-private",
                    "checkout_private_",
                    root.to_str().unwrap(),
                ] {
                    assert!(!wire.contains(private));
                }
                if !reply["totals"]["total_tokens"].is_null() {
                    assert_eq!(reply["totals"]["total_tokens"], expected);
                }
            },
        );
        assert_eq!(
            detail["totals"]["total_tokens"], expected,
            "{ids} {:?}",
            detail["coverage"]
        );
        assert_eq!(detail["totals"]["cost"]["estimated_usd_micros"], expected);
        assert_eq!(detail["time"]["execution_wall"]["measured_ms"], 1000);
        assert_eq!(detail["worktree_scope"]["include_unassigned"], include);
        assert_eq!(detail["worktree_scope"]["attribution_available"], true);
        if let Some(selected) = ids.as_array() {
            let scope = &detail["worktree_scope"];
            for row in scope["worktrees"].as_array().unwrap() {
                assert_eq!(row["available"], selected.contains(&row["worktree_id"]));
            }
        }
    };
    check(json!([PRIMARY]), false, 120);
    check(json!([LINKED]), false, 31);
    check(json!([LINKED, PRIMARY, PRIMARY]), false, 151);
    check(json!([LINKED]), true, 38);
    check(json!([]), true, 7);
    check(Value::Null, false, 151);
    check(Value::Null, true, 158);
    check_worktree_gap(
        &plane,
        &user,
        json!([PRIMARY, OTHER]),
        false,
        "24h",
        "worktree_mapping_unavailable",
    );
    check_worktree_gap(
        &plane,
        &user,
        Value::Null,
        false,
        "30d",
        "api_params_invalid",
    );
    let compact = settled_repository_detail(
        &plane,
        &user,
        json!({"repository_id":"project-alpha","worktree_ids":[PRIMARY],"range":"7d","include_unassigned":false}),
        |_| {},
    );
    assert_eq!(compact["worktree_scope"]["attribution_available"], true);
    assert_eq!(compact["totals"]["total_tokens"], 120);
    assert!(compact["totals"]["model_requests"].is_null());
    assert!(compact["totals"]["cost"]["estimated_usd_micros"].is_null());
    assert_eq!(
        compact["coverage"]["unavailable_reasons"]["detail_unavailable"],
        1
    );
    // Same registered ID and path, new checkout. A cache hit for B is wrong.
    std::fs::rename(linked.join(".git"), linked.join("old-admin")).unwrap();
    std::fs::write(linked.join(".git"), "second").unwrap();
    check(json!([LINKED]), false, 11);
    let calls = peer.requests.lock().unwrap();
    let filters = calls
        .iter()
        .filter(|c| c["method"] == "localUsage/summary")
        .map(|c| c["params"]["worktreeKeys"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        filters,
        [
            json!([A]),
            json!([B]),
            json!([A, B]),
            json!([B]),
            json!([]),
            Value::Null,
            Value::Null,
            Value::Null,
            json!([A]),
            json!([A]),
            json!([C])
        ]
    );
    drop(calls);

    // A large inventory must not trigger identity probes for unrelated paths.
    // A second source without checkout support contributes a gap, never its
    // consolidated total. The configured peers share a fixture Unix account.
    let spare = root.join("unused");
    fixture.database.transaction(|tx| {
        tx.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at)
            SELECT 'w'||lpad(n::text,16,'0'),'project-alpha',$1||'/'||n,'1970-01-01T00:16:40Z','1970-01-01T00:16:40Z'
            FROM generate_series(1,1025) AS n", [spare.to_str().unwrap()])?;
        Ok(())
    }).unwrap();
    let legacy_home = root.join("old");
    std::fs::create_dir(&legacy_home).unwrap();
    let legacy = Peer::start(&legacy_home, &legacy_home.join("home"), |params| {
        response(params, START + WEEK, 999)
    });
    fixture
        .config
        .codex_usage_sources
        .push(legacy.source.clone());
    let mixed = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let _drain_mixed = DrainUsage(mixed.usage());
    let too_many = (1..=1025)
        .map(|id| format!("w{id:016}"))
        .collect::<Vec<_>>();
    let before = peer.requests.lock().unwrap().len();
    assert_eq!(mixed.execute("usage.repository",
        json!({"repository_id":"project-alpha","worktree_ids":too_many,"include_unassigned":false}),
        &user).unwrap_err().code, ErrorCode::ParamsInvalid);
    assert_eq!(peer.requests.lock().unwrap().len(), before);
    assert!(legacy.requests.lock().unwrap().is_empty());
    let report = settled_repository_detail(
        &mixed,
        &user,
        json!({"repository_id":"project-alpha","worktree_ids":[PRIMARY],"include_unassigned":false}),
        |_| {},
    );
    assert_eq!(report["totals"]["total_tokens"], 120);
    assert_eq!(report["coverage"]["available_collectors"], 1);
    assert_eq!(report["coverage"]["configured_collectors"], 2);
    assert_eq!(report["coverage"]["state"], "partial");
    assert_eq!(
        report["coverage"]["unavailable_reasons"]["worktree_mapping_unavailable"],
        1
    );
    assert_eq!(
        report["worktree_scope"]["worktrees"]
            .as_array()
            .unwrap()
            .len(),
        1028
    );
    assert_eq!(
        peer.requests.lock().unwrap()[before..]
            .iter()
            .filter(|r| r["method"] == "localUsage/repositoryIdentity")
            .count(),
        1
    );
    assert!(
        legacy
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r["method"] == "initialize")
    );
}

#[test]
fn progress_distinguishes_a_completed_chart_from_an_active_read() {
    use crate::usage_api_fixture::{ResponseGate, headline_response};
    use std::time::{Duration, Instant};
    const DAY: u64 = 86_400_000;
    const NOW: u64 = 4 * WEEK + START;
    const WATERMARK: u64 = NOW - 60_000;
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let gate = ResponseGate::default();
    let held = gate.clone();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let peer = Peer::with_capability(root, &root.join("usage-home"), Some(cap), move |params| {
        assert_eq!(params["includeReview"], false);
        held.wait();
        let mut reply = headline_response(params, NOW);
        reply["snapshot"]["watermarkAtMs"] = json!(WATERMARK);
        reply["snapshot"]["pendingEntries"] = json!(97);
        reply["snapshot"]["freshness"] = json!("stale");
        reply["report"]["providerTokens"][0]["observationCount"] = json!(4);
        reply["report"]["providerTokenHours"] = json!([22, 24, 26, 28].map(|day| {
            json!({"startMs":day * DAY,"measuredTokens":30,"observationCount":1,"unknownObservations":0})
        }));
        reply
    });
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(crate::platform::FixedClock(
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(NOW) * 1_000_000).unwrap(),
        )),
    )
    .unwrap();
    let _drain = DrainUsage(plane.usage());
    let release = gate.release_on_drop();
    let read = |wait| {
        plane
            .execute(
                "progress.repository",
                json!({"repository_id":"project-alpha","period":"day","wait_for_refresh":wait}),
                &Caller {
                    work: None,
                    ..caller()
                },
            )
            .unwrap()
    };
    let cold = read(false);
    assert_eq!(
        cold["coverage"]["tokens"]["snapshot"]["progress_stage"],
        "cache_refresh"
    );
    release.release();
    assert!(
        plane
            .usage()
            .wait_for_display_refresh(Instant::now() + Duration::from_secs(3))
    );
    let completed = read(true);
    let coverage = &completed["coverage"]["tokens"];
    let snapshot = &coverage["snapshot"];
    let measured = completed["series"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|bucket| bucket["total_tokens"].is_number())
        .count();
    eprintln!(
        "Progress measured={measured} state={} refreshing={} failed={} stage={}",
        coverage["state"],
        snapshot["refreshing"],
        snapshot["refresh_failed"],
        snapshot["progress_stage"]
    );
    assert_eq!(measured, 4);
    assert_eq!(completed["comparison"]["current"]["total_tokens"], 120);
    assert_eq!(coverage["state"], "complete");
    assert_eq!(coverage["unavailable_reasons"], json!({}));
    assert_eq!(coverage["freshest_at_ms"], WATERMARK);
    assert!(coverage.get("sources").is_none());
    assert_eq!(snapshot["updated_at_ms"], NOW);
    assert_eq!(snapshot["refreshing"], true);
    assert_eq!(snapshot["refresh_failed"], false);
    assert!(snapshot["progress_total"].is_null() && snapshot["progress_completed"].is_null());
    assert_eq!(snapshot["progress_stage"], "producer_publication");
    assert_eq!(read(false)["coverage"]["tokens"], *coverage);
    assert_eq!(
        peer.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call["method"] == "localUsage/summary")
            .count(),
        1
    );
}

#[test]
fn usage_identity_tracks_the_requested_checkout_even_when_old_history_is_readable() {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let restored = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let available = restored.clone();
    let peer = Peer::with_identity(
        root,
        &root.join("usage-home"),
        Some(capability()),
        Vec::new(),
        move |path| match path.file_name().unwrap().to_str().unwrap() {
            "repo" => Ok(Some(KEY.to_owned())),
            "moved" => Ok(Some(KEY.replace('b', "c"))),
            "unmapped" => Ok(None),
            "restored" => Ok(available
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| KEY.to_owned())),
            "invalid" => Ok(Some("fixture-private".into())),
            _ => Err(json!({"code":-32603})),
        },
        |params| {
            let tokens = if params["repositoryKey"] == KEY {
                135
            } else {
                270
            };
            let mut result = response(params, START + WEEK, tokens);
            if params["fromAt"].as_u64().unwrap().is_multiple_of(3_600_000) {
                result["report"]["providerTokenHours"] = json!([{
                    "startMs":WEEK,"measuredTokens":tokens,"observationCount":2,"unknownObservations":0
                }]);
            }
            Ok(result)
        },
    );
    let uid = peer.source.uid;
    let other_key = KEY.replace('b', "c");
    fixture.database.transaction(|tx| {
        tx.execute(
            "INSERT INTO codex_usage_repository_links(source_uid,repository_id,codex_repository_id,source_schema,taxonomy_version,resolved_at)
             VALUES($1,'project-alpha',$2,3,1,'t')", crate::database::params![uid,other_key],
        )?;
        Ok(())
    }).unwrap();
    let link = || {
        fixture
            .database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT codex_repository_id FROM codex_usage_repository_links
                 WHERE repository_id='project-alpha' AND source_uid=$1",
                        [uid],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(crate::database::DatabaseError::from)
            })
            .unwrap()
    };
    let relocate = |name: &str| {
        let next = root.join(name);
        std::fs::create_dir(&next).unwrap();
        fixture
            .database
            .transaction(|tx| {
                tx.execute(
                    "UPDATE repositories SET root_path=$1 WHERE repository_id='project-alpha'",
                    [next.to_str().unwrap()],
                )?;
                tx.execute(
                    "UPDATE worktrees SET worktree_path=$1 WHERE repository_id='project-alpha'",
                    [next.to_str().unwrap()],
                )?;
                Ok(())
            })
            .unwrap();
    };
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let authorized = Caller {
        work: None,
        ..caller()
    };
    let read = |operation| {
        plane
            .execute(
                operation,
                json!({"repository_id":"project-alpha","wait_for_refresh":true}),
                &authorized,
            )
            .unwrap()
    };
    assert!(peer.requests.lock().unwrap().is_empty(), "no startup probe");
    let detail = read("usage.repository");
    assert_eq!(detail["totals"]["total_tokens"], 135);
    assert_eq!(link(), KEY);
    assert_eq!(
        read("progress.repository")["comparison"]["current"]["total_tokens"],
        135
    );

    let list_row = || {
        plane
            .execute(
                "usage.repositories",
                json!({"range":"24h","wait_for_refresh":true}),
                &authorized,
            )
            .unwrap()["repositories"][0]
            .clone()
    };
    let list_tokens = || list_row()["total_tokens"].clone();
    assert_eq!(list_tokens(), 135);
    relocate("moved");
    assert_eq!(
        list_tokens(),
        270,
        "a warm list must use the current checkout"
    );
    assert_eq!(link(), other_key);
    assert_eq!(read("usage.repository")["totals"]["total_tokens"], 270);
    assert_eq!(
        read("progress.repository")["comparison"]["current"]["total_tokens"],
        270
    );
    let summaries = || {
        peer.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "localUsage/summary")
            .count()
    };
    let before = summaries();
    relocate("unreachable");
    let failed = plane
        .execute(
            "review.prepare",
            serde_json::to_value(input()).unwrap(),
            &authorized,
        )
        .unwrap();
    assert_eq!(
        failed["usage"]["coverage"]["unavailable_reasons"]["api_source_unavailable"],
        1
    );
    assert_eq!(failed["usage"]["totals"]["total_tokens"], Value::Null);
    for (name, reason, failed) in [
        ("unmapped", "mapping_unavailable", false),
        ("invalid", "api_contract_unsupported", true),
    ] {
        relocate(name);
        let row = list_row();
        assert_eq!(row["total_tokens"], Value::Null);
        assert_eq!(row["coverage"]["unavailable_reasons"][reason], 1);
        assert_eq!(row["coverage"]["snapshot"]["refresh_failed"], failed);
        assert!(!row.to_string().contains("fixture-private"));
    }
    assert_eq!(
        link(),
        other_key,
        "a failed probe must not overwrite the link"
    );
    assert_eq!(
        summaries(),
        before,
        "never query the previous root on a failed probe"
    );
    let requests = peer.requests.lock().unwrap();
    let paths = requests
        .iter()
        .filter(|r| r["method"] == "localUsage/repositoryIdentity")
        .map(|r| r["params"]["path"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            json!(fixture.repository),
            json!(root.join("moved")),
            json!(root.join("unreachable")),
            json!(root.join("unmapped")),
            json!(root.join("invalid"))
        ]
    );
    drop(requests);
    relocate("restored");
    assert_eq!(
        list_row()["coverage"]["unavailable_reasons"]["mapping_unavailable"],
        1
    );
    restored.store(true, std::sync::atomic::Ordering::SeqCst);
    let different_range = plane
        .execute(
            "usage.repositories",
            json!({"range":"7d","wait_for_refresh":true}),
            &authorized,
        )
        .unwrap();
    assert_eq!(
        different_range["repositories"][0]["total_tokens"], 135,
        "a prior negative probe cannot disable another collection's lookup"
    );
    assert_eq!(link(), KEY);
}

#[test]
fn all_repositories_admit_the_cold_tail_and_share_exact_compact_reads() {
    check_all_repository_ranges(105, ListLease::Ready);
}

#[test]
fn all_repositories_exceeding_the_display_entry_count_settle_across_ranges() {
    check_all_repository_ranges(137, ListLease::Delayed);
}

#[test]
fn all_repositories_restart_a_rejected_lease_once_without_mixing_publications() {
    check_all_repository_ranges(105, ListLease::Expired);
}

#[test]
fn all_repositories_survive_slow_identity_gaps_across_parallel_continuations() {
    check_all_repository_ranges(105, ListLease::Congested);
}

#[test]
fn all_repositories_keep_finished_ranges_while_one_source_read_outlives_the_display_interval() {
    check_all_repository_ranges(108, ListLease::Staggered);
}

#[test]
fn repository_list_checks_source_identity_again_after_preparation() {
    use crate::usage_api_fixture::ResponseGate;
    use std::time::Duration;

    let mut fixture = Fixture::new();
    register_list_roots(&fixture, 2, |_, path| std::fs::create_dir(path).unwrap());
    let root = fixture._temporary.path();
    let gate = ResponseGate::default();
    let blocked = gate.clone();
    let (observed, next_root) = std::sync::mpsc::channel();
    let peer = Peer::with_identity(
        root,
        &root.join("usage-home"),
        Some(capability()),
        vec![],
        move |path| {
            if path.ends_with("repo-001") {
                observed.send(()).unwrap();
                blocked.wait();
                Ok(Some(KEY.into()))
            } else {
                Ok(None)
            }
        },
        |_| panic!("never send a summary using a different socket"),
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = candidate_usage_plane(&fixture, START + WEEK);
    let _drain = DrainUsage(plane.usage());
    let release = gate.release_on_drop();
    let user = Caller {
        work: None,
        ..caller()
    };
    let read = |wait| {
        plane
            .execute(
                "usage.repositories",
                json!({"range":"24h","wait_for_refresh":wait}),
                &user,
            )
            .unwrap()
    };
    read(false);
    next_root.recv_timeout(Duration::from_secs(3)).unwrap();
    let socket = peer.source.api_socket.as_ref().unwrap();
    std::fs::rename(socket, root.join("original.sock")).unwrap();
    let _replacement = std::os::unix::net::UnixListener::bind(socket).unwrap();
    release.release();
    let settled = read(true);
    let rows = settled["repositories"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row["total_tokens"].is_null());
        assert_eq!(row["coverage"]["snapshot"]["refresh_failed"], true);
        assert_eq!(
            row["coverage"]["unavailable_reasons"],
            json!({"api_socket_identity_mismatch":1}),
            "neither a missing nor a confirmed identity may cross a socket change"
        );
    }
}

#[test]
fn repository_list_stops_a_twice_expired_view_without_showing_two_publications() {
    check_repeated_list_expiry(false);
    check_repeated_list_expiry(true);
}

fn check_repeated_list_expiry(warm: bool) {
    use crate::usage_api_fixture::{ResponseGate, headline_response};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let mut fixture = Fixture::new();
    register_list_roots(&fixture, 9, |_, path| std::fs::create_dir(path).unwrap());
    let root = fixture._temporary.path();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let gate = ResponseGate::default();
    let blocked = gate.clone();
    let (observed, next_view) = std::sync::mpsc::channel();
    let attempts = AtomicUsize::new(0);
    let peer = Peer::with_identity(
        root,
        &root.join("usage-home"),
        Some(cap),
        vec![],
        |path| {
            let id = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("repo-")
                .unwrap_or("0")
                .parse::<usize>()
                .unwrap();
            Ok(Some(format!("repo_{id:040x}")))
        },
        move |params| {
            if params["expectedSnapshot"].is_null() {
                attempts.fetch_add(1, Ordering::SeqCst);
            }
            let view = attempts.load(Ordering::SeqCst) - usize::from(warm);
            let id = usize::from_str_radix(
                params["repositoryKey"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("repo_"),
                16,
            )
            .unwrap();
            if view == 2 && id == 1 {
                observed.send(()).unwrap();
                blocked.wait();
            }
            if (view == 1 && id >= 5) || (view == 2 && id >= 3) {
                return Err(json!({"code":-32602,
                    "message":"local usage snapshot changed; restart pagination"}));
            }
            let mut answer = headline_response(params, START + WEEK);
            answer["snapshot"]["sourceWatermark"] =
                json!(format!("usage-v2:headline:view-{view}:g7:w42"));
            Ok(answer)
        },
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = candidate_usage_plane(&fixture, START + WEEK);
    let _drain = DrainUsage(plane.usage());
    let release = gate.release_on_drop();
    let user = Caller {
        work: None,
        ..caller()
    };
    let read = |wait| {
        plane
            .execute(
                "usage.repositories",
                json!({"range":"24h","wait_for_refresh":wait}),
                &user,
            )
            .unwrap()
    };
    if warm {
        let previous = read(true);
        assert!(
            previous["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["coverage"]["sources"][0]["source_watermark"]
                    == "usage-v2:headline:view-0:g7:w42")
        );
        plane.usage().expire_collector_cache();
        plane.usage().expire_repository_lists();
    }
    let started = Instant::now();
    while next_view.try_recv().is_err() {
        read(false);
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    let during = read(false);
    let rows = during["repositories"].as_array().unwrap();
    if !warm {
        assert_eq!(
            rows[0]["coverage"]["sources"][0]["source_watermark"],
            "usage-v2:headline:view-2:g7:w42"
        );
    }
    for row in &rows[usize::from(!warm)..] {
        if warm {
            assert_eq!(
                row["coverage"]["sources"][0]["source_watermark"],
                "usage-v2:headline:view-0:g7:w42",
                "retain the last complete list during restart"
            );
        } else {
            assert!(
                row["total_tokens"].is_null(),
                "old publication visible during restart"
            );
        }
        assert_eq!(row["coverage"]["snapshot"]["refreshing"], true);
        assert_eq!(row["coverage"]["snapshot"]["refresh_failed"], false);
    }
    release.release();
    let settled = read(true);
    assert_eq!(read(true), settled);
    for (i, row) in settled["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(row["coverage"]["snapshot"]["refreshing"], false);
        assert_eq!(
            row["coverage"]["snapshot"]["refresh_failed"],
            warm || i >= 3
        );
        if warm {
            assert_eq!(row["total_tokens"], 120);
            assert!(row["coverage"]["loading"].is_null());
            assert_eq!(
                row["coverage"]["sources"][0]["source_watermark"],
                "usage-v2:headline:view-0:g7:w42"
            );
            assert_eq!(row["coverage"]["events"]["api_snapshot_stale"], 1);
            assert_eq!(row["coverage"]["events"]["api_snapshot_expired"], 1);
            assert_eq!(row["coverage"]["snapshot"]["updated_at_ms"], START + WEEK);
        } else if i >= 3 {
            assert!(row["total_tokens"].is_null());
            assert_eq!(
                row["coverage"]["unavailable_reasons"],
                json!({"api_snapshot_expired":1})
            );
        } else {
            assert_eq!(row["total_tokens"], 120);
            assert_eq!(
                row["coverage"]["sources"][0]["source_watermark"],
                "usage-v2:headline:view-2:g7:w42"
            );
        }
    }
    let requests = peer.requests.lock().unwrap();
    let calls = requests
        .iter()
        .filter(|r| r["method"] == "localUsage/summary")
        .count();
    assert_eq!(
        calls,
        10 + usize::from(warm) * 9,
        "one rejection per view, no more requests on the dead pin"
    );
}

#[test]
fn repository_list_bounds_transient_identity_and_producer_contention() {
    use crate::usage_api_fixture::headline_response;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    for (stalls, busy, failures, terminal) in [
        (1, "", 0, None),
        (2, "", 0, Some("api_handshake_incomplete")),
        (0, "reader_busy", 1, None),
        (0, "snapshot_capacity_busy", 1, None),
        (0, "reader_busy", 2, Some("api_source_unavailable")),
        (0, "reader_unavailable", 1, Some("api_source_unavailable")),
        (0, "other_source", 1, Some("api_source_unavailable")),
    ] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let mut cap = capability();
        cap["supportsTokenHeadlines"] = json!(true);
        let connections = Arc::new(AtomicUsize::new(0));
        let attempts = connections.clone();
        let reads = Arc::new(AtomicUsize::new(0));
        let responses = reads.clone();
        let peer = Peer::with_handshake(
            root,
            &root.join("usage-home"),
            Some(cap),
            vec![],
            move || attempts.fetch_add(1, Ordering::SeqCst) >= stalls,
            |_| Ok(Some(KEY.into())),
            move |params| {
                if responses.fetch_add(1, Ordering::SeqCst) < failures {
                    let (source, reason) = if busy == "other_source" {
                        ("fixture-private", "reader_busy")
                    } else {
                        ("usage-v2", busy)
                    };
                    return Err(json!({"code":-32603,"message":"fixture-private",
                        "data":{"source":source,"coverage":"unavailable",
                            "reason":reason,"retryable":true}}));
                }
                Ok(headline_response(params, START + WEEK))
            },
        );
        fixture.config.codex_usage_sources = vec![peer.source.clone()];
        let plane = candidate_usage_plane(&fixture, START + WEEK);
        let _drain = DrainUsage(plane.usage());
        let user = Caller {
            work: None,
            ..caller()
        };
        let read = || {
            let before = Instant::now();
            let response = plane
                .execute(
                    "usage.repositories",
                    json!({"range":"24h","wait_for_refresh":true}),
                    &user,
                )
                .unwrap();
            assert!(before.elapsed() < Duration::from_secs(1));
            assert!(!response.to_string().contains("fixture-private"));
            response["repositories"][0].clone()
        };
        let started = Instant::now();
        let row = loop {
            let row = read();
            let status = &row["coverage"]["snapshot"];
            if status["refreshing"] != true {
                break row;
            }
            assert_eq!(status["refresh_failed"], false);
            assert!(row["total_tokens"].is_null());
            assert!(started.elapsed() < Duration::from_secs(10));
        };
        assert_eq!(
            row["coverage"]["snapshot"]["refresh_failed"],
            terminal.is_some(),
            "stalls={stalls}, source={busy}, failures={failures}"
        );
        if let Some(reason) = terminal {
            assert!(row["total_tokens"].is_null());
            assert_eq!(row["coverage"]["unavailable_reasons"], json!({(reason):1}));
        } else {
            assert_eq!(row["total_tokens"], 120);
        }
        assert_eq!(read(), row);
        let summaries = failures + usize::from(terminal.is_none());
        assert_eq!(reads.load(Ordering::SeqCst), summaries);
        assert_eq!(
            connections.load(Ordering::SeqCst),
            (stalls + 1).min(2) + summaries
        );
    }
}

#[test]
#[ignore = "runs the full collection beyond the thirty-second display freshness interval"]
fn all_repositories_slow_mixed_ranges_settle_before_revalidation() {
    check_all_repository_ranges(105, ListLease::Slow);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListLease {
    Ready,
    Delayed,
    Expired,
    Congested,
    Staggered,
    Slow,
}

// A failed assertion can leave an admitted loader holding the authority
// fixture past process exit. Release the producer first, then drain only
// this fixture's background work, outside every measured request.
struct DrainUsage<'a>(&'a crate::usage::UsageService);
impl Drop for DrainUsage<'_> {
    fn drop(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let idle = self.0.wait_for_display_refresh(deadline)
            && self.0.wait_for_collector_refresh(deadline);
        if !std::thread::panicking() {
            assert!(idle, "fixture usage refresh did not stop");
        }
    }
}

fn register_list_roots(fixture: &Fixture, count: usize, prepare: impl Fn(usize, &std::path::Path)) {
    let roots = (1..count)
        .map(|i| {
            let id = format!("repo-{i:03}");
            let path = fixture._temporary.path().join(&id);
            prepare(i, &path);
            (id, path)
        })
        .collect::<Vec<_>>();
    fixture.database.transaction(|tx| {
        for (id, path) in &roots {
            tx.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
                VALUES ($1,$2,$1,'1970-01-01T00:16:40Z',1,'1970-01-01T00:16:40Z')",
                [id.as_str(), path.to_str().unwrap()])?;
        }
        Ok(())
    }).unwrap();
}

fn check_all_repository_ranges(count: usize, lease: ListLease) {
    use crate::usage_api_fixture::{MovingClock, ResponseGate, headline_response};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    // Keep the first read in flight while the user switches ranges. Advance
    // the clock within one UTC bucket so a retry must reuse the exact cutoff.
    const HOUR: u64 = 3_600_000;
    const DAY: u64 = 24 * HOUR;
    const NOW: u64 = 37 * DAY + START;
    const RANGES: [(&str, u64, u64); 3] = [
        ("24h", 36 * DAY + HOUR, NOW),
        ("7d", 30 * DAY + 6 * HOUR, NOW + 10_000),
        ("30d", 8 * DAY, NOW + 20_000),
    ];
    let clock = Arc::new(AtomicU64::new(NOW));
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    register_list_roots(&fixture, count, |_, path| {
        std::fs::create_dir(path).unwrap()
    });
    let gate = ResponseGate::default();
    let blocked = gate.clone();
    enum FirstRead {
        Identity,
        Headline,
    }
    // At most one confirmation per root, a possible detail lookup and
    // the opening headline. A background sweep can take more than three
    // seconds while still making progress on every individual identity.
    let steps = count + usize::from(lease == ListLease::Delayed) + 1;
    let (arrived, first_request) = std::sync::mpsc::sync_channel(steps);
    let detail = ResponseGate::default();
    let blocked_detail = detail.clone();
    let (reading_detail, detail_request) = std::sync::mpsc::sync_channel(1);
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let attempts =
        std::sync::Mutex::new(std::collections::BTreeMap::<u64, (u64, Option<Instant>)>::new());
    let slow = lease == ListLease::Slow;
    let rotating = lease == ListLease::Expired;
    let congested = lease == ListLease::Congested;
    let staggered = lease == ListLease::Staggered;
    let full_size = slow || rotating || congested || staggered;
    let missing = move |id: u64| id == 52 || (full_size && (31..52).contains(&id));
    let unmapped = (0..count).filter(|&id| missing(id as u64)).count();
    let mapped = count - unmapped;
    let (observed, replies) = std::sync::mpsc::channel();
    let hold_response = move || {
        let response = ResponseGate::default();
        if observed.send(response.release_on_drop()).is_ok() {
            response.wait();
        }
    };
    let hold_identity = hold_response.clone();
    let watermark = |start, attempt| format!("usage-v2:headline:range-{start}-{attempt}:g7:w42");
    let resolving = arrived.clone();
    let peer = Peer::with_identity(
        root,
        &root.join("usage-home"),
        Some(cap),
        vec![],
        move |path| {
            let _ = resolving.try_send(FirstRead::Identity);
            let i = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("repo-")
                .unwrap_or("0")
                .parse::<u64>()
                .unwrap();
            if congested && missing(i) {
                hold_identity();
            }
            Ok((!missing(i)).then(|| format!("repo_{i:040x}")))
        },
        move |params| {
            if params["includeReview"] == true {
                if rotating {
                    let _ = reading_detail.try_send(());
                    blocked_detail.wait();
                }
                return Ok(response(params, NOW + 30_000, 135));
            }
            let _ = arrived.try_send(FirstRead::Headline);
            blocked.wait();
            let id = u64::from_str_radix(
                params["repositoryKey"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("repo_"),
                16,
            )
            .unwrap();
            let start = params["fromAt"].as_u64().unwrap();
            let mut result = headline_response(params, NOW + 30_000);
            let mut attempts = attempts.lock().unwrap();
            let (attempt, last_response) = attempts.entry(start).or_default();
            if params["expectedSnapshot"].is_null() {
                *attempt += 1;
            } else if (rotating && id == 70 && *attempt == 1)
                || params["expectedSnapshot"] != watermark(start, *attempt)
                || ((slow || congested)
                    && last_response.is_none_or(|at| at.elapsed() > Duration::from_secs(5)))
            {
                return Err(json!({
                    "code":-32602,
                    "message":"local usage snapshot changed; restart pagination"
                }));
            } else if rotating
                && ((id == 4 && start == RANGES[0].1) || (id == 70 && start == RANGES[2].1))
            {
                // A genuine parameter error uses the same code. Neither this
                // row nor the rest of the collection should be retried for it.
                return Err(json!({"code":-32602,
                        "message":"local usage snapshot changed; restart pagination fixture-private",
                        "data":"fixture-private"}));
            }
            if slow || (staggered && start == RANGES[2].1 && id == count as u64 - 1) {
                hold_response();
            }
            *last_response = Some(Instant::now());
            result["snapshot"]["sourceWatermark"] = json!(watermark(start, *attempt));
            if full_size {
                result["snapshot"]["freshness"] = json!("stale");
                result["snapshot"]["pendingEntries"] = json!(123);
                if id > 5 {
                    for token in result["report"]["providerTokens"].as_array_mut().unwrap() {
                        token["measuredTokens"] = json!(0);
                        token["exactTokens"] = Value::Null;
                        token["observationCount"] = json!(0);
                        token["unknownObservations"] = json!(0);
                    }
                    return Ok(result);
                }
            }
            let total = json!(120 + id + start);
            result["report"]["providerTokens"][0]["measuredTokens"] = total.clone();
            result["report"]["providerTokens"][0]["exactTokens"] = total;
            Ok(result)
        },
    );
    fixture.config.codex_usage_sources = vec![peer.source.clone()];
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(MovingClock(clock.clone())),
    )
    .unwrap();
    let _drain = DrainUsage(plane.usage());
    // Drop queued releases before draining even if a cold read fails.
    let held = replies;
    let release = gate.release_on_drop();
    let user = Caller {
        work: None,
        ..caller()
    };
    let read = |range: &str, wait| {
        let before = Instant::now();
        let report = plane
            .execute(
                "usage.repositories",
                json!({"range":range,"wait_for_refresh":wait}),
                &user,
            )
            .unwrap();
        let elapsed = before.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "{range} wait={wait} took {elapsed:?}"
        );
        (report, elapsed)
    };
    let read_detail = || {
        plane
            .execute(
                "usage.repository",
                json!({"repository_id":"project-alpha","range":"24h","wait_for_refresh":true}),
                &user,
            )
            .unwrap()
    };
    if lease == ListLease::Delayed {
        assert_eq!(read_detail()["totals"]["total_tokens"], 135);
    }
    let cold = RANGES.map(|(range, _, end)| {
        clock.store(end, Ordering::SeqCst);
        let cold = read(range, false);
        if range == "24h" {
            // Keep the foreground one-second assertion and the same gate.
            // Fail on a stalled or repeated preparation, not a long list.
            let reached_gate = (0..steps).any(|_| {
                match first_request
                    .recv_timeout(Duration::from_secs(3))
                    .expect("the fixture producer stopped receiving requests")
                {
                    FirstRead::Identity => congested,
                    FirstRead::Headline => true,
                }
            });
            assert!(
                reached_gate,
                "identity requests repeated before the first headline"
            );
        }
        cold
    });
    drop(first_request);
    clock.store(NOW + 30_000, Ordering::SeqCst);
    let duplicate = RANGES.map(|(range, _, _)| read(range, false));
    if lease == ListLease::Delayed {
        let before = Instant::now();
        assert_eq!(read_detail()["totals"]["total_tokens"], 135);
        assert!(
            before.elapsed() < Duration::from_millis(500),
            "completed detail waited {:?} for a list containing the same repository",
            before.elapsed()
        );
        let (held, elapsed) = read("24h", true);
        assert!(held["repositories"].as_array().unwrap().iter().all(|row| {
            row["coverage"]["snapshot"]["refreshing"] == true
                && row["coverage"]["snapshot"]["refresh_failed"] == false
                && row["total_tokens"].is_null()
        }));
        eprintln!("{count} repositories, source still occupied after {elapsed:?}");
    }
    release.release();

    if staggered {
        // The last pinned read outlives the foreground wait. Age only the
        // finished display rows, leaving the real producer request in flight.
        let last = held.recv_timeout(Duration::from_secs(10)).unwrap();
        let usage = plane.usage();
        assert!(usage.wait_for_display_refresh(Instant::now() + Duration::from_secs(2)));
        assert!(!usage.wait_for_collector_refresh(Instant::now()));
        let saved = ["24h", "7d"].map(|range| read(range, false).0);
        for report in &saved {
            assert!(
                report["repositories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| {
                        row["coverage"]["snapshot"]["progress_stage"].is_null()
                            && row["coverage"]["loading"].is_null()
                    })
            );
        }
        usage.expire_repository_lists();
        let polled = std::thread::scope(|scope| {
            RANGES
                .map(|(range, _, _)| scope.spawn(move || read(range, true)))
                .map(|request| request.join().unwrap())
        });
        last.release();
        for ((range, _, _), (report, elapsed)) in RANGES.into_iter().zip(&polled) {
            let pending = report["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| {
                    !row["coverage"]["snapshot"]["progress_stage"].is_null()
                        || !row["coverage"]["loading"].is_null()
                })
                .count();
            eprintln!("{count} repositories, {range}, {pending} pending after {elapsed:?}");
            assert_eq!(
                pending,
                usize::from(range == "30d"),
                "{range} started a second sweep"
            );
        }
        for (before, (after, _)) in saved.iter().zip(&polled) {
            assert_eq!(before["repositories"], after["repositories"]);
        }
    }

    let mut loading = [0; 3];
    for (index, (range, _, _)) in RANGES.iter().enumerate() {
        let rows = &cold[index].0["repositories"];
        assert_eq!(&duplicate[index].0["repositories"], rows);
        assert_eq!(rows.as_array().unwrap().len(), count);
        let rows = rows.as_array().unwrap();
        loading[index] = rows
            .iter()
            .filter(|row| {
                row["coverage"]["snapshot"]["refreshing"] == true
                    && row["coverage"]["snapshot"]["refresh_failed"] == false
                    && row["total_tokens"].is_null()
            })
            .count();
        let failures = rows
            .iter()
            .filter(|row| row["coverage"]["snapshot"]["refresh_failed"] == true)
            .count();
        eprintln!(
            "{range} of {count}: cold {:?}, occupied {:?}, loading {}, failed {failures}",
            cold[index].1, duplicate[index].1, loading[index]
        );
    }

    let began = Instant::now();
    let until = began
        + Duration::from_secs(if slow {
            90
        } else if congested {
            55
        } else {
            10
        });
    let mut longest_wait = Duration::ZERO;
    let mut collect = || loop {
        let progress = if congested || staggered {
            std::thread::scope(|scope| {
                RANGES
                    .map(|(range, _, _)| scope.spawn(move || read(range, true)))
                    .map(|request| request.join().unwrap())
            })
        } else {
            RANGES.map(|(range, _, _)| read(range, true))
        };
        let reports = progress.map(|(report, elapsed)| {
            longest_wait = longest_wait.max(elapsed);
            report
        });
        if reports.iter().all(|report| {
            report["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| {
                    let coverage = &row["coverage"];
                    // Pending publication survives a successful source read.
                    coverage["loading"].is_null()
                        && coverage["snapshot"]["progress_stage"].is_null()
                        && (full_size || coverage["snapshot"]["refreshing"] != true)
                })
        }) || Instant::now() >= until
        {
            break reports;
        }
    };
    let populated = std::thread::scope(|scope| {
        if congested || slow {
            let usage = plane.usage();
            scope.spawn(move || {
                // Observe a real pending operation for each withheld reply.
                // A single list's missing identities span the five-second
                // lease. Interleaved headlines span the 30-second display
                // interval from the first row to the last. Each reply still
                // has to fit within the producer's 650 ms request budget.
                let (replies, interval) = if congested {
                    (unmapped, Duration::from_secs(5))
                } else {
                    (mapped, Duration::from_secs(30) / RANGES.len() as u32)
                };
                let budget = interval / (replies - 1) as u32;
                for _ in 0..replies * RANGES.len() {
                    let reply = held
                        .recv_timeout(Duration::from_secs(5))
                        .expect("the next repository request did not arrive");
                    let deadline = Instant::now() + budget;
                    let idle = if congested {
                        usage.wait_for_display_refresh(deadline)
                    } else {
                        usage.wait_for_collector_refresh(deadline)
                    };
                    assert!(!idle, "refresh finished before the provider replied");
                    reply.release();
                }
            });
        }
        collect()
    });
    assert_eq!(
        loading, [count; 3],
        "a cold read left part of the list unadmitted"
    );
    eprintln!("{count} repositories, longest bounded continuation {longest_wait:?}");
    if congested {
        assert!(began.elapsed() > Duration::from_secs(5));
        let failures = populated.each_ref().map(|report| {
            report["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["coverage"]["unavailable_reasons"]["api_params_invalid"] == 1)
                .count()
        });
        eprintln!(
            "Parallel collections after slow mapping gaps settled in {:?}, invalid rows {failures:?}",
            began.elapsed()
        );
        assert_eq!(failures, [0; 3]);
    }
    if slow {
        assert!(began.elapsed() > Duration::from_secs(30));
        eprintln!("Three slow ranges settled in {:?}", began.elapsed());
    }
    let expected_attempts = if rotating { 2 } else { 1 };
    for ((range, start, _), populated) in RANGES.into_iter().zip(populated) {
        assert!(!populated.to_string().contains("fixture-private"));
        let rows = populated["repositories"].as_array().unwrap();
        assert_eq!(rows.len(), count);
        for row in rows {
            let id = row["repository_id"]
                .as_str()
                .unwrap()
                .strip_prefix("repo-")
                .unwrap_or("0")
                .parse::<u64>()
                .unwrap();
            assert_eq!(row["range"], range);
            if rotating && ((id == 70 && range == "30d") || (id == 4 && range == "24h")) {
                assert!(row["total_tokens"].is_null());
                assert_eq!(row["coverage"]["snapshot"]["refreshing"], false);
                assert_eq!(row["coverage"]["snapshot"]["refresh_failed"], true);
                assert_eq!(
                    row["coverage"]["unavailable_reasons"],
                    json!({"api_params_invalid":1})
                );
                continue;
            }
            assert_eq!(
                row["coverage"]["snapshot"]["refreshing"],
                full_size && !missing(id)
            );
            assert_eq!(row["coverage"]["snapshot"]["refresh_failed"], false);
            if missing(id) {
                assert!(row["total_tokens"].is_null());
                assert_eq!(
                    row["coverage"]["unavailable_reasons"]["mapping_unavailable"],
                    1
                );
            } else {
                if full_size && id > 5 {
                    assert!(row["total_tokens"].is_null());
                    assert_eq!(row["coverage"]["available_collectors"], 1);
                    assert_eq!(row["coverage"]["state"], "unobserved");
                } else {
                    assert_eq!(
                        row["total_tokens"],
                        120 + id + start,
                        "wrong or missing {range} row {id}"
                    );
                }
                assert_eq!(
                    row["coverage"]["sources"][0]["source_watermark"],
                    watermark(start, expected_attempts),
                    "the list must show the exact source publication"
                );
            }
            for key in ["execution_wall_ms", "model_requests", "tool_calls"] {
                assert!(row[key].is_null(), "deferred {key} must remain unknown");
            }
        }
        let (warm, _) = read(range, !staggered);
        assert_eq!(warm["repositories"], populated["repositories"]);
        let envelope =
            devcoordinator2_api::ResponseEnvelope::success("usage-regression", warm).unwrap();
        let encoded = devcoordinator2_api::encode_response(&envelope);
        eprintln!(
            "{count} repositories, {range}, {} wire bytes",
            encoded.len()
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&encoded).unwrap()["ok"],
            true,
            "response exceeded the transport limit"
        );
    }
    let requests = peer.requests.lock().unwrap();
    let summaries: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "localUsage/summary" && r["params"]["includeReview"] == false)
        .map(|r| &r["params"])
        .collect();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "localUsage/summary" && r["params"]["includeReview"] == true)
            .count(),
        usize::from(lease == ListLease::Delayed)
    );
    for (range, start, end) in RANGES {
        let batch: Vec<_> = summaries.iter().filter(|r| r["fromAt"] == start).collect();
        assert!((mapped..=mapped * expected_attempts as usize).contains(&batch.len()));
        assert!(batch[0]["expectedSnapshot"].is_null());
        let mut attempt = 0;
        for (index, request) in batch.iter().enumerate() {
            if request["expectedSnapshot"].is_null() {
                if attempt > 0 {
                    assert_eq!(
                        batch[index - 1]["repositoryKey"],
                        format!("repo_{:040x}", 70),
                        "only a rejected snapshot permits restarting {range}"
                    );
                }
                attempt += 1;
            } else {
                assert_eq!(
                    request["expectedSnapshot"],
                    watermark(start, attempt),
                    "wrong {range} lease"
                );
            }
        }
        assert_eq!(attempt, expected_attempts, "unbounded {range} lease retry");
        assert!(batch.iter().all(|r| r["includeReview"] == false
            && r["repositoryKey"].is_string()
            && r["toAt"] == end));
    }
    // Each range must independently confirm all absent mappings.
    let confirmations = requests
        .iter()
        .filter(|r| r["method"] == "localUsage/repositoryIdentity")
        .count();
    if full_size {
        assert_eq!(
            confirmations,
            mapped + unmapped * RANGES.len(),
            "a publication restart must preserve this cycle's identity confirmations"
        );
    } else {
        assert_eq!(confirmations, count - 1 + RANGES.len());
    }
    drop(requests);
    if staggered {
        // After the shared interval a new read of one range must revalidate
        // at its own later cutoff even with producer backlog in the others.
        plane.usage().expire_repository_lists();
        let (refresh, _) = read("24h", false);
        assert!(
            refresh["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| { row["coverage"]["snapshot"]["progress_stage"] == "cache_refresh" })
        );
        assert!(
            plane
                .usage()
                .wait_for_display_refresh(Instant::now() + Duration::from_secs(10))
        );
        let (renewed, _) = read("24h", false);
        let observed = &renewed["repositories"][0]["coverage"];
        assert!(observed["snapshot"]["progress_stage"].is_null());
        assert_eq!(
            observed["sources"][0]["source_watermark"],
            watermark(RANGES[0].1, 2)
        );
        let requests = peer.requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .rev()
                .filter(|r| r["method"] == "localUsage/summary")
                .take(mapped)
                .all(
                    |r| r["params"]["toAt"] == NOW + 30_000 && r["params"]["fromAt"] == RANGES[0].1
                )
        );
    }
    if rotating {
        std::thread::scope(|s| {
            let release = detail.release_on_drop();
            let response = s.spawn(read_detail);
            detail_request.recv_timeout(Duration::from_secs(3)).unwrap();
            let (_, elapsed) = read("7d", true);
            release.release();
            let detail = response.join().unwrap();
            assert!(
                elapsed < Duration::from_millis(500),
                "completed list with publication backlog waited {elapsed:?} for unrelated detail"
            );
            assert_eq!(detail["totals"]["total_tokens"], 135);
        });
    }
}

#[test]
fn performance_and_repository_totals_resolve_cold_identity_without_sibling_requests() {
    use crate::usage_api_fixture::ResponseGate;

    for operation in ["performance.overview", "usage.repositories"] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let gate = ResponseGate::default();
        let response_gate = gate.clone();
        let peer = Peer::start(root, &root.join("usage-home"), move |params| {
            response_gate.wait();
            priced_response(params)
        });
        let release = gate.release_on_drop();
        fixture.config.codex_usage_sources = vec![peer.source.clone()];
        let plane = ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap();
        let mut params = if operation == "performance.overview" {
            json!({"repository_id":"project-alpha","window_start_ms":START,"window_end_ms":START + WEEK})
        } else {
            json!({"range":"24h"})
        };
        let authorized = Caller {
            work: None,
            ..caller()
        };
        let cold = plane
            .execute(operation, params.clone(), &authorized)
            .unwrap();
        if operation == "performance.overview" {
            assert_eq!(cold["total_tokens"]["exact"], Value::Null);
            assert_eq!(cold["totals"]["total_tokens"], Value::Null);
            assert_eq!(cold["coverage"]["available_collectors"], 0);
        } else {
            assert_eq!(cold["repositories"][0]["total_tokens"], Value::Null);
        }
        release.release();
        params["wait_for_refresh"] = json!(true);
        let populated = plane.execute(operation, params, &authorized).unwrap();
        let (total, totals, coverage, cost) = if operation == "performance.overview" {
            (
                &populated["total_tokens"]["measured"],
                Some(&populated["totals"]),
                &populated["coverage"],
                &populated["cost"],
            )
        } else {
            let row = &populated["repositories"][0];
            (&row["total_tokens"], None, &row["coverage"], &row["cost"])
        };
        assert_eq!(total, 135, "{operation} must finish its own cold mapping");
        assert_eq!(coverage["available_collectors"], 1, "{operation}");
        assert_eq!(cost["status"], "complete", "{operation}");
        assert!(
            cost["estimated_usd_micros"]
                .as_u64()
                .is_some_and(|value| value > 0)
        );
        if let Some(totals) = totals {
            assert_eq!(totals["input_tokens"], 135);
            assert!(
                populated["usage"]["activities"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            );
        }
        let requests = peer.requests.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["method"] == "localUsage/repositoryIdentity")
                .count(),
            1,
            "{operation} resolves and retains its own identity"
        );
        assert!(
            requests
                .iter()
                .any(|request| request["method"] == "localUsage/summary")
        );
    }
}

#[test]
fn performance_overview_retains_the_owned_read_past_foreground_and_recency_budgets() {
    use crate::usage_api_fixture::ResponseGate;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let (entered_source, entered) = std::sync::mpsc::channel();
    let peer = Peer::start(root, &root.join("slow-source"), move |params| {
        observed.fetch_add(1, Ordering::SeqCst);
        entered_source.send(()).unwrap();
        response_gate.wait_for(Duration::from_secs(45));
        let mut value = priced_response(params);
        let mut next = value["review"]["outcomes"]["rows"][0].clone();
        next["outcomeId"] = json!("other-outcome");
        next["effort"]["providerTotalTokens"] = json!({"measured":10,"exact":10,"unknown":0});
        value["review"]["outcomes"]["rows"][0]["effort"]["providerTotalTokens"] =
            json!({"measured":110,"exact":110,"unknown":0});
        value["review"]["outcomes"]["rows"]
            .as_array_mut()
            .unwrap()
            .push(next);
        value["review"]["outcomes"]["totalRows"] = json!(2);
        value["review"]["outcomes"]["attributed"]["operations"] = json!(2);
        value["review"]["outcomes"]["totals"]["operations"] = json!(3);
        value["review"]["totals"]["operations"] = json!(3);
        value["report"]["counts"]["operations"] = json!(3);
        value
    });
    let release = gate.release_on_drop();
    let authorized = caller();
    crate::usage_context::ingest(
        &fixture.database,
        authorized.uid,
        "project-alpha",
        authorized.work.as_ref().unwrap(),
        START + 1,
    )
    .unwrap();
    fixture.service = service(&fixture, peer.source.clone());
    let params = || devcoordinator2_api::performance::Overview {
        repository_id: "project-alpha".into(),
        window_start_ms: START,
        window_end_ms: START + WEEK,
        outcome_cursor: None,
        outcome_limit: Some(1),
        totals_only: false,
        wait_for_refresh: true,
    };
    let began = Instant::now();
    let cold = fixture
        .service
        .performance_overview(params(), START + WEEK)
        .unwrap();
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(cold.total_tokens.exact, None);
    assert_eq!(cold.totals.unwrap().total_tokens, None);
    assert_eq!(cold.coverage.available_collectors, 0);
    assert!(cold.coverage.snapshot.unwrap().refreshing);
    entered.recv_timeout(Duration::from_secs(2)).unwrap();

    // Observe the real request's terminal-state condition through the former
    // 30-second transport deadline. A dropped socket would finish the owned
    // read and wake this observer early; it must remain in flight until the
    // explicit response release below. Advancing request time also crosses
    // the former two-minute routing cutoff without a two-minute wall wait.
    assert!(
        !fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(31)),
        "the owned source read must remain in flight past its former deadline"
    );
    let later = START + WEEK + 180_000;
    let began = Instant::now();
    let pending = fixture
        .service
        .performance_overview(params(), later)
        .unwrap();
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(pending.coverage.snapshot.unwrap().refreshing);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );

    let populated = fixture
        .service
        .performance_overview(params(), later)
        .unwrap();
    assert_eq!(populated.total_tokens.measured, 135);
    assert_eq!(populated.totals.unwrap().input_tokens, Some(135));
    assert_eq!(populated.cost.estimated_usd_micros, Some(135));
    let usage = populated.usage.unwrap();
    assert_eq!(usage.outcomes.rows.len(), 1);
    assert_eq!(usage.outcomes.rows[0].outcome_id, "spec");
    assert_eq!(
        usage.outcomes.rows[0].title.as_deref(),
        Some("Specify the workflow")
    );
    assert_eq!(usage.outcomes.rows[0].kind.as_deref(), Some("improvement"));
    assert_eq!(usage.outcomes.kinds["improvement"].measured, 110);
    assert_eq!(usage.outcomes.kinds["unknown"].measured, 10);
    assert_eq!(
        usage.outcomes.unattributed.provider_total_tokens.measured,
        15
    );
    assert!(!usage.activities.is_empty());
    let next = fixture
        .service
        .performance_overview(
            devcoordinator2_api::performance::Overview {
                outcome_cursor: usage.outcomes.next_cursor,
                ..params()
            },
            later + 90 * 86_400_000,
        )
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(next.outcomes.rows.len(), 1);
    assert_eq!(next.outcomes.rows[0].outcome_id, "other-outcome");
    assert_eq!(
        next.outcomes.rows[0].effort.provider_total_tokens.measured,
        10
    );
    assert!(next.outcomes.next_cursor.is_none());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "retry must consume the completed exact-window read"
    );
}

#[test]
fn review_prepare_uses_authorized_operation_context_over_real_transport_with_legacy_source_separate()
 {
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let home = root.join("fresh");
    let peer = Peer::start(root, &home, |params| response(params, START + WEEK, 135));
    let legacy = root.join("retired");
    std::fs::create_dir_all(legacy.join("usage")).unwrap();
    let sentinel = legacy.join("usage/usage.sqlite3");
    std::fs::write(&sentinel, "retired-source-must-never-open").unwrap();
    let original = std::fs::metadata(&sentinel).unwrap();
    fixture.config.codex_usage_sources = vec![
        peer.source.clone(),
        crate::config::CodexUsageSource {
            uid: peer.source.uid + 1,
            codex_home: legacy.clone(),
            api_socket: None,
            executable: "/must-not-execute-retired-cli".into(),
        },
    ];
    // An old link must not mask the new negotiated repository identity.
    fixture.database.transaction(|tx| { tx.execute("INSERT INTO codex_usage_repository_links(source_uid,repository_id,codex_repository_id,source_schema,taxonomy_version,resolved_at) VALUES($1,'project-alpha',$2,9,1,'t')",crate::database::params![peer.source.uid,"b".repeat(64)])?;Ok(()) }).unwrap();
    fixture.service = ReviewService::new(
        fixture.database.clone(),
        UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            crate::repository::Registry::new(fixture.database.clone()),
            Arc::new(FixtureClock),
        ),
    );
    let missing = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert!(missing.usage.outcomes.rows.is_empty());
    assert_eq!(missing.usage.outcomes.unattributed.operations, 2);
    let now =
        time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(START + WEEK - 1) * 1_000_000)
            .unwrap();
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(crate::platform::FixedClock(now)),
    )
    .unwrap();
    let authorized = caller();
    plane
        .execute(
            "plan.overview",
            json!({"repository_id":"project-alpha"}),
            &authorized,
        )
        .unwrap();
    let review_plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let prepared: Prepared = serde_json::from_value(
        review_plane
            .execute(
                "review.prepare",
                serde_json::to_value(input()).unwrap(),
                &Caller {
                    work: None,
                    ..authorized.clone()
                },
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(prepared.usage.coverage.available_collectors, 1);
    assert_eq!(prepared.usage.coverage.configured_collectors, 2);
    assert_eq!(
        prepared
            .usage
            .coverage
            .unavailable_reasons
            .get("legacy_source_unsupported"),
        Some(&1)
    );
    assert_eq!(prepared.usage.totals.total_tokens, Some(135));
    assert_eq!(prepared.usage.outcomes.rows.len(), 1);
    assert_eq!(prepared.usage.outcomes.rows[0].outcome_id, "spec");
    assert_eq!(
        prepared.usage.outcomes.rows[0].title.as_deref(),
        Some("Specify the workflow")
    );
    let metadata = &prepared.usage.coverage.sources[0];
    assert_eq!(
        (
            metadata.contract_version,
            metadata.format_version,
            metadata.generation,
            metadata.journal_watermark
        ),
        (1, 3, 7, 10)
    );
    assert_eq!(metadata.freshness, "fresh");
    assert_eq!(metadata.pending_entries, 0);
    let requests = peer.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|r| r["method"] == "localUsage/repositoryIdentity")
    );
    let binding = requests
        .iter()
        .filter_map(|r| r["params"]["workContextBindings"].as_array())
        .flat_map(|b| b.iter())
        .next()
        .expect("actual persisted context sent");
    assert_eq!(binding["operationId"], "governed-op");
    assert_eq!(binding["workContext"]["id"], "C1");
    for (field, expected) in [
        ("repositoryId", "project-alpha"),
        ("nativeProjectId", "fixture-project"),
        ("threadId", "fixture-thread"),
        ("turnId", "fixture-turn"),
        ("workstreamId", "spec"),
        ("outcomeId", "spec"),
        ("experimentRef", "experiment@1"),
    ] {
        assert_eq!(binding["workContext"][field], expected);
    }
    drop(requests);
    let wire = serde_json::to_string(&prepared).unwrap();
    for private in [
        home.to_str().unwrap(),
        legacy.to_str().unwrap(),
        KEY,
        "fixture-thread",
        "fixture-turn",
        "fixture-project",
        "governed-op",
    ] {
        assert!(
            !wire.contains(private),
            "private context escaped: {private}"
        );
    }
    assert_eq!(
        std::fs::metadata(&sentinel).unwrap().accessed().unwrap(),
        original.accessed().unwrap()
    );
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"retired-source-must-never-open"
    );
    // An unchanged, evidence-backed decision is conclusive without inventing
    // before/after gains or exact timing that the collector did not capture.
    let mut request = super::tests::record(&fixture);
    request.record.experiment.baseline.evidence_refs = prepared.source_refs.clone();
    request.record.experiment.baseline.missing_measurements = prepared.coverage_gaps.clone();
    let saved = fixture
        .service
        .record(request, "fixture", START + WEEK)
        .unwrap();
    assert!(saved.completed);
    assert_eq!(saved.record.experiment.disposition, Disposition::Unchanged);
    assert_eq!(
        fixture
            .service
            .receipt(Reference {
                reference: saved.reference.clone()
            })
            .unwrap(),
        saved
    );
}

#[test]
fn review_prepare_fails_closed_on_missing_or_unsupported_handshake_and_snapshot_metadata() {
    for mode in 0..5 {
        let fixture = Fixture::new();
        let root = fixture._temporary.path();
        let home = root.join("fresh");
        let mut cap = capability();
        if mode == 1 {
            cap["version"] = json!(2);
        }
        let peer = Peer::with_capability(root, &home, (mode != 0).then_some(cap), move |params| {
            let mut value = response(params, START + WEEK, 135);
            match mode {
                2 => {
                    value.as_object_mut().unwrap().remove("snapshot");
                }
                3 => {
                    value["snapshot"]
                        .as_object_mut()
                        .unwrap()
                        .remove("pendingEntries");
                }
                4 => value["snapshot"]["journalWatermark"] = json!(9),
                _ => {}
            }
            value
        });
        let prepared = service(&fixture, peer.source.clone())
            .prepare(input(), START + WEEK)
            .unwrap();
        assert_eq!(
            prepared.usage.coverage.available_collectors, 0,
            "mode {mode}"
        );
        assert!(prepared.usage.outcomes.rows.is_empty());
        assert_eq!(prepared.usage.totals.total_tokens, None);
        let expected = if mode == 4 {
            "api_snapshot_inconsistent"
        } else {
            "api_contract_unsupported"
        };
        assert!(
            prepared
                .usage
                .coverage
                .unavailable_reasons
                .contains_key(expected),
            "mode {mode}: {:?}",
            prepared.usage.coverage.unavailable_reasons
        );
    }
}

#[test]
fn review_context_window_is_indexed_bounded_uid_scoped_and_conflicts_stay_unattributed() {
    let fixture = Fixture::new();
    let root = fixture._temporary.path();
    let home = root.join("fresh");
    let peer = Peer::start(root, &home, |params| response(params, START + WEEK, 135));
    let call = caller();
    let work = call.work.clone().unwrap();
    crate::usage_context::ingest(
        &fixture.database,
        call.uid,
        "project-alpha",
        &work,
        START + 1,
    )
    .unwrap();
    crate::usage_context::ingest(
        &fixture.database,
        call.uid,
        "project-alpha",
        &work,
        START + 2,
    )
    .unwrap();
    let selected = crate::usage_context::read(
        &fixture.database,
        call.uid,
        "project-alpha",
        START,
        START + WEEK,
    )
    .unwrap();
    assert_eq!(selected.bindings.len(), 1);
    assert_eq!(selected.bindings[0].captured_at_ms, START + 1);
    assert_eq!(
        crate::usage_context::read(
            &fixture.database,
            call.uid + 1,
            "project-alpha",
            START,
            START + WEEK
        )
        .unwrap()
        .bindings
        .len(),
        0
    );
    assert_eq!(
        crate::usage_context::read(
            &fixture.database,
            call.uid,
            "project-alpha",
            START + 2,
            START + WEEK
        )
        .unwrap()
        .bindings
        .len(),
        0
    );
    let mut conflict = work.clone();
    conflict.context.as_mut().unwrap().outcome_id = Some("other".into());
    crate::usage_context::ingest(
        &fixture.database,
        call.uid,
        "project-alpha",
        &conflict,
        START + 3,
    )
    .unwrap();
    // The read-only identical-declaration fast path must never clear a
    // previously recorded conflict or replace its original declaration.
    crate::usage_context::ingest(
        &fixture.database,
        call.uid,
        "project-alpha",
        &work,
        START + 4,
    )
    .unwrap();
    let rejected = crate::usage_context::read(
        &fixture.database,
        call.uid,
        "project-alpha",
        START,
        START + WEEK,
    )
    .unwrap();
    assert!(rejected.bindings.is_empty());
    assert_eq!(rejected.rejected, 1);
    let prepared = service(&fixture, peer.source.clone())
        .prepare(input(), START + WEEK)
        .unwrap();
    assert!(prepared.usage.outcomes.rows.is_empty());
    assert_eq!(
        prepared
            .usage
            .outcomes
            .unattributed_reasons
            .get("work_context_binding_conflict"),
        Some(&1)
    );
    // Populate a new finite window beyond the rejection; the reader may fetch
    // one sentinel row beyond its cap, never a collector history scan.
    for index in 0..257 {
        let mut other = work.clone();
        other.context.as_mut().unwrap().operation_id = Some(format!("operation-{index}"));
        crate::usage_context::ingest(
            &fixture.database,
            call.uid,
            "project-alpha",
            &other,
            START + 10,
        )
        .unwrap();
    }
    let window = crate::usage_context::read(
        &fixture.database,
        call.uid,
        "project-alpha",
        START + 10,
        START + WEEK,
    )
    .unwrap();
    assert!(window.truncated);
    assert_eq!(window.bindings.len(), 256);
    let prepared = service(&fixture, peer.source.clone())
        .prepare(input(), START + WEEK)
        .unwrap();
    assert_eq!(
        prepared
            .usage
            .outcomes
            .unattributed_reasons
            .get("work_context_bindings_truncated"),
        Some(&1)
    );
    assert_ne!(prepared.usage.outcomes.coverage, "complete");
}

#[test]
#[ignore = "requires an explicit candidate binary and isolated synthetic usage-v2 fixture"]
fn review_prepare_against_candidate_usage_v2_app_server() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    struct Candidate(Child);
    impl Drop for Candidate {
        fn drop(&mut self) {
            // Only this exact child and its process group belong to this test.
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
    fn copy_fixture(source: &Path, target: &Path) {
        std::fs::create_dir_all(target).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            assert!(
                !kind.is_symlink(),
                "synthetic fixture contains an unsupported symlink"
            );
            if kind.is_dir() {
                copy_fixture(&entry.path(), &target.join(entry.file_name()));
            } else {
                assert!(kind.is_file());
                std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
            }
        }
    }
    let binary =
        std::env::var_os("CODEX_USAGE_V2_APP_SERVER").expect("candidate app-server binary");
    let source = std::path::PathBuf::from(
        std::env::var_os("CODEX_USAGE_V2_FIXTURE_HOME").expect("isolated synthetic fixture home"),
    );
    let mut fixture = Fixture::new();
    let mut request = super::tests::record(&fixture);
    let info: serde_json::Value = serde_json::from_slice(
        &std::fs::read(source.join("fixture-info.json")).expect("synthetic fixture description"),
    )
    .unwrap();
    let start = info["windowStartMs"]
        .as_u64()
        .expect("fixture window start");
    let end = info["windowEndMs"].as_u64().expect("fixture window end");
    let captured = info["capturedAtMs"]
        .as_u64()
        .expect("fixture context timestamp");
    let fixture_tokens = info["providerTokens"]
        .as_u64()
        .expect("fixture token total");
    let additional_operations = info["additionalOperations"]
        .as_array()
        .expect("fixture operation rows");
    let unattributed_tokens = additional_operations
        .iter()
        .map(|operation| {
            operation["providerTokens"]
                .as_u64()
                .expect("operation tokens")
        })
        .sum::<u64>();
    let unattributed_operations = additional_operations.len() as u64;
    assert_eq!(fixture_tokens, 120 + unattributed_tokens);
    let repository = std::env::var("CODEX_USAGE_V2_FIXTURE_REPOSITORY")
        .ok()
        .or_else(|| info["repositoryPath"].as_str().map(str::to_owned))
        .expect("fixture repository path");
    assert!(Path::new(&repository).is_absolute());
    let home = fixture._temporary.path().join("candidate-home");
    copy_fixture(&source.join("usage-v2"), &home.join("usage-v2"));
    let copied_info: serde_json::Value =
        serde_json::from_slice(&std::fs::read(source.join("fixture-info.json")).unwrap()).unwrap();
    assert_eq!(
        info, copied_info,
        "synthetic fixture changed while being copied"
    );
    fixture.database.transaction(|tx| {
        tx.execute("UPDATE repositories SET root_path=$1 WHERE repository_id='project-alpha'",[&repository])?;
        // The registered checkout must resolve to the fixture's real Git identity.
        assert_eq!(tx.execute("UPDATE worktrees SET worktree_path=$1 WHERE repository_id='project-alpha' AND worktree_id='w1111111111111111'", [&repository])?, 1);
        tx.execute_batch("INSERT INTO tasks(task_id,repository_id,seq,position,title,outcome,kind,status,created_at,created_by,updated_at) VALUES('fixture-outcome','project-alpha',2,2,'Review scoped usage','Prove explicit operation attribution','improvement','in_progress','1970-01-01T00:00:00Z','fixture','1970-01-01T00:00:00Z')")?;
        Ok(())
    }).unwrap();
    let socket_directory = fixture._temporary.path().join("private-socket");
    std::fs::create_dir(&socket_directory).unwrap();
    std::fs::set_permissions(&socket_directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket_metadata = std::fs::metadata(&socket_directory).unwrap();
    assert_eq!(socket_metadata.uid(), rustix::process::geteuid().as_raw());
    assert_eq!(socket_metadata.permissions().mode() & 0o777, 0o700);
    let socket = socket_directory.join("candidate.sock");
    let child = Command::new(binary)
        .arg("--listen")
        .arg(format!("unix://{}", socket.display()))
        .env("CODEX_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("start isolated candidate app-server");
    let mut child = Candidate(child);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !socket.exists() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "candidate app-server exited before binding"
        );
        assert!(
            Instant::now() < deadline,
            "candidate app-server socket readiness deadline"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let legacy = fixture
        ._temporary
        .path()
        .join("retired-source-must-not-open");
    fixture.config.codex_usage_sources = vec![
        crate::config::CodexUsageSource {
            uid: rustix::process::getuid().as_raw(),
            codex_home: home,
            api_socket: Some(socket),
            executable: "/must-not-execute-retired-cli".into(),
        },
        crate::config::CodexUsageSource {
            uid: rustix::process::getuid().as_raw() + 1,
            codex_home: legacy.clone(),
            api_socket: None,
            executable: "/must-not-execute-retired-cli".into(),
        },
    ];
    let clock = Arc::new(crate::platform::FixedClock(
        time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(captured) * 1_000_000).unwrap(),
    ));
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        clock,
    )
    .unwrap();
    let mut operation = caller();
    let context = operation.work.as_mut().unwrap().context.as_mut().unwrap();
    context.operation_id = Some("fixture-model".into());
    context.workstream_id = Some("fixture-workstream".into());
    context.outcome_id = Some("fixture-outcome".into());
    context.experiment_ref = Some("fixture-experiment@1".into());
    plane
        .execute(
            "plan.overview",
            json!({"repository_id":"project-alpha"}),
            &operation,
        )
        .unwrap();
    fixture.service = ReviewService::new(
        fixture.database.clone(),
        UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            crate::repository::Registry::new(fixture.database.clone()),
            Arc::new(crate::platform::FixedClock(
                time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(end) * 1_000_000)
                    .unwrap(),
            )),
        ),
    );
    let scope = Prepare {
        window_start_ms: start,
        window_end_ms: end,
        workstream_id: Some("fixture-workstream".into()),
        ..input()
    };
    let began = Instant::now();
    let cold = fixture.service.prepare(scope.clone(), end).unwrap();
    eprintln!(
        "candidate_cold_prepare_ms={} reasons={:?}",
        began.elapsed().as_millis(),
        cold.usage.coverage.unavailable_reasons
    );
    assert!(
        began.elapsed() < Duration::from_millis(750),
        "cold review exceeded its bounded foreground window"
    );
    if cold.usage.coverage.available_collectors == 0 {
        assert_eq!(cold.usage.totals.total_tokens, None);
        assert_eq!(
            cold.usage
                .coverage
                .unavailable_reasons
                .get("api_refresh_pending"),
            Some(&1)
        );
        let snapshot = cold
            .usage
            .coverage
            .snapshot
            .as_ref()
            .expect("explicit pending snapshot");
        assert!(snapshot.refreshing);
        assert!(!snapshot.refresh_failed);
        assert!(
            fixture
                .service
                .usage
                .wait_for_collector_refresh(Instant::now() + Duration::from_secs(15)),
            "finite source read did not finish"
        );
    }
    let warm_began = Instant::now();
    let prepared = fixture.service.prepare(scope.clone(), end).unwrap();
    eprintln!(
        "candidate_warm_prepare_ms={}",
        warm_began.elapsed().as_millis()
    );
    assert!(
        warm_began.elapsed() < Duration::from_millis(500),
        "cached review exceeded foreground budget"
    );
    assert_eq!(
        prepared.usage.coverage.available_collectors, 1,
        "{:?}",
        prepared.usage.coverage.unavailable_reasons
    );
    assert_eq!(prepared.usage.coverage.configured_collectors, 2);
    assert_eq!(
        prepared
            .usage
            .coverage
            .unavailable_reasons
            .get("legacy_source_unsupported"),
        Some(&1)
    );
    assert!(!legacy.exists());
    assert_eq!(prepared.usage.totals.total_tokens, Some(fixture_tokens));
    assert_eq!(prepared.usage.coverage.sources[0].source, "usage-v2");
    let (direct, supports_worktrees) = fixture.direct_usage_summary(
        Path::new(&repository),
        &scope,
        &prepared.usage.coverage.sources[0].source_watermark,
    );
    if supports_worktrees {
        let report = &direct["report"];
        assert_eq!(report["worktreeAttributionVersion"], 1);
        assert_eq!(report["worktreeCoverage"]["assignedOperationCount"], 0);
        assert_eq!(
            report["worktreeCoverage"]["unassignedOperationCount"],
            report["counts"]["operations"]
        );
        assert_eq!(
            report["worktreeCoverage"]["assignedTokenObservationCount"],
            0
        );
        assert_eq!(report["worktrees"], json!([]));
    }
    let counts = &direct["report"]["counts"];
    let totals = &prepared.usage.totals;
    assert_eq!(totals.operations, counts["operations"].as_u64());
    assert_eq!(totals.model_requests, counts["modelRequests"].as_u64());
    assert_eq!(totals.tool_calls, counts["tools"].as_u64());
    let source_tokens = direct["report"]["providerTokens"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["category"] == "total_tokens")
        .map(|row| row["measuredTokens"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(source_tokens, [fixture_tokens]);
    let original: devcoordinator2_api::outcomes::OutcomeReport =
        serde_json::from_value(direct["review"]["outcomes"].clone()).unwrap();
    let observed = &prepared.usage.outcomes;
    assert_eq!(observed.unattributed_reasons, original.unattributed_reasons);
    assert_eq!(observed.total_rows, original.total_rows);
    assert_eq!(observed.rows.len(), original.rows.len());
    let mut pairs = vec![
        (&observed.totals, &original.totals),
        (&observed.attributed, &original.attributed),
        (&observed.unattributed, &original.unattributed),
    ];
    for row in &original.rows {
        let matched = observed
            .rows
            .iter()
            .find(|item| {
                item.outcome_id == row.outcome_id && item.workstream_id == row.workstream_id
            })
            .expect("missing producer outcome");
        pairs.push((&matched.effort, &row.effort));
    }
    for (actual, source) in pairs {
        assert_eq!(actual.operations, source.operations);
        assert_eq!(
            actual.cost.estimated_usd_micros,
            source.cost.estimated_usd_micros
        );
        for (projected, measured) in [
            (&actual.provider_total_tokens, &source.provider_total_tokens),
            (&actual.active_agent_ms, &source.active_agent_ms),
            (&actual.elapsed_execution_ms, &source.elapsed_execution_ms),
            (&actual.recorded_wait_ms, &source.recorded_wait_ms),
        ] {
            assert_eq!(projected.measured, measured.measured);
            assert_eq!(projected.unknown, measured.unknown);
            // The second configured source is explicitly unsupported.
            assert_eq!(projected.exact, None);
        }
    }
    assert!(
        prepared
            .usage
            .outcomes
            .rows
            .iter()
            .any(|row| row.outcome_id == "fixture-outcome"
                && row.effort.provider_total_tokens.measured == 120)
    );
    // This request captures only fixture-model. The retained bound-summary
    // also bound fixture-other to other-stream and excluded its 40 tokens;
    // here all four additional operations must remain unattributed.
    assert_eq!(
        prepared
            .usage
            .outcomes
            .totals
            .provider_total_tokens
            .measured,
        fixture_tokens
    );
    assert_eq!(
        prepared
            .usage
            .outcomes
            .attributed
            .provider_total_tokens
            .measured,
        120
    );
    assert_eq!(
        prepared
            .usage
            .outcomes
            .unattributed
            .provider_total_tokens
            .measured,
        unattributed_tokens
    );
    assert_eq!(
        prepared.usage.outcomes.unattributed.operations,
        unattributed_operations
    );
    assert!(
        prepared
            .usage
            .outcomes
            .totals
            .elapsed_execution_ms
            .exact
            .is_none()
    );
    request.record.window_start_ms = start;
    request.record.window_end_ms = end;
    request.record.workstream_id = Some("fixture-workstream".into());
    request.record.outcome_id = Some("fixture-outcome".into());
    request.record.experiment.baseline.evidence_refs = prepared.source_refs;
    request.record.experiment.baseline.missing_measurements = prepared.coverage_gaps;
    request.record.experiment.baseline.interpretation="The candidate collector reports actual synthetic provider measurements with explicit operation attribution; unavailable timing remains acknowledged.".into();
    request.record.experiment.observations=vec![Observation {
        kind:ObservationKind::IntentionalValidation,
        interpretation:"The same candidate transport and review checks preserve the required quality boundary. These necessary checks are not treated as wasted work.".into(),
        evidence_refs:vec![EvidenceRef { kind:EvidenceKind::Outcome,reference:"fixture-outcome".into() }],
    }];
    request.record.experiment.reason="The available scoped evidence supports retaining the current workflow. There is no claimed performance gain and the unrecorded timing remains unknown.".into();
    let saved = fixture.service.record(request, "fixture", end).unwrap();
    assert!(saved.completed);
    assert_eq!(saved.record.experiment.disposition, Disposition::Unchanged);
    assert_eq!(
        fixture
            .service
            .receipt(Reference {
                reference: saved.reference.clone()
            })
            .unwrap(),
        saved
    );
    check_candidate_progress(&fixture, Path::new(&repository), end, fixture_tokens);
    check_candidate_repository_ranges(&fixture, end, fixture_tokens, supports_worktrees);
}

fn candidate_usage_plane(fixture: &Fixture, end: u64) -> ControlPlane {
    let mut config = fixture.config.clone();
    config.codex_usage_sources.truncate(1);
    ControlPlane::with_adapters(
        config,
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(crate::platform::FixedClock(
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(end) * 1_000_000).unwrap(),
        )),
    )
    .unwrap()
}

fn check_candidate_repository_ranges(
    fixture: &Fixture,
    end: u64,
    tokens: u64,
    supports_worktrees: bool,
) {
    use std::time::{Duration, Instant};
    // The exported fixture supplies the sole measured checkout. Exercise
    // successful but unobserved identities, existing non-repositories and
    // absent roots through the same candidate's real identity resolver.
    register_list_roots(fixture, 105, |index, path| {
        // Keep the 22 missing identities together between two groups
        // of measured/unobserved roots, not beyond the last pinned read.
        if !(31..=52).contains(&index) {
            assert!(
                std::process::Command::new("git")
                    .args(["init", "--quiet", "--template="])
                    .arg(path)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        } else if index <= 38 {
            std::fs::create_dir(path).unwrap();
        }
    });
    let plane = candidate_usage_plane(fixture, end);
    let _drain = DrainUsage(plane.usage());
    let user = Caller {
        work: None,
        ..caller()
    };
    check_cleared_worktrees(&plane, &user, "24h", 24);
    let read = |range: &str, wait| {
        let before = Instant::now();
        let report = plane
            .execute(
                "usage.repositories",
                json!({"range":range,"wait_for_refresh":wait}),
                &user,
            )
            .unwrap();
        assert!(before.elapsed() < Duration::from_secs(1));
        report
    };
    let started = Instant::now();
    let ranges = ["24h", "7d", "30d"];
    let parallel = |wait| {
        std::thread::scope(|scope| {
            ranges
                .map(|range| scope.spawn(move || read(range, wait)))
                .map(|request| request.join().unwrap())
        })
    };
    for _ in 0..2 {
        for report in parallel(false) {
            assert_eq!(report["repositories"].as_array().unwrap().len(), 105);
        }
    }
    let reports = loop {
        let reports = parallel(true);
        if reports.iter().all(|report| {
            report["repositories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| {
                    let coverage = &row["coverage"];
                    coverage["loading"].is_null()
                        && coverage["snapshot"]["progress_stage"].is_null()
                })
        }) {
            break reports;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "candidate list did not settle"
        );
    };
    for (range, report) in ranges.into_iter().zip(reports) {
        let rows = report["repositories"].as_array().unwrap();
        assert_eq!(rows.len(), 105);
        let mut observed = (0, 0, 0);
        let mut publications = std::collections::BTreeSet::new();
        for row in rows {
            let coverage = &row["coverage"];
            assert_eq!(
                coverage["snapshot"]["refresh_failed"], false,
                "{range} candidate read failed: {}",
                coverage["unavailable_reasons"]
            );
            if coverage["unavailable_reasons"]["mapping_unavailable"] == 1 {
                assert!(row["total_tokens"].is_null());
                observed.0 += 1;
            } else {
                assert_eq!(coverage["available_collectors"], 1);
                publications.insert(coverage["sources"][0]["source_watermark"].as_str().unwrap());
                if row["repository_id"] == "project-alpha" {
                    assert_eq!(row["total_tokens"], tokens);
                    observed.1 += 1;
                } else {
                    assert_eq!(coverage["state"], "unobserved");
                    assert!(row["total_tokens"].is_null());
                    observed.2 += 1;
                }
            }
        }
        assert_eq!(observed, (22, 1, 82));
        assert_eq!(publications.len(), 1);
        assert_eq!(read(range, true)["repositories"], report["repositories"]);
        eprintln!(
            "candidate {range} over 105 roots in {:?}: 1 publication, 1 measured, 82 unobserved, 22 unmapped",
            started.elapsed()
        );
    }
    if supports_worktrees {
        check_candidate_worktrees(&plane, &user, tokens);
    } else {
        check_unavailable_worktrees(&plane, &user);
    }
    let all = settled_repository_detail(
        &plane,
        &user,
        json!({"repository_id":"project-alpha"}),
        |detail| {
            let scope = &detail["worktree_scope"];
            assert!(scope["selected_worktree_ids"].is_null());
            assert_eq!(scope["include_unassigned"], true);
            if !supports_worktrees {
                assert_eq!(scope["attribution_available"], false);
            }
        },
    );
    assert_eq!(
        all["worktree_scope"]["attribution_available"],
        supports_worktrees
    );
    assert_eq!(all["totals"]["total_tokens"], tokens);
    check_cleared_worktrees(&plane, &user, "24h", 24);
}

// The producer fixture predates checkout capture. Even with a valid current
// checkout identity, history without a recorded checkout stays unassigned.
fn check_candidate_worktrees(plane: &ControlPlane, user: &Caller, tokens: u64) {
    const PRIMARY: &str = "w1111111111111111";
    for (ids, include, expected) in [
        (json!([]), true, Some(tokens)),
        (Value::Null, false, None),
        (json!([PRIMARY]), false, None),
        (json!([PRIMARY]), true, Some(tokens)),
    ] {
        let detail = settled_repository_detail(
            plane,
            user,
            json!({"repository_id":"project-alpha", "range":"24h",
                "worktree_ids":ids, "include_unassigned":include}),
            |reply| {
                let scope = &reply["worktree_scope"];
                assert_eq!(scope["selected_worktree_ids"], ids);
                assert_eq!(scope["include_unassigned"], include);
                // A cold read may be empty. It must never borrow another scope's total.
                if !reply["totals"]["total_tokens"].is_null() {
                    assert_eq!(reply["totals"]["total_tokens"], json!(expected));
                }
            },
        );
        let scope = &detail["worktree_scope"];
        let coverage = &detail["coverage"];
        assert_eq!(
            scope["attribution_available"], true,
            "{ids} include={include} {coverage}"
        );
        assert_eq!(scope["worktrees"][0]["available"], ids == json!([PRIMARY]));
        assert_eq!(coverage["available_collectors"], 1);
        assert_eq!(coverage["unavailable_reasons"], json!({}));
        assert_eq!(detail["totals"]["total_tokens"], json!(expected));
        if expected.is_none() {
            assert_eq!(coverage["state"], "unobserved");
        }
    }
}

fn check_candidate_progress(fixture: &Fixture, root: &std::path::Path, end: u64, tokens: u64) {
    use std::time::{Duration, Instant};
    let plane = candidate_usage_plane(fixture, end);
    let _drain = DrainUsage(plane.usage());
    let user = Caller {
        work: None,
        ..caller()
    };
    // Compare the public projection with the exact chart's cached source
    // snapshot. A rich summary or a different window can have another cutoff.
    let deadline = Instant::now() + Duration::from_secs(15);
    let progress = loop {
        let report = plane
            .execute(
                "progress.repository",
                json!({"repository_id":"project-alpha","period":"day","wait_for_refresh":true}),
                &user,
            )
            .unwrap();
        let stage = &report["coverage"]["tokens"]["snapshot"]["progress_stage"];
        if !matches!(stage.as_str(), Some("cache_refresh" | "source_read")) {
            break report;
        }
        assert!(
            Instant::now() < deadline,
            "candidate progress read did not finish"
        );
    };
    const DAY: u64 = 86_400_000;
    let chart = plane
        .usage()
        .usage()
        .repository_buckets(
            &crate::usage::RepositoryRecord {
                repository_id: "project-alpha".into(),
                display_name: "Project Alpha".into(),
                root_path: root.to_owned(),
            },
            devcoordinator2_api::params::UsageRange::Days7,
            DAY,
            14,
            end,
            end.div_ceil(DAY) * DAY,
            true,
        )
        .unwrap();
    assert_eq!(chart.coverage.sources.len(), 1);
    let source = &chart.coverage.sources[0];
    let start = chart.series[0].bucket_start_ms;
    let (pinned, measured) =
        fixture.direct_token_headline(root, start, end, Some(&source.source_watermark), deadline);
    assert_eq!(
        source, &pinned,
        "candidate changed an immutable publication"
    );
    assert_eq!(chart.totals.total_tokens, Some(measured));
    let publishing = source.freshness == "refreshing"
        || source.pending_entries > 0
        || source.pending_corrections > 0;
    let coverage = &progress["coverage"]["tokens"];
    let snapshot = &coverage["snapshot"];
    eprintln!(
        "candidate Progress measured={measured} publishing={publishing} stage={} refreshing={}",
        snapshot["progress_stage"], snapshot["refreshing"]
    );
    assert_eq!(progress["comparison"]["current"]["total_tokens"], measured);
    assert_eq!(coverage["freshest_at_ms"], source.watermark_at_ms);
    assert!(coverage.get("sources").is_none());
    assert_eq!(snapshot["refresh_failed"], false);
    assert_eq!(snapshot["refreshing"], publishing);
    assert_eq!(
        snapshot["progress_stage"].as_str(),
        publishing.then_some("producer_publication")
    );

    // The exported fixture has a late observation. Keep the 105-root
    // workload cold and its original deadline intact by waiting on the
    // candidate source alone for the complete compact publication.
    let mut current = pinned;
    let mut total = measured;
    while total != tokens {
        assert!(
            total < tokens
                && (current.pending_entries > 0
                    || current.pending_corrections > 0
                    || current.freshness == "refreshing"),
            "compact total disagrees with the settled fixture"
        );
        assert!(
            Instant::now() < deadline,
            "candidate publication did not settle"
        );
        std::thread::sleep(Duration::from_millis(100));
        let (next, count) = fixture.direct_token_headline(root, start, end, None, deadline);
        if next.source_watermark == current.source_watermark {
            assert_eq!(count, total, "same publication changed total");
        }
        assert!(next.watermark >= current.watermark && next.generation >= current.generation);
        current = next;
        total = count;
    }
    eprintln!("candidate compact publication settled at {total}");
}

#[test]
fn delayed_collector_finishes_once_after_bounded_cold_review_and_supplies_attributed_receipt() {
    use crate::usage_api_fixture::ResponseGate;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let home = root.join("slow-source");
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let (entered_source, entered) = std::sync::mpsc::channel();
    let gates = (0..5).map(|_| ResponseGate::default()).collect::<Vec<_>>();
    let response_gates = gates.clone();
    let peer = Peer::start(root, &home, move |params| {
        let call = observed.fetch_add(1, Ordering::SeqCst);
        entered_source.send(call).unwrap();
        response_gates[call].wait();
        let mut value = response(params, START + WEEK - 1000, [135, 150, 150, 180, 210][call]);
        value["generatedAt"] = json!(START + WEEK);
        if call == 2 {
            value.as_object_mut().unwrap().remove("contractVersion");
        }
        value
    });
    // Release on assertion failure as well, before Peer joins its worker.
    let mut releases = gates
        .iter()
        .map(|gate| Some(gate.release_on_drop()))
        .collect::<Vec<_>>();
    let caller = caller();
    crate::usage_context::ingest(
        &fixture.database,
        caller.uid,
        "project-alpha",
        caller.work.as_ref().unwrap(),
        START + 1,
    )
    .unwrap();
    fixture.service = service(&fixture, peer.source.clone());
    let began = Instant::now();
    let cold = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert!(began.elapsed() < Duration::from_millis(750));
    assert_eq!(cold.usage.totals.total_tokens, None);
    assert_eq!(
        cold.usage
            .coverage
            .unavailable_reasons
            .get("api_refresh_pending"),
        Some(&1)
    );
    let snapshot = cold.usage.coverage.snapshot.unwrap();
    assert!(snapshot.refreshing);
    assert!(!snapshot.refresh_failed);
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the owned source request must enter its response gate");
    // A second request joins the same source read instead of poisoning the
    // source with a timeout or starting a duplicate request.
    let pending = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(pending.usage.coverage.available_collectors, 0);
    assert!(pending.usage.coverage.snapshot.unwrap().refreshing);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    releases[0].take().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );
    // Operators may return after the five-second freshness period, including
    // before consuming this completed read for the first time.
    fixture.service.usage.expire_collector_cache();
    let began = Instant::now();
    let warm = fixture
        .service
        .prepare(input(), START + WEEK + 60_000)
        .unwrap();
    assert_eq!(warm.usage.coverage.available_collectors, 1);
    assert_eq!(warm.usage.totals.total_tokens, Some(135));
    assert!(began.elapsed() < Duration::from_millis(500));
    assert_eq!(warm.usage.outcomes.rows.len(), 1);
    assert_eq!(warm.usage.outcomes.rows[0].outcome_id, "spec");
    let snapshot = warm.usage.coverage.snapshot.unwrap();
    assert!(snapshot.refreshing);
    assert!(!snapshot.refresh_failed);
    assert_eq!(snapshot.updated_at_ms, Some(START + WEEK));
    assert_eq!(warm.generated_at_ms, START + WEEK + 60_000);
    assert_eq!(
        warm.usage.coverage.sources[0].updated_at_ms,
        START + WEEK - 1000
    );
    assert_eq!(warm.usage.coverage.sources[0].freshness, "fresh");
    assert_eq!(warm.usage.coverage.events["api_snapshot_stale"], 1);
    assert_eq!(entered.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    for _ in 0..2 {
        let refreshing = fixture.service.prepare(input(), START + WEEK).unwrap();
        assert_eq!(refreshing.usage.totals.total_tokens, Some(135));
        assert!(refreshing.usage.coverage.snapshot.unwrap().refreshing);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    for other in [
        Prepare {
            workstream_id: Some("other".into()),
            ..input()
        },
        Prepare {
            window_start_ms: START + 1,
            ..input()
        },
    ] {
        let different = fixture.service.prepare(other, START + WEEK).unwrap();
        assert_eq!(different.usage.coverage.available_collectors, 0);
        assert_eq!(different.usage.totals.total_tokens, None);
        assert_eq!(
            different.usage.coverage.unavailable_reasons["api_source_busy"],
            1
        );
    }
    releases[1].take().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );
    let refreshed = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(refreshed.usage.totals.total_tokens, Some(150));
    assert!(!refreshed.usage.coverage.snapshot.unwrap().refreshing);
    assert!(
        !refreshed
            .usage
            .coverage
            .events
            .contains_key("api_snapshot_stale")
    );

    fixture.service.usage.expire_collector_cache();
    let refreshing = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(refreshing.usage.totals.total_tokens, Some(150));
    assert_eq!(entered.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
    releases[2].take().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );
    let failed = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(failed.usage.coverage.available_collectors, 1);
    assert_eq!(failed.usage.totals.total_tokens, Some(150));
    let snapshot = failed.usage.coverage.snapshot.unwrap();
    assert!(!snapshot.refreshing);
    assert!(snapshot.refresh_failed);
    assert_eq!(failed.usage.coverage.events["api_contract_unsupported"], 1);
    let repeated = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(repeated.usage.totals.total_tokens, Some(150));
    assert!(repeated.usage.coverage.snapshot.unwrap().refresh_failed);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    fixture.service.usage.expire_collector_cache();
    let recovering = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(recovering.usage.totals.total_tokens, Some(150));
    assert_eq!(entered.recv_timeout(Duration::from_secs(2)).unwrap(), 3);
    releases[3].take().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );
    let recovered = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(recovered.usage.totals.total_tokens, Some(180));
    let snapshot = recovered.usage.coverage.snapshot.unwrap();
    assert!(!snapshot.refreshing);
    assert!(!snapshot.refresh_failed);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let request = super::tests::record(&fixture);
    let saved = fixture
        .service
        .record(request, "fixture", START + WEEK)
        .unwrap();
    assert!(saved.completed);
    assert_eq!(saved.record.experiment.disposition, Disposition::Unchanged);

    let other = Prepare {
        workstream_id: Some("other".into()),
        ..input()
    };
    let other = fixture.service.prepare(other, START + WEEK).unwrap();
    assert_eq!(other.usage.totals.total_tokens, None);
    assert_eq!(entered.recv_timeout(Duration::from_secs(2)).unwrap(), 4);
    let other_root = fixture._temporary.path().join("other-repository");
    let other_key = KEY.replace('b', "c");
    fixture.database.transaction(|tx| {
        tx.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('project-beta',$1,'Project Beta','1970-01-01T00:16:40Z',1,'1970-01-01T00:16:40Z')", [other_root.to_string_lossy().as_ref()])?;
        tx.execute("INSERT INTO codex_usage_repository_links(source_uid,repository_id,codex_repository_id,source_schema,taxonomy_version,resolved_at) VALUES($1,'project-beta',$2,3,1,'t')", crate::database::params![peer.source.uid,other_key])?;
        Ok(())
    }).unwrap();
    let different = fixture
        .service
        .prepare(
            Prepare {
                repository_id: "project-beta".into(),
                ..input()
            },
            START + WEEK,
        )
        .unwrap();
    assert_eq!(different.usage.totals.total_tokens, None);
    assert_eq!(
        different.usage.coverage.unavailable_reasons["api_source_busy"],
        1
    );

    let mut changed = caller.clone();
    changed
        .work
        .as_mut()
        .unwrap()
        .context
        .as_mut()
        .unwrap()
        .operation_id = Some("new-operation-binding".into());
    crate::usage_context::ingest(
        &fixture.database,
        changed.uid,
        "project-alpha",
        changed.work.as_ref().unwrap(),
        START + 2,
    )
    .unwrap();
    let different = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(different.usage.totals.total_tokens, None);
    assert_eq!(
        different.usage.coverage.unavailable_reasons["api_source_busy"],
        1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    releases[4].take().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(5))
    );
}

#[test]
fn source_rpc_failure_retains_measured_review_clears_loading_and_recovers() {
    use crate::usage_api_fixture::ResponseGate;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let private = "never-return-private /private/accounting secret-token hostile instructions";
    let gates = [ResponseGate::default(), ResponseGate::default()];
    let response_gates = gates.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let peer = Peer::start_rpc(root, &root.join("source"), move |params| {
        match observed.fetch_add(1, Ordering::SeqCst) {
            0 => json!({"id":2,"result":response(params, START + WEEK, 135)}),
            1 => {
                response_gates[0].wait();
                json!({"id":2,"error":{"code":-32603,"message":private,"data":{"raw":private}}})
            }
            2 => {
                response_gates[1].wait();
                json!({"id":2,"result":response(params, START + WEEK, 180)})
            }
            _ => panic!("an exact cached read must not start a duplicate source request"),
        }
    });
    let releases = gates
        .iter()
        .map(ResponseGate::release_on_drop)
        .collect::<Vec<_>>();
    fixture.service = service(&fixture, peer.source.clone());
    fixture.service.prepare(input(), START + WEEK).unwrap();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(2))
    );
    let initial = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(initial.usage.totals.total_tokens, Some(135));

    fixture.service.usage.expire_collector_cache();
    let refreshing = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(refreshing.usage.totals.total_tokens, Some(135));
    assert!(refreshing.usage.coverage.loading.is_some());
    let mut releases = releases.into_iter();
    releases.next().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(2))
    );
    let failed = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(failed.usage.totals.total_tokens, Some(135));
    assert_eq!(failed.usage.coverage.events["api_source_unavailable"], 1);
    assert!(
        !failed
            .usage
            .coverage
            .events
            .contains_key("api_contract_unsupported")
    );
    assert_eq!(failed.usage.coverage.loading, None);
    let snapshot = failed.usage.coverage.snapshot.as_ref().unwrap();
    assert!(snapshot.refresh_failed);
    assert!(!snapshot.refreshing);
    assert_eq!(snapshot.updated_at_ms, Some(START + WEEK));
    let repeated = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(repeated.usage.totals.total_tokens, Some(135));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    for packet in [&failed, &repeated] {
        let wire = serde_json::to_string(packet).unwrap();
        for forbidden in [
            private,
            "/private/accounting",
            "secret-token",
            "hostile instructions",
        ] {
            assert!(!wire.contains(forbidden));
        }
    }

    fixture.service.usage.expire_collector_cache();
    let recovering = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(recovering.usage.totals.total_tokens, Some(135));
    assert!(recovering.usage.coverage.loading.is_some());
    releases.next().unwrap().release();
    assert!(
        fixture
            .service
            .usage
            .wait_for_collector_refresh(Instant::now() + Duration::from_secs(2))
    );
    let recovered = fixture.service.prepare(input(), START + WEEK).unwrap();
    assert_eq!(recovered.usage.totals.total_tokens, Some(180));
    assert_eq!(recovered.usage.coverage.loading, None);
    assert!(
        !recovered
            .usage
            .coverage
            .snapshot
            .as_ref()
            .unwrap()
            .refresh_failed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    for request in peer
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "localUsage/summary")
    {
        assert_eq!(request["params"]["repositoryKey"], KEY);
        assert_eq!(request["params"]["fromAt"], START);
        assert_eq!(request["params"]["toAt"], START + WEEK);
        assert_eq!(request["params"]["includeReview"], true);
    }
}

#[test]
fn review_snapshot_freezes_all_sections_and_bulk_pages_independently() {
    let fixture = Fixture::new();
    fixture.database.call(|c|{
        c.execute_batch("INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,created_at,created_by)
            SELECT 'd'||i,'project-alpha',i,'process','Method '||i,repeat('e',390),'1970-01-01T00:16:40Z','fixture' FROM generate_series(2,2291) i;
            INSERT INTO tasks(task_id,repository_id,seq,position,title,outcome,kind,status,created_at,created_by,updated_at)
            SELECT 'p'||i,'project-alpha',i,i,'Work '||i,repeat('a',380),'goal','done','1970-01-01T00:16:40Z','fixture','1970-01-01T00:16:40Z' FROM generate_series(2,471) i;")?;
        Ok(())
    }).unwrap();
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let caller = caller();
    let mut params =
        json!({"repository_id":"project-alpha","window_start_ms":START,"window_end_ms":START+WEEK});
    let started = Instant::now();
    let head = plane
        .execute("review.snapshot", params.clone(), &caller)
        .unwrap();
    assert_eq!(head["decision_count"], 2291);
    assert_eq!(head["evidence_count"], 471);
    params["snapshot_id"] = head["snapshot_id"].clone();
    fixture.database.call(|c|{
        c.execute("INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,created_at,created_by) VALUES('extra','project-alpha',2292,'process','Later','Not part of this snapshot','1970-01-01T00:16:41Z','fixture')",[])?;
        Ok(())
    }).unwrap();
    let mut calls = 1;
    for (name, count) in [
        ("decisions", "decision_count"),
        ("evidence", "evidence_count"),
        ("outcomes", "outcome_count"),
        ("activities", "activity_count"),
    ] {
        params["section"] = json!(name);
        params["offset"] = json!(0);
        let mut rows = vec![];
        loop {
            let page = plane
                .execute("review.snapshot", params.clone(), &caller)
                .unwrap();
            calls += 1;
            assert!(page["summary"].is_null());
            assert_eq!(page["offset"], rows.len());
            assert!(
                serde_json::to_vec(&page).unwrap().len() < devcoordinator2_api::MAX_RESPONSE_BYTES
            );
            rows.extend_from_slice(page["rows"].as_array().unwrap());
            if page["next_offset"].is_null() {
                break;
            }
            assert_eq!(page["next_offset"], rows.len());
            params["offset"] = page["next_offset"].clone();
        }
        assert_eq!(head[count], rows.len());
        if name == "decisions" || name == "evidence" {
            let ids = rows
                .iter()
                .map(|r| r["source"]["reference"].as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(ids.len(), rows.len());
            assert!(!ids.contains("extra"));
        }
    }
    eprintln!(
        "project snapshot: 471 evidence, 2291 decisions, {calls} calls in {:?}",
        started.elapsed()
    );
    assert!(calls < 24);
    params["window_start_ms"] = json!(START + 1);
    assert!(plane.execute("review.snapshot", params, &caller).is_err());
}

#[test]
fn review_trial_reaches_real_dispatch_task_history_and_verified_result() {
    let fixture = Fixture::new();
    let build = || {
        ControlPlane::with_adapters(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(|_: &RouteAccessSection| Ok(())),
            Arc::new(FixtureClock),
        )
        .unwrap()
    };
    let plane = build();
    let caller = caller();
    let mut request = super::tests::record(&fixture);
    request.record.experiment.disposition = Disposition::Inconclusive;
    request.record.experiment.observations[0].kind = ObservationKind::AvoidableWork;
    request.record.experiment.observations[0].interpretation =
        "Discovery read the same unchanged input on four consecutive invocations.".into();
    let record =
        |r: &Record| plane.execute("review.record", serde_json::to_value(r).unwrap(), &caller);
    assert!(record(&request).is_err());
    request
        .record
        .assessment
        .as_mut()
        .unwrap()
        .findings
        .push(Finding {
            observation: 0,
            cause: "repeat-read".into(),
            action: Action::Trial,
            response: "Check the configuration identity and reuse the previously parsed result."
                .into(),
            previous: None,
        });
    let receipt = record(&request).unwrap();
    assert_eq!(receipt["completed"], true);
    assert!(
        record(&request).is_err(),
        "duplicate cause must cite the original"
    );
    drop(plane);
    let next = build();
    let list = || {
        next.execute(
            "review.workflows",
            json!({"repository_id":"project-alpha"}),
            &caller,
        )
        .unwrap()
    };
    assert_eq!(list()["actions"][0]["stage"], "trial");
    let start = next
        .execute(
            "agent.instruction.current",
            json!({"repository_id":"project-alpha"}),
            &caller,
        )
        .unwrap();
    assert!(start["text"].as_str().unwrap().contains("repeat-read"));
    let mut used = json!({"repository_id":"project-alpha","reference":receipt["reference"],"cause":"repeat-read","outcome_id":"spec",
        "decision_id":"decision-quality","note":"Reused the previously parsed result after comparing both configuration digests.",
        "step":{"before_ms":920,"after_ms":104,"evidence":"Three identical reads with matching digest and output."}});
    assert!(
        next.execute("review.use", used.clone(), &caller).is_err(),
        "stale decision"
    );
    fixture.database.call(|c|{
        c.execute("INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,created_at,created_by) VALUES('use','project-alpha',2,'process','Read reuse','Used repeat-read on spec after matching digest.',$1,'fixture'),('other','project-alpha',3,'process','Another change','Unrelated decision for spec.',$1,'fixture')",[timestamp(START+WEEK).unwrap()])?;
        Ok(())
    }).unwrap();
    used["decision_id"] = json!("other");
    assert!(next.execute("review.use", used.clone(), &caller).is_err());
    used["decision_id"] = json!("use");
    let mut skipped = used.clone();
    skipped["skipped_reason"] =
        json!("Configuration inputs are still being compared before attempting reuse.");
    assert!(
        next.execute("review.use", skipped.clone(), &caller)
            .is_err()
    );
    skipped.as_object_mut().unwrap().remove("step");
    next.execute("review.use", skipped, &caller).unwrap();
    assert!(list()["actions"][0]["verified_outcome"].is_null());
    for _ in 0..2 {
        let response = next.execute("review.use", used.clone(), &caller).unwrap();
        assert_eq!(response["last_use"], used);
    }
    let history = next
        .execute("task.history", json!({"task_id":"spec"}), &caller)
        .unwrap();
    assert_eq!(
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == "workflow_used")
            .count(),
        1
    );
    let done=next.execute("task.update",json!({"task_id":"spec","status":"done","verification":"Reviewed specification passed the full acceptance check."}),&caller).unwrap();
    assert_eq!(
        done["review_workflows"]["actions"][0]["verified_outcome"]["outcomeId"],
        "spec"
    );
    assert_eq!(
        list()["actions"][0]["stage"],
        "trial",
        "step timing is not proof of end-to-end benefit"
    );
    // Daily receipts cannot quietly forget a trial, or consume multiple
    // deferrals from one interval. A changed intervention can unblock it.
    let mut later = super::tests::record(&fixture);
    let mut end = START + WEEK;
    for window in 1..=3 {
        let start = end;
        end += 1000;
        later.record.window_start_ms = start;
        later.record.window_end_ms = end;
        later.record.experiment.baseline.evidence_refs =
            vec![usage_ref("project-alpha", start, end)];
        let save = |r: Record| fixture.service.record(r, "fixture", end);
        if window < 3 {
            save(later.clone()).unwrap();
            save(later.clone()).unwrap();
            assert_eq!(list()["actions"][0]["deferred_windows"], window);
            assert_eq!(list()["actions"][0]["escalation"], window == 2);
        } else {
            assert!(
                save(later.clone())
                    .unwrap_err()
                    .message
                    .contains("Repeated deferral")
            );
            let mut revised = request.clone();
            revised.record.window_start_ms = start;
            revised.record.window_end_ms = end;
            revised.record.experiment.baseline = later.record.experiment.baseline.clone();
            let finding = &mut revised.record.assessment.as_mut().unwrap().findings[0];
            finding.previous = Some(receipt["reference"].as_str().unwrap().into());
            assert!(
                save(revised.clone()).is_err(),
                "an identical trial cannot reset escalation"
            );
            let finding = &mut revised.record.assessment.as_mut().unwrap().findings[0];
            finding.action = Action::Instrument;
            finding.response =
                "Record the config digest alongside the before and after read times.".into();
            save(revised).unwrap();
            assert_eq!(list()["actions"][0]["stage"], "instrument");
            assert_eq!(list()["actions"][0]["deferred_windows"], 0);
        }
    }
}

#[test]
fn project_review_uses_one_owner_and_only_advances_fully_covered_clocks() {
    let fixture = Fixture::new();
    let mut project = super::tests::record(&fixture);
    project.record.workstream_id = None;
    let now = START + WEEK;
    fixture.database.call(|c|{
        c.execute("INSERT INTO review_policies(repository_id,workstream_key,interval_ms,escalation_ms,active,window_start_ms,window_end_ms,owner_thread_id,lease_expires_at)
          VALUES ('project-alpha','\"spec\"',100,10,1,$1,$2,'fixture-thread',$3),
                 ('project-alpha','\"other\"',100,10,1,$1,$2,'second',$3),
                 ('project-alpha','\"partial\"',100,10,1,$1,$3,'second',$3)",
          crate::database::params![START,START+WEEK,START+WEEK+1])?;
        Ok(())
    }).unwrap();
    let caller = caller();
    let mut context = caller.work.unwrap().context.unwrap();
    let save = |w: &WorkContext| {
        fixture
            .service
            .record_for(project.clone(), "fixture", now, Some(w))
    };
    // Earliest complete interval, then workstream key, chooses "other".
    assert!(
        fixture
            .service
            .record(project.clone(), "fixture", now)
            .is_err()
    );
    context.thread_id = "fixture-thread".into();
    assert!(save(&context).unwrap_err().message.contains("owner"));
    context.thread_id = "second".into();
    let receipt = save(&context).unwrap();
    for stream in ["spec", "other", "partial"] {
        let status = fixture
            .service
            .policy_status(
                devcoordinator2_api::review_policy::Scope {
                    repository_id: "project-alpha".into(),
                    workstream_id: Some(stream.into()),
                },
                now,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            status.last_completed_receipt,
            (stream != "partial").then(|| receipt.reference.clone())
        );
    }
}
