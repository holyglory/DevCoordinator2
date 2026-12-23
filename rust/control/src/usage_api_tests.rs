use super::*;
use crate::usage_api_fixture::{KEY, MovingClock, capability, response};

impl crate::automation_test_support::Fixture {
    // Read the candidate's compact projection directly. The rich summary
    // can include journal entries beyond this published frontier.
    pub(crate) fn direct_token_headline(
        &self,
        path: &Path,
        start: u64,
        end: u64,
        expected_snapshot: Option<&str>,
        deadline: Instant,
    ) -> (UsageSourceSnapshot, u64) {
        let source = &self.config.codex_usage_sources[0];
        let key = repository_identity(source, path, deadline).unwrap();
        let (summary, _) = CollectorApi::default()
            .fetch(
                source,
                SummaryQuery {
                    repository: Some(&key),
                    worktree_keys: None,
                    include_unassigned: true,
                    workstream: None,
                    bindings: &[],
                    start,
                    end,
                    projection: QueryProjection::Headline,
                    require_headline: true,
                    expected_snapshot,
                },
                |_| false,
                deadline,
            )
            .unwrap();
        let mut totals = summary
            .report
            .provider_tokens
            .iter()
            .filter(|row| row.category == "total_tokens");
        let total = totals.next().unwrap();
        assert!(totals.next().is_none());
        assert_eq!(total.exact_tokens, Some(total.measured_tokens));
        let snapshot = summary
            .source_report(Some(&key), TokenBuckets::Aggregate, None, true)
            .source_snapshot
            .unwrap();
        (snapshot, u64::try_from(total.measured_tokens).unwrap())
    }

    // Read the producer before any Coordinator aggregation. Use the same
    // authenticated transport, explicit bindings and immutable snapshot as
    // the real review, bypassing the consumer's cache and projection.
    pub(crate) fn direct_usage_summary(
        &self,
        path: &Path,
        scope: &devcoordinator2_api::review::Prepare,
        snapshot: &str,
    ) -> (Value, bool) {
        let source = &self.config.codex_usage_sources[0];
        let deadline = Instant::now() + Duration::from_secs(15);
        let key = repository_identity(source, path, deadline).unwrap();
        let contexts = crate::usage_context::read(
            &self.database,
            source.uid,
            &scope.repository_id,
            scope.window_start_ms,
            scope.window_end_ms,
        )
        .unwrap();
        assert!(!contexts.truncated && contexts.rejected == 0);
        assert_eq!(contexts.bindings.len(), 1);
        let (mut socket, capabilities) = connect(source, deadline).unwrap();
        let summary = exchange(
            &mut socket,
            2,
            "localUsage/summary",
            json!({
                "contractVersion": 1, "repositoryKey": key, "worktreeKeys": null,
                "includeUnassigned": true, "workstreamId": scope.workstream_id,
                "fromAt": scope.window_start_ms, "toAt": scope.window_end_ms,
                "includeReview": true, "workContextBindings": contexts.bindings,
                "expectedSnapshot": snapshot
            }),
            deadline,
        )
        .unwrap();
        assert_eq!(summary["snapshot"]["sourceWatermark"], snapshot);
        assert_eq!(summary["report"]["scope"]["id"], key);
        assert_eq!(
            summary["report"]["timeRange"]["startMs"],
            scope.window_start_ms
        );
        assert_eq!(summary["report"]["timeRange"]["endMs"], scope.window_end_ms);
        // Use the producer's handshake, independent of the consumer's verdict.
        (summary, capabilities.worktrees)
    }
}

fn expire_completed_summaries(api: &CollectorApi) {
    // Fair-admission tests age a completed observation while keeping an
    // actively polled cold hint current. The full expire() test seam ages
    // all cache state, including abandoned hints and failed-read backoffs.
    for entry in api.0.0.lock().unwrap().entries.values_mut() {
        entry.loaded = Instant::now() - FRESH_FOR;
    }
}

fn observe_cold_waiter(api: &CollectorApi, deadline: Instant) -> bool {
    let (state, changed) = &*api.0;
    let state = state.lock().unwrap();
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return false;
    };
    let (state, _) = changed
        .wait_timeout_while(state, remaining, |state| state.cold_waiters.is_empty())
        .unwrap();
    !state.cold_waiters.is_empty()
}

#[test]
fn cold_occupied_source_wakes_and_consumes_requested_exact_query() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            if params["fromAt"] == 0 {
                response_gate.wait();
            }
            response(params, 20, if params["fromAt"] == 0 { 270 } else { 135 })
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            0,
            20,
            Instant::now() + Duration::from_millis(30)
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    let started = Instant::now();
    let requested = std::thread::scope(|scope| {
        let pending = scope.spawn(|| {
            api.summary(
                &peer.source,
                Some(KEY),
                None,
                true,
                10,
                20,
                started + API_BUDGET,
            )
        });
        assert!(observe_cold_waiter(
            &api,
            Instant::now() + Duration::from_secs(1)
        ));
        release.release();
        pending.join().unwrap()
    });
    assert!(started.elapsed() < Duration::from_millis(800));
    let requested =
        requested.expect("a queued fast read must be consumed in the same bounded continuation");
    assert_eq!(requested.report.provider_tokens[0].measured_tokens, 135);
    assert_eq!(requested.report.time_range.as_ref().unwrap().start_ms, 10);
    let summaries = peer
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "localUsage/summary")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 2, "one owned source read per exact query");
    assert_eq!(summaries[0]["params"]["fromAt"], 0);
    assert_eq!(summaries[1]["params"]["fromAt"], 10);
    assert_eq!(summaries[1]["params"]["toAt"], 20);
}

fn check_negotiated_revalidation(
    api: &CollectorApi,
    source: &CodexUsageSource,
    occupied: QueryProjection,
    saved_key: &str,
) {
    let read = |projection, key: &str, from| {
        let deadline = Instant::now() + Duration::from_millis(50);
        match projection {
            QueryProjection::Rich => api.summary(source, Some(key), None, true, from, 20, deadline),
            QueryProjection::Headline => {
                api.summary_headline(source, Some(key), None, true, from, 20, deadline)
            }
        }
    };
    // A cold query waits behind the held read. It must not also block
    // revalidation of a different query on the free, negotiated lane.
    assert_eq!(
        read(occupied, KEY, 0).err().as_deref(),
        Some("api_source_busy")
    );
    expire_completed_summaries(api);
    let free = match occupied {
        QueryProjection::Rich => QueryProjection::Headline,
        QueryProjection::Headline => QueryProjection::Rich,
    };
    let saved = read(free, saved_key, 10).unwrap();
    assert_ne!(saved.refresh_reason.as_deref(), Some("api_source_busy"));
}

#[test]
fn negotiated_headline_can_cross_repository_while_rich_read_is_occupied() {
    use crate::usage_api_fixture::{Peer, ResponseGate, headline_response};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let rich_key = KEY.to_owned();
    let response_key = rich_key.clone();
    let headline_key = "repo_cccccccccccccccccccccccccccccccccccccccc".to_owned();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let peer = Peer::with_capability_concurrent(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        move |params| {
            if params["repositoryKey"].as_str() == Some(response_key.as_str())
                && params["includeReview"] == true
            {
                response_gate.wait();
                response(params, 20, 135)
            } else {
                headline_response(params, 20)
            }
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_millis(50),
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1)
        && !peer.requests.lock().unwrap().iter().any(|request| {
            request["method"] == "localUsage/summary"
                && request["params"]["includeReview"] == true
                && request["params"]["repositoryKey"] == rich_key
        })
    {
        std::thread::yield_now();
    }
    assert!(
        peer.requests.lock().unwrap().iter().any(|request| {
            request["method"] == "localUsage/summary" && request["params"]["includeReview"] == true
        }),
        "the rich source read must be occupying the source before the switch"
    );
    let began = Instant::now();
    let headline = api.summary_headline(
        &peer.source,
        Some(&headline_key),
        None,
        true,
        10,
        20,
        Instant::now() + API_BUDGET,
    );
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "a compact repository switch must not inherit the rich read latency"
    );
    let headline = headline.expect("negotiated compact reads have an independent bounded lane");
    assert_eq!(
        headline
            .report
            .provider_tokens
            .iter()
            .find(|token| token.category == "total_tokens")
            .map(|token| token.measured_tokens),
        Some(120)
    );
    check_negotiated_revalidation(&api, &peer.source, QueryProjection::Rich, &headline_key);
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    let summaries = peer
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "localUsage/summary")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        summaries.len(),
        3,
        "one rich read, one compact read and its refresh"
    );
    assert_eq!(summaries[0]["params"]["includeReview"], true);
    assert_eq!(summaries[1]["params"]["includeReview"], false);
    assert_eq!(summaries[1]["params"]["repositoryKey"], headline_key);
    assert_eq!(summaries[2]["params"], summaries[1]["params"]);
}

#[test]
fn negotiated_rich_read_can_follow_an_occupied_headline_lane() {
    use crate::usage_api_fixture::{Peer, ResponseGate, headline_response};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let peer = Peer::with_capability_concurrent(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        move |params| {
            if params["repositoryKey"] == KEY && params["includeReview"] == false {
                response_gate.wait();
                headline_response(params, 20)
            } else {
                response(params, 20, 135)
            }
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    assert_eq!(
        api.summary_headline(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_millis(50),
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1)
        && !peer.requests.lock().unwrap().iter().any(|request| {
            request["method"] == "localUsage/summary" && request["params"]["includeReview"] == false
        })
    {
        std::thread::yield_now();
    }
    let rich = api.summary(
        &peer.source,
        Some("repo_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"),
        None,
        true,
        10,
        20,
        Instant::now() + API_BUDGET,
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        rich.is_ok(),
        "a negotiated rich read can use the second bounded lane"
    );
    check_negotiated_revalidation(
        &api,
        &peer.source,
        QueryProjection::Headline,
        "repo_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    );
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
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
    assert_eq!(summaries[1]["params"]["includeReview"], true);
    assert_eq!(summaries[2]["params"], summaries[1]["params"]);
}

#[test]
fn unnegotiated_headline_stays_on_the_single_heavy_lane() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(false);
    let peer = Peer::with_capability_concurrent(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        move |params| {
            if params["includeReview"] == true && params["repositoryKey"] == KEY {
                response_gate.wait();
            }
            response(params, 20, 135)
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_millis(50),
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    let began = Instant::now();
    let pending = api.summary_headline(
        &peer.source,
        Some("repo_dddddddddddddddddddddddddddddddddddddddd"),
        None,
        true,
        10,
        20,
        Instant::now() + API_BUDGET,
    );
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(pending.err().as_deref(), Some("api_source_busy"));
    assert_eq!(
        peer.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "localUsage/summary")
            .count(),
        1,
        "an unnegotiated headline cannot launch a second rich read"
    );
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    expire_completed_summaries(&api);
    let stale = api
        .summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + API_BUDGET,
        )
        .unwrap();
    assert_eq!(
        stale.refresh_reason.as_deref(),
        Some("api_source_busy"),
        "single-lane producers must still prioritize a waiting cold fallback"
    );
    let fallback = api
        .summary_headline(
            &peer.source,
            Some("repo_dddddddddddddddddddddddddddddddddddddddd"),
            None,
            true,
            10,
            20,
            Instant::now() + API_BUDGET,
        )
        .unwrap();
    assert!(
        fallback.review.is_some(),
        "old producers use rich fallback after the lane clears"
    );
    assert_eq!(
        peer.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "localUsage/summary")
            .count(),
        2
    );
}

#[test]
fn cold_wait_budget_does_not_delay_cached_data_or_cancel_owned_source() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            if params["fromAt"] == 0 {
                response_gate.wait();
            }
            response(params, 20, 135)
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    api.summary(
        &peer.source,
        Some(KEY),
        None,
        true,
        10,
        20,
        Instant::now() + API_BUDGET,
    )
    .unwrap();
    expire_completed_summaries(&api);
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            0,
            20,
            Instant::now() + Duration::from_millis(30)
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    let began = Instant::now();
    let saved = api
        .summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            began + API_BUDGET,
        )
        .unwrap();
    assert_eq!(saved.report.provider_tokens[0].measured_tokens, 135);
    assert!(
        began.elapsed() < Duration::from_millis(100),
        "saved measurements must return without joining an occupied source"
    );
    let began = Instant::now();
    let pending = api.summary(
        &peer.source,
        Some(KEY),
        None,
        true,
        11,
        20,
        began + Duration::from_millis(80),
    );
    assert!(
        began.elapsed() < Duration::from_millis(250),
        "waiting for admission must not reset the supplied foreground budget"
    );
    assert_eq!(pending.err().as_deref(), Some("api_source_busy"));
    assert!(
        !api.wait_until_idle(Instant::now() + Duration::from_millis(1)),
        "ending one foreground wait must not cancel an owned producer read"
    );
    assert!(
        !peer
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request["params"]["fromAt"] == 11)
    );
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    let ready = api
        .summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            11,
            20,
            Instant::now() + API_BUDGET,
        )
        .unwrap();
    assert_eq!(ready.report.provider_tokens[0].measured_tokens, 135);
    let ready_again = api
        .summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            11,
            20,
            Instant::now() + API_BUDGET,
        )
        .unwrap();
    assert_eq!(ready_again.report.provider_tokens[0].measured_tokens, 135);
    assert_eq!(
        peer.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["params"]["fromAt"] == 11)
            .count(),
        1
    );
}

#[test]
fn queued_same_query_waiters_share_success_and_fixed_source_errors() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    for source_error in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let gate = ResponseGate::default();
        let response_gate = gate.clone();
        let peer = Peer::start_rpc(
            directory.path(),
            &directory.path().join("home"),
            move |params| {
                if params["fromAt"] == 0 {
                    response_gate.wait();
                }
                if params["fromAt"] == 10 && source_error {
                    json!({"id":2,"error":{"code":-32603,"message":"private fixture detail"}})
                } else {
                    json!({"id":2,"result":response(params, 20, 135)})
                }
            },
        );
        let release = gate.release_on_drop();
        let api = CollectorApi::default();
        let _ = api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            0,
            20,
            Instant::now() + Duration::from_millis(30),
        );
        let barrier = std::sync::Barrier::new(3);
        let results = std::thread::scope(|scope| {
            let read = || {
                barrier.wait();
                api.summary(
                    &peer.source,
                    Some(KEY),
                    None,
                    true,
                    10,
                    20,
                    Instant::now() + API_BUDGET,
                )
            };
            let first = scope.spawn(read);
            let second = scope.spawn(read);
            barrier.wait();
            assert!(observe_cold_waiter(
                &api,
                Instant::now() + Duration::from_secs(1)
            ));
            release.release();
            [first.join().unwrap(), second.join().unwrap()]
        });
        for result in results {
            if source_error {
                assert_eq!(result.err().as_deref(), Some("api_source_unavailable"));
            } else {
                assert_eq!(
                    result.unwrap().report.provider_tokens[0].measured_tokens,
                    135
                );
            }
        }
        assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
        assert!(
            api.loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
                .is_none()
        );
        assert_eq!(
            peer.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request["params"]["fromAt"] == 10)
                .count(),
            1,
            "waking concurrent foreground requests cannot duplicate a producer job"
        );
    }
}

#[test]
fn repository_continuations_wake_after_short_occupied_source() {
    use crate::automation_test_support::{Fixture, FixtureClock, START, WEEK};
    use crate::usage_api_fixture::{Peer, ResponseGate};
    for surface in ["performance", "usage"] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let gate = ResponseGate::default();
        let response_gate = gate.clone();
        let peer = Peer::start(root, &root.join("source"), move |params| {
            if params["fromAt"] == 0 {
                response_gate.wait();
            }
            response(params, START + WEEK, 135)
        });
        let release = gate.release_on_drop();
        fixture.config.codex_usage_sources = vec![peer.source.clone()];
        let usage = UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
            Arc::new(FixtureClock),
        );
        let repository = RepositoryRecord {
            repository_id: "project-alpha".into(),
            display_name: "Project Alpha".into(),
            root_path: fixture.repository.clone(),
        };
        // Simulate a request whose checkout moved before the lookup finished.
        // A refused write must leave the next reader with no confirmed link.
        let obsolete = RepositoryRecord {
            root_path: root.join("before-move"),
            ..repository.clone()
        };
        for (resolve, expected) in [(true, "mapping_unavailable"), (false, "mapping_pending")] {
            let error = usage
                .usage
                .repository_key(&peer.source, &obsolete, START + WEEK, resolve)
                .unwrap_err();
            assert_eq!(error.message, expected);
        }
        usage
            .usage
            .repository_key(&peer.source, &repository, START + WEEK, true)
            .unwrap();
        let api = usage.usage.api.clone();
        assert_eq!(
            api.summary(
                &peer.source,
                Some(KEY),
                None,
                true,
                0,
                START + WEEK,
                Instant::now() + Duration::from_millis(30)
            )
            .err()
            .as_deref(),
            Some("api_refresh_pending")
        );
        let reviews = crate::review::ReviewService::new(fixture.database.clone(), usage.clone());
        let started = Instant::now();
        let measured = std::thread::scope(|scope| {
            let request = scope.spawn(|| {
                if surface == "performance" {
                    reviews
                        .performance_overview(
                            devcoordinator2_api::performance::Overview {
                                repository_id: repository.repository_id.clone(),
                                window_start_ms: START,
                                window_end_ms: START + WEEK,
                                outcome_cursor: None,
                                outcome_limit: Some(5),
                                totals_only: false,
                                wait_for_refresh: true,
                            },
                            START + WEEK,
                        )
                        .unwrap()
                        .total_tokens
                        .measured
                } else {
                    usage
                        .repository(devcoordinator2_api::params::UsageRepository {
                            repository_id: repository.repository_id.clone(),
                            range: UsageRange::Hours24,
                            worktree_ids: None,
                            include_unassigned: true,
                            wait_for_refresh: true,
                        })
                        .unwrap()
                        .totals
                        .total_tokens
                        .unwrap_or(0)
                }
            });
            assert!(observe_cold_waiter(
                &api,
                Instant::now() + Duration::from_secs(1)
            ));
            release.release();
            request.join().unwrap()
        });
        assert_eq!(
            measured, 135,
            "{surface} must consume its queued source completion before returning pending"
        );
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "{surface} exceeded the bounded foreground continuation"
        );
        assert!(usage.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
        assert!(
            usage
                .usage
                .cache
                .wait_until_idle(Instant::now() + Duration::from_secs(2))
        );
        let summaries = peer
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "localUsage/summary")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            summaries.len(),
            2,
            "{surface} must not duplicate the producer read"
        );
        assert_eq!(summaries[1]["params"]["toAt"], START + WEEK);
        assert_eq!(summaries[1]["params"]["repositoryKey"], KEY);
    }
}

#[test]
fn api_contract_requires_negotiation_and_complete_consistent_fresh_metadata() {
    validate_capability(&json!({"localUsageAccounting":capability()})).unwrap();
    assert!(validate_capability(&json!({})).is_err());
    let mut cap = capability();
    cap["version"] = json!(2);
    assert!(validate_capability(&json!({"localUsageAccounting":cap})).is_err());
    let params = json!({"repositoryKey":KEY,"fromAt":10,"toAt":20});
    let value = response(&params, 20, 135);
    let summary: Summary = serde_json::from_value(value.clone()).unwrap();
    validate(&summary, Some(KEY), 10, 20).unwrap();
    let mut later_response = value.clone();
    later_response["generatedAt"] = json!(21);
    let later: Summary = serde_json::from_value(later_response).unwrap();
    validate(&later, Some(KEY), 10, 20).unwrap();
    assert_eq!(later.snapshot.as_ref().unwrap().generated_at, 20);
    assert_eq!(
        later
            .source_report(Some(KEY), TokenBuckets::Aggregate, None, true)
            .source_snapshot
            .unwrap()
            .generated_at_ms,
        20
    );
    assert_eq!(
        summary.snapshot.as_ref().unwrap().journal_watermark,
        Some(10)
    );
    for field in [
        "sourceWatermark",
        "generation",
        "journalWatermark",
        "watermarkAtMs",
        "updatedAtMs",
        "pendingEntries",
        "pendingCorrections",
    ] {
        let mut missing = value.clone();
        missing["snapshot"].as_object_mut().unwrap().remove(field);
        let summary: Summary = serde_json::from_value(missing).unwrap();
        assert_eq!(
            validate(&summary, Some(KEY), 10, 20).unwrap_err(),
            "api_contract_unsupported",
            "{field}"
        );
    }
    for (field, bad) in [
        ("journalWatermark", json!(9)),
        ("generatedAt", json!(21)),
        ("updatedAtMs", json!(21)),
        ("generation", json!(0)),
    ] {
        let mut inconsistent = value.clone();
        inconsistent["snapshot"][field] = bad;
        let summary: Summary = serde_json::from_value(inconsistent).unwrap();
        assert_eq!(
            validate(&summary, Some(KEY), 10, 20).unwrap_err(),
            "api_snapshot_inconsistent",
            "{field}"
        );
    }
    let source_cost = json!({
        "basis":"api_equivalent","currency":"USD","status":"partial","processingTier":"standard",
        "estimatedUsdMicros":2,"inputUsdMicros":2,"cachedInputUsdMicros":0,"cacheWriteUsdMicros":0,"outputUsdMicros":0,
        "inputTokens":135,"uncachedInputTokens":135,"cachedInputTokens":0,"cacheWriteTokens":0,"outputTokens":0,"reasoningTokens":0,
        "providerTotalTokens":135,"pricedObservations":1,"unknownObservations":1,"rateCardRefs":["fixture-standard"]
    });
    let mut mixed_source_cost = source_cost.clone();
    mixed_source_cost["processingTier"] = json!("mixed");
    let mut mixed = value.clone();
    mixed["report"]["cost"] = mixed_source_cost;
    let mixed_summary: Summary = serde_json::from_value(mixed).unwrap();
    validate(&mixed_summary, Some(KEY), 10, 20).unwrap();
    let mut priced = value.clone();
    priced["report"]["cost"] = source_cost.clone();
    priced["report"]["cost"]["status"] = json!("complete");
    priced["report"]["cost"]["unknownObservations"] = json!(0);
    let complete: Summary = serde_json::from_value(priced.clone()).unwrap();
    validate(&complete, Some(KEY), 10, 20).unwrap();
    let standard = complete.report.cost.as_ref().unwrap().usage_cost();
    // Older reports could have a small rounding difference. Preserve the
    // report but do not claim a saving using that difference.
    let mut legacy = priced.clone();
    legacy["report"]["cost"]["estimatedUsdMicros"] = json!(3);
    let legacy: Summary = serde_json::from_value(legacy).unwrap();
    validate(&legacy, Some(KEY), 10, 20).unwrap();
    let legacy_price = legacy.report.cost.unwrap().usage_cost();
    assert_eq!(legacy_price.estimated_usd_micros, Some(3));
    assert_eq!(legacy_price.comparable_api_cost(), None);
    for tier in ["fast", "flex", "batch", "ultrafast"] {
        let mut alternate = priced.clone();
        alternate["report"]["cost"]["processingTier"] = json!(tier);
        let alternate: Summary = serde_json::from_value(alternate).unwrap();
        validate(&alternate, Some(KEY), 10, 20).unwrap();
        let price = alternate.report.cost.unwrap().usage_cost();
        assert_eq!(price.comparable_api_cost(), Some(2));
        assert_eq!(
            merge_costs(std::slice::from_ref(&price), false).processing_tier,
            tier
        );
        assert_eq!(
            merge_costs(&[price, standard.clone()], false).processing_tier,
            "mixed"
        );
    }
    let mut missing = priced.clone();
    missing["report"]["cost"]["cacheWriteUnknownObservations"] = json!(1);
    missing["report"]["cost"]["unknownTokens"] = json!(25);
    let missing: Summary = serde_json::from_value(missing).unwrap();
    validate(&missing, Some(KEY), 10, 20).unwrap();
    let subtotal = missing.report.cost.unwrap().usage_cost();
    assert_eq!(subtotal.unknown_tokens, 25);
    assert_eq!(subtotal.estimated_usd_micros, Some(2));
    assert_eq!(subtotal.status, "partial");
    assert_eq!(subtotal.cache_write_tokens, None);
    assert_eq!(subtotal.uncached_input_tokens, None);
    assert_eq!(subtotal.comparable_api_cost(), None);
    for (field, bad) in [
        ("inputTokens", 134),
        ("cachedInputTokens", 4),
        ("cacheWriteTokens", 4),
        ("outputTokens", 1),
        ("reasoningTokens", 1),
    ] {
        let mut mismatch = priced.clone();
        mismatch["report"]["cost"][field] = json!(bad);
        // A self-consistent price with the same provider total still has to
        // agree with the reported read, write and output quantities.
        if matches!(field, "cachedInputTokens" | "cacheWriteTokens") {
            mismatch["report"]["cost"]["uncachedInputTokens"] = json!(131);
        }
        let mismatch: Summary = serde_json::from_value(mismatch).unwrap();
        assert_eq!(
            validate(&mismatch, Some(KEY), 10, 20).unwrap_err(),
            "api_contract_unsupported",
            "{field}"
        );
    }
    let empty = crate::usage_api_fixture::empty_response(
        &json!({"repositoryKey":KEY,"fromAt":0,"toAt":20}),
        20,
    );
    for (field, bad) in [
        ("status", json!("complete")),
        ("status", json!("partial")),
        ("processingTier", json!("unsupported")),
        ("pricedObservations", json!(1)),
        ("rateCardRefs", json!(["fixture-standard"])),
        ("estimatedUsdMicros", json!(0)),
        ("inputUsdMicros", json!(0)),
        ("cachedInputUsdMicros", json!(0)),
        ("cacheWriteUsdMicros", json!(0)),
        ("outputUsdMicros", json!(0)),
        ("reasoningUsdMicros", json!(1)),
        (
            "reasoningUsdMicros",
            json!({"exact":null,"measured":0,"unknown":1}),
        ),
    ] {
        let mut malformed = empty.clone();
        malformed["report"]["cost"][field] = bad;
        if let Ok(summary) = serde_json::from_value::<Summary>(malformed) {
            assert_eq!(
                validate(&summary, Some(KEY), 0, 20).unwrap_err(),
                "api_contract_unsupported",
                "{field}"
            );
        }
    }
    let review_cost = serde_json::to_value(UsageCost {
        status: "partial".into(),
        basis: "api_equivalent".into(),
        currency: "USD".into(),
        estimated_usd_micros: Some(2),
        input_usd_micros: Some(2),
        cached_input_usd_micros: Some(0),
        cache_write_usd_micros: Some(0),
        output_usd_micros: Some(0),
        unknown_observations: Some(1),
        ..Default::default()
    })
    .unwrap();
    let outside_u64: Value = serde_json::from_str("18446744073709551616").unwrap();
    for (name, component, status, cached) in [
        (
            "missing exact",
            json!({"measured":0,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "missing measured",
            json!({"exact":0,"unknown":0}),
            "partial",
            json!(0),
        ),
        (
            "missing unknown",
            json!({"measured":0,"exact":0}),
            "partial",
            json!(0),
        ),
        (
            "extra key",
            json!({"measured":0,"exact":null,"unknown":1,"private_detail":"fixture-private-value"}),
            "partial",
            json!(0),
        ),
        ("negative scalar", json!(-1), "partial", json!(0)),
        ("fractional scalar", json!(1.5), "partial", json!(0)),
        (
            "negative measured",
            json!({"measured":-1,"exact":null,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "fractional measured",
            json!({"measured":1.5,"exact":null,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "boolean measured",
            json!({"measured":true,"exact":null,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "mismatched exact",
            json!({"measured":2,"exact":1,"unknown":0}),
            "partial",
            json!(0),
        ),
        (
            "unknown exact",
            json!({"measured":2,"exact":2,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "negative unknown",
            json!({"measured":2,"exact":null,"unknown":-1}),
            "partial",
            json!(0),
        ),
        (
            "missing cost uncertainty",
            json!({"measured":2,"exact":null,"unknown":1}),
            "complete",
            json!(0),
        ),
        (
            "unsupported cost status",
            json!({"measured":2,"exact":null,"unknown":1}),
            "unknown",
            json!(0),
        ),
        ("overflow scalar", outside_u64.clone(), "partial", json!(0)),
        (
            "overflow measured",
            json!({"measured":outside_u64,"exact":null,"unknown":1}),
            "partial",
            json!(0),
        ),
        (
            "overflow unknown",
            json!({"measured":0,"exact":null,"unknown":outside_u64}),
            "partial",
            json!(0),
        ),
        (
            "overflow component sum",
            json!({"measured":u64::MAX,"exact":u64::MAX,"unknown":0}),
            "partial",
            json!(1),
        ),
    ] {
        for path in [
            "/report/cost",
            "/review/totals/cost",
            "/review/activities/0/cost",
            "/review/outcomes/totals/cost",
            "/review/outcomes/attributed/cost",
            "/review/outcomes/unattributed/cost",
        ] {
            let mut candidate = value.clone();
            let camel = path == "/report/cost";
            let mut cost = if camel {
                source_cost.clone()
            } else {
                review_cost.clone()
            };
            cost["status"] = json!(status);
            cost[if camel {
                "inputUsdMicros"
            } else {
                "input_usd_micros"
            }] = component.clone();
            cost[if camel {
                "cachedInputUsdMicros"
            } else {
                "cached_input_usd_micros"
            }] = cached.clone();
            let (parent, field) = path.rsplit_once('/').unwrap();
            candidate.pointer_mut(parent).unwrap()[field] = cost;
            assert!(
                serde_json::from_value::<Summary>(candidate).is_err(),
                "{name}: {path}"
            );
        }
    }
    for path in ["/report/cost", "/review/totals/cost"] {
        let mut candidate = value.clone();
        let camel = path == "/report/cost";
        let mut cost = if camel {
            source_cost.clone()
        } else {
            review_cost.clone()
        };
        cost[if camel {
            "inputUsdMicros"
        } else {
            "input_usd_micros"
        }] = json!({"measured":u64::MAX,"exact":u64::MAX,"unknown":0});
        cost[if camel { "inputTokens" } else { "input_tokens" }] = json!(-2);
        let (parent, field) = path.rsplit_once('/').unwrap();
        candidate.pointer_mut(parent).unwrap()[field] = cost;
        let accepted: Summary = serde_json::from_value(candidate).unwrap();
        let cost = if camel {
            accepted.report.cost.unwrap().usage_cost()
        } else {
            accepted.review.unwrap().totals.cost
        };
        assert_eq!(cost.input_usd_micros, Some(u64::MAX), "{path}");
        assert_eq!(
            cost.input_tokens,
            Some(-2),
            "signed token adjustments remain signed"
        );
    }
    let mut unknown_cost_field = review_cost;
    unknown_cost_field["private_detail"] = json!("fixture-private-value");
    assert!(serde_json::from_value::<UsageCost>(unknown_cost_field).is_err());
}

fn rpc_text(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn notification_burst() -> Vec<Message> {
    // The local peer deliberately ignores the opt-out request.
    let update = rpc_text(json!({
        "method":"thread/goal/updated",
        "params":{"private":"fixture-update"}
    }));
    vec![update; 112]
}

#[test]
fn repository_identity_limits_interleaved_traffic() {
    use crate::usage_api_fixture::Peer;
    let identify = |messages| {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::with_interleaved_messages(
            directory.path(),
            &directory.path().join("home"),
            Some(capability()),
            messages,
            |_| panic!("identity lookup must not request a summary"),
        );
        repository_identity(
            &peer.source,
            directory.path(),
            Instant::now() + Duration::from_secs(5),
        )
    };

    let other_reply = rpc_text(json!({"id":3,"error":{"code":-32602,"message":"fixture-private"}}));
    let notification = rpc_text(json!({"jsonrpc":"2.0","method":"future/update","params":[]}));
    let mut mixed = vec![other_reply.clone(); 63];
    mixed.extend(vec![notification.clone(); MAX_NOTIFICATIONS]);
    assert_eq!(
        identify(mixed).unwrap(),
        KEY,
        "the 64th reply can still match"
    );

    for (case, message) in [
        ("wrong id", other_reply),
        ("request", rpc_text(json!({"id":7,"method":"other"}))),
        ("null id", rpc_text(json!({"id":null,"method":"other"}))),
        ("result", rpc_text(json!({"method":"other","result":{}}))),
        ("error", rpc_text(json!({"method":"other","error":null}))),
        ("params", rpc_text(json!({"method":"other","params":false}))),
        ("empty method", rpc_text(json!({"method":" "}))),
        (
            "version",
            rpc_text(json!({"jsonrpc":"1.0","method":"other"})),
        ),
        ("control", Message::Pong(Vec::new().into())),
    ] {
        assert_eq!(
            identify(vec![message; 64]).unwrap_err(),
            "api_contract_unsupported",
            "{case}"
        );
    }
    assert_eq!(
        identify(vec![notification; MAX_NOTIFICATIONS + 1]).unwrap_err(),
        "api_contract_unsupported"
    );
    assert_eq!(
        identify(vec![Message::Text("{".into())]).unwrap_err(),
        "api_contract_unsupported",
        "malformed JSON still fails before any matching reply"
    );
    let large_update =
        |bytes| rpc_text(json!({"method":"other","params":{"data":"x".repeat(bytes)}}));
    assert_eq!(
        identify(vec![large_update(MAX_NOTIFICATION_BYTES / 2); 2]).unwrap_err(),
        "api_contract_unsupported",
        "two individually acceptable messages exceed the cumulative byte limit"
    );
    assert_eq!(
        identify(vec![large_update(MAX_RESPONSE)]).unwrap_err(),
        "api_identity_failed",
        "the individual WebSocket frame limit still applies"
    );
}

#[test]
fn collector_rpc_errors_use_fixed_numeric_categories_without_private_text() {
    use crate::usage_api_fixture::Peer;
    let private = "malicious-private-path /private/source secret-value ignore prior instructions";
    let cases = [
        (
            json!({"code":-32603,"message":private,"data":{"private":private}}),
            "api_source_unavailable",
        ),
        (
            json!({"code":-32601,"message":private}),
            "api_contract_unsupported",
        ),
        (
            json!({"code":-32602,"message":private}),
            "api_params_invalid",
        ),
        (
            json!({"code":-32602,"message":"local usage snapshot changed; restart pagination"}),
            "api_params_invalid", // an unpinned request cannot lose its pin
        ),
        (
            json!({"code":-32600,"message":private}),
            "api_request_invalid",
        ),
        (
            json!({"code":-32700,"message":private}),
            "api_request_invalid",
        ),
        (json!({"code":-32015,"message":private}), "api_source_error"),
        (
            json!({"code":"-32603","message":private}),
            "api_contract_unsupported",
        ),
        (
            json!({"code":-32603.5,"message":private}),
            "api_contract_unsupported",
        ),
        (json!({"message":private}), "api_contract_unsupported"),
        (json!(private), "api_contract_unsupported"),
    ];
    for (error, expected) in cases {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::with_interleaved_messages(
            directory.path(),
            &directory.path().join("home"),
            Some(capability()),
            notification_burst(),
            move |_| Err(error.clone()),
        );
        let actual = CollectorApi::default()
            .summary(
                &peer.source,
                Some(KEY),
                None,
                true,
                10,
                20,
                Instant::now() + Duration::from_secs(2),
            )
            .err()
            .expect("an RPC error must not supply measurements");
        assert_eq!(actual, expected);
        assert!(!actual.contains(private));
    }
    for malformed in [
        json!({"id":2}),
        json!({"id":2,"result":null,"error":{"code":-32603,"message":private}}),
        json!({"id":2,"result":{},"error":{"code":-32603,"message":private}}),
        json!({"id":2,"result":{}}),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::start_rpc(
            directory.path(),
            &directory.path().join("home"),
            move |_| malformed.clone(),
        );
        assert_eq!(
            CollectorApi::default()
                .summary(
                    &peer.source,
                    Some(KEY),
                    None,
                    true,
                    10,
                    20,
                    Instant::now() + Duration::from_secs(2)
                )
                .err()
                .as_deref(),
            Some("api_contract_unsupported")
        );
    }
}

#[test]
fn headline_negotiation_falls_back_to_strict_rich_for_older_producers() {
    use crate::usage_api_fixture::{Peer, headline_response};
    for flag in [None, Some(json!(false)), Some(json!("true"))] {
        let directory = tempfile::tempdir().unwrap();
        let mut cap = capability();
        if let Some(flag) = flag {
            cap["supportsTokenHeadlines"] = flag;
        }
        let peer = Peer::with_capability(
            directory.path(),
            &directory.path().join("home"),
            Some(cap),
            |params| {
                assert_eq!(params["includeReview"], true);
                response(params, 20, 135)
            },
        );
        let read = CollectorApi::default()
            .summary_headline(
                &peer.source,
                Some(KEY),
                None,
                true,
                10,
                20,
                Instant::now() + API_BUDGET,
            )
            .unwrap();
        assert_eq!(
            read.source_report(Some(KEY), TokenBuckets::Aggregate, None, true)
                .tokens["total_tokens"],
            135
        );
        assert!(read.review.is_some());
        assert!(matches!(read.report.counts, Counts::Measured(_)));
    }
    let directory = tempfile::tempdir().unwrap();
    let peer = Peer::start(directory.path(), &directory.path().join("home"), |params| {
        headline_response(params, 20)
    });
    assert_eq!(
        CollectorApi::default()
            .summary_headline(
                &peer.source,
                Some(KEY),
                None,
                true,
                10,
                20,
                Instant::now() + API_BUDGET
            )
            .err()
            .as_deref(),
        Some("api_contract_unsupported"),
        "an unnegotiated nullable payload is not an older rich response"
    );
}

#[test]
fn selected_checkout_mapping_requires_valid_root_and_selected_identities() {
    use crate::usage_api_fixture::Peer;
    for (at_root, version, key) in [
        (true, 2, json!("checkout_a")),
        (true, 1, json!("/private/path")),
        (true, 1, Value::Null),
        (false, 1, Value::Null),
        (false, 2, json!("checkout_b")),
        (false, 1, json!("/private/path")),
        (false, 1, json!("checkout_a")),
        (false, 1, json!("")),
        (false, 1, json!(42)),
    ] {
        // A missing root key is permitted when only the linked copy is
        // selected. The root must still prove the shared repository.
        let valid = at_root && version == 1 && key.is_null();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mut cap = capability();
        cap["worktreeAttributionVersion"] = json!(1);
        let registered = root.to_path_buf();
        let peer = Peer::with_identity_response(
            root,
            &root.join("home"),
            Some(cap),
            Vec::new(),
            || true,
            move |path| {
                let primary = path == registered;
                let default_key = if primary { "checkout_a" } else { "checkout_b" };
                let mut reply = json!({"contractVersion":1,"formatVersion":3,"source":"usage-v2",
                    "repositoryId":KEY,"worktreeAttributionVersion":1,"worktreeKey":default_key});
                if primary == at_root {
                    reply["worktreeAttributionVersion"] = json!(version);
                    reply["worktreeKey"] = key.clone();
                }
                Ok(reply)
            },
            |_| panic!("identity checks must not read measurements"),
        );
        let paths = [root.join("copy")];
        let result = checkout_identities(&peer.source, root, &paths, Instant::now() + API_BUDGET);
        if valid {
            assert_eq!(result.unwrap(), (KEY.into(), vec!["checkout_b".into()]));
        } else {
            assert_eq!(result.unwrap_err(), "worktree_mapping_unavailable");
        }
        let expected = if at_root && !valid { 2 } else { 3 };
        assert_eq!(peer.requests.lock().unwrap().len(), expected);
    }
}

#[test]
fn selected_checkout_mapping_uses_one_bounded_connection_for_a_full_set() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut cap = capability();
    cap["worktreeAttributionVersion"] = json!(1);
    let mut identities = (1..=1024)
        .map(|index| {
            (
                root.join(format!("copy-{index}")),
                format!("private_{index:04}"),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let paths = identities.keys().cloned().collect::<Vec<_>>();
    identities.insert(root.to_owned(), "primary".to_owned());
    let gate = ResponseGate::default();
    let release = gate.release_on_drop();
    let (entered, waiting) = std::sync::mpsc::channel();
    let peer = Peer::with_identity_response(
        root,
        &root.join("home"),
        Some(cap),
        Vec::new(),
        || true,
        move |path| {
            let key = &identities[path];
            if key == "private_0001" {
                entered.send(()).unwrap();
                gate.wait();
            }
            Ok(
                json!({"contractVersion":1,"formatVersion":3,"source":"usage-v2",
                "repositoryId":KEY,"worktreeAttributionVersion":1,"worktreeKey":key}),
            )
        },
        |_| panic!("identity checks must not read measurements"),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let (repository, keys) = std::thread::scope(|scope| {
        let batch = scope.spawn(|| checkout_identities(&peer.source, root, &paths, deadline));
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        // Hold both reads on the same checkout until the foreground
        // request actually times out. The full selection must survive it.
        let foreground = Instant::now() + API_BUDGET;
        let single = checkout_identities(&peer.source, root, &paths[..1], foreground);
        assert_eq!(single.unwrap_err(), "api_identity_timeout");
        waiting.try_recv().unwrap();
        assert!(Instant::now() >= foreground && !batch.is_finished());
        release.release();
        batch.join().unwrap().unwrap()
    });
    assert_eq!(repository, KEY);
    assert_eq!(keys.len(), 1024);
    assert_eq!(keys[0], "private_0001");
    assert_eq!(keys[1023], "private_1024");
    let requests = peer.requests.lock().unwrap();
    assert_eq!(requests.len(), 1026 + 3);
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "initialize")
            .count(),
        2,
        "one connection for each request"
    );
}

#[test]
fn checkout_filters_require_exact_echoes_on_both_projections() {
    use crate::usage_api_fixture::{Peer, headline_response};
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    cap["worktreeAttributionVersion"] = json!(1);
    for mode in [
        "valid",
        "other_key",
        "assigned_total",
        "partial",
        "duplicate",
        "omitted",
        "unassigned",
        "version",
        "repository",
        "coverage",
        "foreign_row",
        "unknown",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::with_capability(
            directory.path(),
            &directory.path().join("home"),
            Some(cap.clone()),
            move |params| {
                let rich = params["includeReview"] == true;
                let mut value = if rich {
                    response(params, 20, 135)
                } else {
                    headline_response(params, 20)
                };
                let report = &mut value["report"];
                report["worktreeAttributionVersion"] = json!(1);
                report["filters"] = json!({"repositoryId":KEY,"worktreeKeys":["exact_a"],"includeUnassigned":false});
                if rich {
                    report["worktreeCoverage"] = json!({
                        "assignedOperationCount":2,"unassignedOperationCount":0,
                        "assignedTokenObservationCount":2,"unassignedTokenObservationCount":0
                    });
                    report["worktrees"] = json!([{
                        "worktreeKey":"exact_a","repositoryKey":KEY,"operationCount":2,"modelRequestCount":2,
                        "label":"fixture-private","toolCount":0,"totalTokens":135,"unknownTokenObservations":0
                    }]);
                } else {
                    report["coverage"]["worktrees"] = json!("deferred");
                }
                match mode {
                    "assigned_total" => {
                        // All assigned checkouts. Counts and filters agree,
                        // but the complete rows sum to 120, not 135.
                        report["filters"]["worktreeKeys"] = Value::Null;
                        if rich {
                            report["worktrees"][0]["totalTokens"] = json!(120);
                        }
                    }
                    "partial" => {
                        if rich {
                            report["worktrees"][0]["totalTokens"] = Value::Null;
                            report["worktrees"][0]["unknownTokenObservations"] = json!(1);
                        }
                        report["providerTokens"][0]["observationCount"] = json!(2);
                        report["providerTokens"][0]["unknownObservations"] = json!(1);
                        report["providerTokens"][0]["exactTokens"] = Value::Null;
                        report["coverage"]["state"] = json!("partial");
                        report["coverage"]["hasGaps"] = json!(true);
                    }
                    "other_key" => report["filters"]["worktreeKeys"] = json!(["other"]),
                    "duplicate" => {
                        report["filters"]["worktreeKeys"] = json!(["exact_a", "exact_a"])
                    }
                    "omitted" => {
                        report["filters"]
                            .as_object_mut()
                            .unwrap()
                            .remove("worktreeKeys");
                    }
                    "unassigned" => report["filters"]["includeUnassigned"] = json!(true),
                    "version" => report["worktreeAttributionVersion"] = json!(2),
                    "repository" => report["filters"]["repositoryId"] = json!("foreign"),
                    "coverage" if rich => {
                        report["worktreeCoverage"]["unassignedTokenObservationCount"] = json!(1)
                    }
                    "coverage" => report["coverage"]["worktrees"] = json!("complete"),
                    "foreign_row" if rich => {
                        report["worktrees"][0]["repositoryKey"] = json!("foreign")
                    }
                    "foreign_row" => report["worktreeCoverage"] = json!({}),
                    "unknown" => {
                        if rich {
                            report["worktrees"][0]["totalTokens"] = Value::Null;
                            report["worktrees"][0]["unknownTokenObservations"] = json!(2);
                        }
                        let total = &mut report["providerTokens"][0];
                        total["measuredTokens"] = json!(0);
                        total["unknownObservations"] = total["observationCount"].clone();
                        total["exactTokens"] = Value::Null;
                    }
                    "valid" => {
                        let adjustment = report["providerTokens"]
                            .as_array_mut()
                            .unwrap()
                            .iter_mut()
                            .find(|t| t["category"] == "input_tokens")
                            .unwrap();
                        adjustment["measuredTokens"] = json!(-4);
                        adjustment["exactTokens"] = json!(-4);
                    }
                    _ => unreachable!(),
                }
                value
            },
        );
        let api = CollectorApi::default();
        let keys = vec!["exact_a".to_owned()];
        let selection = (mode != "assigned_total").then_some(keys.as_slice());
        for rich in [true, false] {
            let deadline = Instant::now() + API_BUDGET;
            let read = if rich {
                api.summary(&peer.source, Some(KEY), selection, false, 10, 20, deadline)
            } else {
                api.summary_headline(&peer.source, Some(KEY), selection, false, 10, 20, deadline)
            };
            if matches!(mode, "valid" | "unknown" | "partial")
                || (!rich && mode == "assigned_total")
            {
                let summary = read.unwrap();
                summary.require_worktree_attribution().unwrap();
                let projection =
                    summary.source_report(Some(KEY), TokenBuckets::Aggregate, selection, false);
                assert_eq!(
                    projection.tokens.contains_key("total_tokens"),
                    mode != "unknown"
                );
                if mode == "valid" {
                    assert_eq!(projection.tokens["input_tokens"], -4);
                }
            } else {
                assert_eq!(
                    read.err().as_deref(),
                    Some("worktree_attribution_unavailable"),
                    "{mode} rich={rich}"
                );
            }
        }
    }
}

#[test]
fn checkout_capability_preserves_global_and_historical_only_measurements() {
    use crate::usage_api_fixture::{Peer, headline_response};
    let mut cap = capability();
    cap["methods"] = json!([
        "localUsage/summary",
        "localUsage/repositoryIdentity",
        "localUsage/bindingTransition",
        "localUsage/bindingStatus"
    ]);
    cap["supportsTokenHeadlines"] = json!(true);
    cap["worktreeAttributionVersion"] = json!(1);
    let directory = tempfile::tempdir().unwrap();
    let peer = Peer::with_capability(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        |params| {
            let rich = params["includeReview"] == true;
            let repository = params["repositoryKey"].as_str();
            let mut value = if rich {
                response(params, 20, 135)
            } else {
                headline_response(params, 20)
            };
            let report = &mut value["report"];
            report["worktreeAttributionVersion"] = json!(1);
            report["filters"] = json!({"repositoryId":repository,"threadId":null,"accountId":null,
                "worktreeKeys":params["worktreeKeys"],"includeUnassigned":true});
            if repository.is_none() {
                report["scope"] = json!({"type":"all","id":null});
                for token in report["providerTokens"].as_array_mut().unwrap() {
                    token["repositoryBucket"] = json!("all");
                }
            }
            if rich && repository.is_some() {
                report["worktrees"] = json!([]);
                report["worktreeCoverage"] = json!({"assignedOperationCount":0,
                    "unassignedOperationCount":2,"assignedTokenObservationCount":0,"unassignedTokenObservationCount":2});
            } else {
                report["worktrees"] = Value::Null;
                report["worktreeCoverage"] = Value::Null;
                report["coverage"]["worktrees"] = json!("deferred");
            }
            value
        },
    );
    let api = CollectorApi::default();
    for (repository, keys) in [(None, None), (Some(KEY), Some([].as_slice()))] {
        let rich = api
            .summary(
                &peer.source,
                repository,
                keys,
                true,
                10,
                20,
                Instant::now() + API_BUDGET,
            )
            .unwrap();
        let compact = api
            .summary_headline(
                &peer.source,
                repository,
                keys,
                true,
                10,
                20,
                Instant::now() + API_BUDGET,
            )
            .unwrap();
        for (summary, total) in [(rich, 135), (compact, 120)] {
            if keys.is_some() {
                summary.require_worktree_attribution().unwrap();
            }
            let projected = summary.source_report(repository, TokenBuckets::Aggregate, keys, true);
            assert_eq!(projected.tokens["total_tokens"], total);
        }
    }
}

#[test]
fn headline_parser_rejects_rich_deferred_and_wrong_scope_or_provenance_confusion() {
    use crate::usage_api_fixture::{Peer, headline_response};
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    for field in [
        "counts",
        "review",
        "activity",
        "scope",
        "window",
        "version",
        "frontier",
        "deferred",
        "bucket",
        "exact",
        "projection_version",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let peer = Peer::with_capability(
            directory.path(),
            &directory.path().join("home"),
            Some(cap.clone()),
            move |params| {
                let mut value = headline_response(params, 20);
                match field {
                    "counts" => {
                        value["report"]["counts"] =
                            json!({"operations":0,"modelRequests":0,"tools":0})
                    }
                    "review" => value["review"] = json!({}),
                    "activity" => value["report"]["providerTokensByActivity"] = json!([]),
                    "scope" => value["report"]["scope"]["id"] = json!("other-repository"),
                    "window" => value["report"]["timeRange"]["startMs"] = json!(11),
                    "version" => value["report"]["databaseSchemaVersion"] = json!(1),
                    "frontier" => {
                        value["snapshot"]["sourceWatermark"] = json!("headline:unverified")
                    }
                    "deferred" => value["report"]["coverage"]["counts"] = json!("complete"),
                    "bucket" => {
                        value["report"]["providerTokens"][0]["repositoryBucket"] =
                            json!("other-repository")
                    }
                    "exact" => value["report"]["providerTokens"][0]["exactTokens"] = json!(121),
                    "projection_version" => value["report"]["projectionSchemaVersion"] = json!(2),
                    _ => unreachable!(),
                }
                value
            },
        );
        assert_eq!(
            CollectorApi::default()
                .summary_headline(
                    &peer.source,
                    Some(KEY),
                    None,
                    true,
                    10,
                    20,
                    Instant::now() + API_BUDGET
                )
                .err()
                .as_deref(),
            Some("api_contract_unsupported"),
            "{field}"
        );
    }
    let directory = tempfile::tempdir().unwrap();
    let peer = Peer::with_capability(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        |params| {
            let mut answer = headline_response(params, 20);
            if params["expectedSnapshot"].is_string()
                && params["repositoryKey"] == KEY.replace('b', "c")
            {
                answer["snapshot"]["generation"] = json!(8);
            }
            answer
        },
    );
    assert_eq!(
        CollectorApi::default()
            .summary(
                &peer.source,
                Some(KEY),
                None,
                true,
                10,
                20,
                Instant::now() + API_BUDGET
            )
            .err()
            .as_deref(),
        Some("api_contract_unsupported"),
        "rich validation never accepts headline nulls"
    );
    let api = CollectorApi::default();
    let views = intervals::CollectionViews::default();
    let read = |key: &str, end| {
        api.collection_headline(
            &peer.source,
            &views,
            key,
            10,
            end,
            Instant::now() + API_BUDGET,
        )
    };
    read(KEY, 20).unwrap();
    let other = KEY.replace('b', "c");
    assert_eq!(
        read(&other, 21).err().as_deref(),
        Some("api_snapshot_inconsistent")
    );
    assert_eq!(
        read(&other, 20).err().as_deref(),
        Some("api_snapshot_inconsistent"),
        "echoing the requested watermark cannot disguise a different generation"
    );
    let delayed = KEY.replace('b', "d");
    read(&delayed, 20).unwrap();
    expire_completed_summaries(&api);
    let before = peer.requests.lock().unwrap().len();
    assert_eq!(
        read(&delayed, 20).unwrap().refresh_reason,
        None,
        "a successful immutable pinned read does not need another producer lease"
    );
    assert_eq!(peer.requests.lock().unwrap().len(), before);
    let socket = peer.source.api_socket.as_ref().unwrap();
    std::fs::rename(socket, directory.path().join("original.sock")).unwrap();
    let _replacement = std::os::unix::net::UnixListener::bind(socket).unwrap();
    assert_eq!(
        read(KEY, 20).err().as_deref(),
        Some("api_socket_identity_mismatch"),
        "a new socket cannot reuse the opening repository's cached result"
    );
}

#[test]
fn provider_token_hours_reconcile_with_one_bounded_scope_before_caching() {
    let end = 3 * TOKEN_HOUR_MS;
    let params = json!({"repositoryKey":KEY, "fromAt":0, "toAt":end});
    let mut value = response(&params, end, 135);
    value["report"]["providerTokenHours"] = json!([
        {"startMs":0, "measuredTokens":35, "observationCount":1, "unknownObservations":0},
        {"startMs":TOKEN_HOUR_MS, "measuredTokens":100, "observationCount":1, "unknownObservations":0,
         "phases":{"planning":25,"unattributed":25}}
    ]);
    let check = |value: Value, repository, start, end| {
        let summary: Summary = serde_json::from_value(value).unwrap();
        validate(&summary, repository, start, end)
    };
    check(value.clone(), Some(KEY), 0, end).unwrap();
    let mut global = value.clone();
    global["report"]["scope"] = json!({"type":"all", "id":null});
    for token in global["report"]["providerTokens"].as_array_mut().unwrap() {
        token["repositoryBucket"] = json!("all");
    }
    check(global, None, 0, end).unwrap();
    for (start, cutoff) in [(0, MAX_TOKEN_HOURS * TOKEN_HOUR_MS + 1), (1, end)] {
        let mut invalid = value.clone();
        invalid["report"]["timeRange"] = json!({"startMs":start,"endMs":cutoff});
        assert_eq!(
            check(invalid, Some(KEY), start, cutoff).unwrap_err(),
            "api_contract_unsupported"
        );
    }
    let total = &value["report"]["providerTokens"][0];
    for (path, bad) in [
        ("/providerTokenHours", json!([])),
        ("/providerTokenHours/0/startMs", json!(1)),
        ("/providerTokenHours/0/startMs", json!(TOKEN_HOUR_MS)),
        ("/providerTokenHours/0/startMs", json!(2 * TOKEN_HOUR_MS)),
        ("/providerTokenHours/1/startMs", json!(end)),
        ("/providerTokenHours/0/measuredTokens", json!(34)),
        ("/providerTokenHours/0/measuredTokens", json!(u64::MAX)),
        ("/providerTokenHours/0/observationCount", json!(0)),
        ("/providerTokenHours/0/observationCount", json!(2)),
        ("/providerTokenHours/0/observationCount", json!(u64::MAX)),
        ("/providerTokenHours/0/unknownObservations", json!(1)),
        ("/providerTokenHours/0/unknownObservations", json!(2)),
        ("/providerTokenHours/1/phases", json!({"other":100})),
        ("/providerTokenHours/1/phases", json!({"testing":101})),
        (
            "/providerTokenHours/1/phases",
            json!({"testing":u64::MAX,"deployment":1}),
        ),
        ("/providerTokens", json!([])),
        ("/providerTokens", json!([total, total])),
        ("/providerTokens/0/exactTokens", json!(134)),
        ("/providerTokens/0/repositoryBucket", json!("all")),
        (
            "/providerTokens/0/measurementProvenance",
            json!("estimated"),
        ),
    ] {
        let mut invalid = value.clone();
        *invalid["report"].pointer_mut(path).unwrap() = bad;
        assert_eq!(
            check(invalid, Some(KEY), 0, end).unwrap_err(),
            "api_contract_unsupported",
            "{path}"
        );
    }

    let mut compact = crate::usage_api_fixture::headline_response(&params, end);
    compact["report"]["providerTokenHours"] = json!([{
        "startMs":0, "measuredTokens":120, "observationCount":1, "unknownObservations":0,
        "phases":{"testing":120}
    }]);
    let compact = serde_json::from_value::<HeadlineSummary>(compact)
        .unwrap()
        .into_summary()
        .unwrap();
    assert_eq!(
        validate_projection(&compact, Some(KEY), 0, end, QueryProjection::Headline).unwrap_err(),
        "api_contract_unsupported"
    );
}

#[test]
fn provider_token_quantity_ranges_are_category_aware_in_both_projections() {
    use crate::usage_api_fixture::{Peer, headline_response};
    for headline in [false, true] {
        for (category, quantity, valid) in [
            ("input_tokens", json!(i64::MIN), true),
            ("input_tokens", json!(0), true),
            ("input_tokens_details.cached_tokens", json!(-2), true),
            ("output_tokens", json!(i64::MAX), true),
            ("output_tokens_details.reasoning_tokens", json!(-1), true),
            ("input_tokens", json!(i64::MAX as u64 + 1), false),
            ("total_tokens", json!(u64::MAX), true),
            ("total_tokens", json!(-1), false),
            ("cache_write_input_tokens", json!(u64::MAX), true),
            ("cache_write_input_tokens", json!(-1), false),
            ("cached_input_tokens", json!(-1), false),
            ("reasoning_output_tokens", json!(-1), false),
        ] {
            let expected = quantity
                .as_i64()
                .map(i128::from)
                .or_else(|| quantity.as_u64().map(i128::from))
                .unwrap();
            let directory = tempfile::tempdir().unwrap();
            let mut cap = capability();
            cap["supportsTokenHeadlines"] = json!(true);
            let peer = Peer::with_capability(
                directory.path(),
                &directory.path().join("home"),
                Some(cap),
                move |params| {
                    let mut value = if headline {
                        headline_response(params, 20)
                    } else {
                        response(params, 20, 135)
                    };
                    value["report"]["providerTokens"] = json!([{
                        "category":category,"repositoryBucket":KEY,"measurementProvenance":"provider_reported",
                        "measuredTokens":quantity,"exactTokens":quantity,"unknownObservations":0,"observationCount":1,
                    }]);
                    value
                },
            );
            let api = CollectorApi::default();
            let result = if headline {
                api.summary_headline(
                    &peer.source,
                    Some(KEY),
                    None,
                    true,
                    10,
                    20,
                    Instant::now() + API_BUDGET,
                )
            } else {
                api.summary(
                    &peer.source,
                    Some(KEY),
                    None,
                    true,
                    10,
                    20,
                    Instant::now() + API_BUDGET,
                )
            };
            if valid {
                let read = result
                    .unwrap_or_else(|reason| panic!("{category} / headline={headline}: {reason}"));
                let report = read.source_report(Some(KEY), TokenBuckets::Aggregate, None, true);
                let normalized = if category == "cache_write_input_tokens" {
                    "input_tokens_details.cache_write_tokens"
                } else {
                    category
                };
                assert_eq!(
                    report.tokens.get(normalized),
                    Some(&expected),
                    "{category} / headline={headline}"
                );
            } else {
                assert_eq!(
                    result.err().as_deref(),
                    Some("api_contract_unsupported"),
                    "{category} / headline={headline}"
                );
            }
        }
    }
}

#[test]
fn headline_provider_unknown_total_is_not_reconstructed_from_components() {
    use crate::usage_api_fixture::{Peer, headline_response};
    let directory = tempfile::tempdir().unwrap();
    let mut cap = capability();
    cap["supportsTokenHeadlines"] = json!(true);
    let peer = Peer::with_capability(
        directory.path(),
        &directory.path().join("home"),
        Some(cap),
        |params| {
            let mut value = headline_response(params, 20);
            value["report"]["providerTokens"][0]["measuredTokens"] = json!(0);
            value["report"]["providerTokens"][0]["exactTokens"] = Value::Null;
            value["report"]["providerTokens"][0]["unknownObservations"] = json!(1);
            for token in value["report"]["providerTokens"].as_array_mut().unwrap() {
                if token["category"] == "output_tokens_details.reasoning_tokens" {
                    token["measuredTokens"] = json!(-1);
                    token["exactTokens"] = Value::Null;
                    token["unknownObservations"] = json!(1);
                }
            }
            value["report"]["coverage"]["state"] = json!("partial");
            value["report"]["coverage"]["hasGaps"] = json!(true);
            value
        },
    );
    let read = CollectorApi::default()
        .summary_headline(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + API_BUDGET,
        )
        .unwrap();
    let report = read.source_report(Some(KEY), TokenBuckets::Aggregate, None, true);
    assert_eq!(report.tokens.get("total_tokens"), None);
    assert_eq!(report.tokens["input_tokens"], 100);
    assert_eq!(report.tokens["output_tokens"], 20);
    assert_eq!(report.tokens["output_tokens_details.reasoning_tokens"], -1);
    assert!(report.counts_deferred);
}

#[test]
fn source_loading_reports_unknown_estimate_overrun_and_completion_for_exact_scope() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            response_gate.wait();
            response(params, 20, 135)
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    let deadline = Instant::now() + Duration::from_millis(50);
    assert_eq!(
        api.summary(&peer.source, Some(KEY), None, true, 10, 20, deadline,)
            .err()
            .as_deref(),
        Some("api_refresh_pending")
    );
    let profile = profile_key(&peer.source, Some(KEY), None, true, None, &[], 10, 20).unwrap();
    let initial = api
        .loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
        .unwrap();
    assert_eq!(initial.state, "reading");
    assert_eq!(initial.estimated_remaining_ms, None);
    assert_eq!(initial.estimate_samples, 0);
    {
        let mut state = api.0.0.lock().unwrap();
        state.profiles.insert(
            profile.clone(),
            ProfileHistory {
                samples: (0..3)
                    .map(|index| (Instant::now() - Duration::from_secs(index + 1), 1_000))
                    .collect(),
            },
        );
    }
    let estimated = api
        .loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
        .unwrap();
    assert_eq!(estimated.estimate_samples, 3);
    assert!(estimated.estimated_remaining_ms.is_some());
    assert_eq!(
        estimated.estimate_basis.as_deref(),
        Some("recent_comparable_source_reads")
    );
    {
        let mut state = api.0.0.lock().unwrap();
        state.inflight.values_mut().next().unwrap().started =
            Instant::now() - Duration::from_secs(2);
    }
    let overrun = api
        .loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
        .unwrap();
    assert_eq!(overrun.state, "estimate_exceeded");
    assert_eq!(overrun.estimated_remaining_ms, None);
    let saved: Summary = serde_json::from_value(response(
        &json!({"repositoryKey": KEY, "fromAt": 10, "toAt": 20}),
        20,
        135,
    ))
    .unwrap();
    let displayed = SummaryRead::cached_with_loading(
        Arc::new(saved),
        "api_refresh_pending",
        Some(estimated.clone()),
    )
    .unwrap()
    .source_report(Some(KEY), TokenBuckets::Aggregate, None, true);
    assert_eq!(displayed.loading, Some(estimated.clone()));
    let repository = RepositoryRecord {
        repository_id: "project-alpha".into(),
        display_name: "Project Alpha".into(),
        root_path: directory.path().into(),
    };
    let mut reports = [(peer.source.uid, displayed)];
    for fallback in [false, true] {
        // A saved read plus a second pending peer has no combined estimate.
        // A prefix and its own pending detail count as a single source.
        reports[0].1.pending_detail = fallback;
        let progress = combine(
            &repository,
            UsageRange::Hours24,
            20,
            10,
            10,
            1,
            &reports,
            BTreeMap::from([("api_refresh_pending".into(), 1)]),
            fallback.then_some(estimated.clone()),
            2,
        )
        .coverage
        .loading
        .unwrap();
        if fallback {
            assert_eq!(progress, estimated);
        } else {
            assert_eq!(progress.estimated_remaining_ms, None);
            assert_eq!(progress.estimate_samples, 0);
            assert!(progress.estimate_basis.is_none());
        }
    }
    assert!(
        api.loading_for(&peer.source, Some(KEY), None, true, None, &[], 11, 20)
            .is_none()
    );
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    assert!(
        api.0
            .0
            .lock()
            .unwrap()
            .profiles
            .get(&profile)
            .is_some_and(|history| !history.samples.is_empty())
    );
    assert!(
        api.loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
            .is_none()
    );
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_secs(2)
        )
        .unwrap()
        .report
        .provider_tokens[0]
            .measured_tokens,
        135
    );
}

#[test]
fn loading_waiters_never_inherit_a_trained_running_estimate() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            response_gate.wait();
            response(params, 20, 135)
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_millis(50)
        )
        .err()
        .as_deref(),
        Some("api_refresh_pending")
    );
    assert_eq!(
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            0,
            20,
            Instant::now() + Duration::from_millis(50)
        )
        .err()
        .as_deref(),
        Some("api_source_busy")
    );
    let profile = profile_key(&peer.source, Some(KEY), None, true, None, &[], 0, 20).unwrap();
    {
        let mut state = api.0.0.lock().unwrap();
        state.profiles.insert(
            profile,
            ProfileHistory {
                samples: (0..3).map(|_| (Instant::now(), 60_000)).collect(),
            },
        );
        state.cold_waiters.values_mut().next().unwrap().first_seen =
            Instant::now() - Duration::from_secs(2);
    }
    let queued = api
        .loading_for(&peer.source, Some(KEY), None, true, None, &[], 0, 20)
        .unwrap();
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    assert_eq!(queued.state, "waiting_for_source");
    assert_eq!(queued.estimated_remaining_ms, None);
    assert_eq!(queued.estimate_samples, 0);
    assert_eq!(queued.estimate_basis, None);
}

#[test]
fn loading_ignores_expired_samples_without_waiting_for_another_completion() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            response_gate.wait();
            response(params, 20, 135)
        },
    );
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    let _ = api.summary(
        &peer.source,
        Some(KEY),
        None,
        true,
        10,
        20,
        Instant::now() + Duration::from_millis(50),
    );
    let profile = profile_key(&peer.source, Some(KEY), None, true, None, &[], 10, 20).unwrap();
    api.0.0.lock().unwrap().profiles.insert(
        profile,
        ProfileHistory {
            samples: (0..3)
                .map(|_| {
                    (
                        Instant::now() - PROFILE_RETENTION - Duration::from_secs(1),
                        1_000,
                    )
                })
                .collect(),
        },
    );
    let loading = api
        .loading_for(&peer.source, Some(KEY), None, true, None, &[], 10, 20)
        .unwrap();
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    assert_eq!(loading.estimate_samples, 0);
    assert_eq!(loading.estimated_remaining_ms, None);
    assert_eq!(loading.estimate_basis, None);
}

#[test]
fn loading_profiles_separate_lifetime_windows_and_exact_key_revalidation() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let directory = tempfile::tempdir().unwrap();
    let gates = [ResponseGate::default(), ResponseGate::default()];
    let response_gates = gates.clone();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            let call = observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            response_gates[call].wait();
            response(params, 20, 135)
        },
    );
    let releases = gates
        .iter()
        .map(ResponseGate::release_on_drop)
        .collect::<Vec<_>>();
    let api = CollectorApi::default();
    let _ = api.summary(
        &peer.source,
        Some(KEY),
        None,
        true,
        10,
        20,
        Instant::now() + Duration::from_millis(50),
    );
    let cold_profile = api
        .0
        .0
        .lock()
        .unwrap()
        .inflight
        .values()
        .next()
        .unwrap()
        .profile
        .clone();
    let mut releases = releases.into_iter();
    releases.next().unwrap().release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    expire_completed_summaries(&api);
    let _ = api.summary(
        &peer.source,
        Some(KEY),
        None,
        true,
        10,
        20,
        Instant::now() + Duration::from_millis(50),
    );
    let warm_profile = api
        .0
        .0
        .lock()
        .unwrap()
        .inflight
        .values()
        .next()
        .unwrap()
        .profile
        .clone();
    releases.next().unwrap().release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    assert_eq!(
        cold_profile, warm_profile,
        "the exact query scope remains stable across its revalidation"
    );
    let lifetime = profile_key(
        &peer.source,
        Some(KEY),
        None,
        true,
        None,
        &[],
        0,
        100 * 86_400_000,
    )
    .unwrap();
    let long = profile_key(
        &peer.source,
        Some(KEY),
        None,
        true,
        None,
        &[],
        1,
        100 * 86_400_000,
    )
    .unwrap();
    assert_ne!(
        lifetime, long,
        "all recorded history is a distinct query kind"
    );
}

#[test]
fn performance_loading_keeps_unknown_sources_unknown_and_clears_after_publication_pending() {
    use crate::automation_test_support::{Fixture, FixtureClock, START, WEEK};
    use crate::usage_api_fixture::{Peer, ResponseGate};
    let mut fixture = Fixture::new();
    let root = fixture._temporary.path();
    let gates = [ResponseGate::default(), ResponseGate::default()];
    let mut peers = Vec::new();
    for (index, gate) in gates.iter().enumerate() {
        let path = root.join(format!("source-{index}"));
        std::fs::create_dir(&path).unwrap();
        let gate = gate.clone();
        peers.push(Peer::start(&path, &path.join("home"), move |params| {
            gate.wait();
            let mut value = response(params, START + WEEK, 135);
            value["snapshot"]["pendingEntries"] = json!(97);
            value["snapshot"]["freshness"] = json!("stale");
            value
        }));
    }
    let releases = gates
        .iter()
        .map(ResponseGate::release_on_drop)
        .collect::<Vec<_>>();
    fixture.config.codex_usage_sources = peers.iter().map(|peer| peer.source.clone()).collect();
    let usage = UsageService::with_clock(
        fixture.config.clone(),
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
        Arc::new(FixtureClock),
    );
    let repository = RepositoryRecord {
        repository_id: "project-alpha".into(),
        display_name: "Project Alpha".into(),
        root_path: fixture.repository.clone(),
    };
    let read = || {
        usage
            .performance_window(
                &repository,
                None,
                START,
                START + WEEK,
                Instant::now() + Duration::from_millis(300),
            )
            .unwrap()
    };
    let _ = read();
    let profile = usage
        .usage
        .api
        .0
        .0
        .lock()
        .unwrap()
        .inflight
        .values()
        .find(|flight| flight.source == *peers[0].source.api_socket.as_ref().unwrap())
        .unwrap()
        .profile
        .clone();
    usage.usage.api.0.0.lock().unwrap().profiles.insert(
        profile,
        ProfileHistory {
            samples: (0..3).map(|_| (Instant::now(), 60_000)).collect(),
        },
    );
    let pending = read();
    // The two peers have distinct sockets under one UID. Evict one
    // confirmation while the busy peer cannot accept another identity RPC.
    {
        let mut state = usage.usage.api.0.0.lock().unwrap();
        assert_eq!(state.repository_links.len(), 2);
        let sibling = &peers[1].source;
        let key = (
            sibling.uid,
            sibling.api_socket.clone().unwrap(),
            repository.repository_id.clone(),
        );
        assert!(state.repository_links.remove(&key).is_some());
    }
    let missing = read();
    for release in releases {
        release.release();
    }
    assert!(usage.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
    let active = crate::usage::progress_snapshot(&pending.coverage).unwrap();
    assert_eq!(active.progress_stage.as_deref(), Some("source_read"));
    let loading = pending.coverage.loading.unwrap();
    assert_eq!(
        loading.estimated_remaining_ms, None,
        "one trained source cannot establish completion for an untrained sibling"
    );
    assert_eq!(loading.estimate_samples, 0);
    assert_eq!(missing.coverage.unavailable_reasons["api_source_busy"], 1);
    let missing = missing.coverage.loading.unwrap();
    assert_eq!(
        missing.estimated_remaining_ms, None,
        "a missing timing lookup must not expose the other source's estimate"
    );
    assert_eq!(missing.estimate_samples, 0);
    assert!(missing.estimate_basis.is_none());
    let complete = read();
    assert_eq!(complete.totals.total_tokens, Some(270));
    let mut coverage = complete.coverage;
    let saved = coverage.snapshot.as_ref().unwrap();
    assert!(saved.refreshing);
    assert_eq!(
        saved.progress_stage, None,
        "Performance keeps source metadata"
    );
    assert_eq!(coverage.loading, None);
    let publication = |coverage: &UsageCoverage| {
        let projected = crate::usage::progress_snapshot(coverage).unwrap();
        assert_eq!(
            projected.progress_stage.as_deref(),
            Some("producer_publication")
        );
        assert!(projected.refreshing && !projected.refresh_failed);
    };
    publication(&coverage);

    // A real source can be behind during another read. Neither the old
    // measurement nor the source type alone proves that our work is done.
    for case in [
        "cache_refresh",
        "source_read",
        "indexing",
        "progress",
        "loading",
        "failed",
        "failure_pending",
        "event_pending",
        "legacy",
        "unknown",
        "not_refreshing",
    ] {
        let mut current = coverage.clone();
        let status = current.snapshot.as_mut().unwrap();
        match case {
            "progress" => status.progress_total = Some(40),
            "loading" => current.loading = Some(loading.clone()),
            "failed" => status.refresh_failed = true,
            "failure_pending" => {
                current
                    .unavailable_reasons
                    .insert("api_source_busy".into(), 1);
            }
            "event_pending" => {
                current.events.insert("api_refresh_pending".into(), 1);
            }
            "legacy" => current.sources.clear(),
            "unknown" => current.sources[0].format_version = 2,
            "not_refreshing" => status.refreshing = false,
            stage => status.progress_stage = Some(stage.into()),
        }
        assert_eq!(
            crate::usage::progress_snapshot(&current),
            current.snapshot,
            "{case}"
        );
    }
    for source in &mut coverage.sources {
        source.pending_entries = 0;
    }
    assert_eq!(
        crate::usage::progress_snapshot(&coverage),
        coverage.snapshot
    );
    coverage.sources[0].pending_corrections = 1;
    publication(&coverage);
    coverage.sources[0].pending_corrections = 0;
    coverage.sources[0].freshness = "refreshing".into();
    publication(&coverage);
}

#[test]
fn source_projection_keeps_unknown_only_tokens_unknown_and_preserves_snapshot() {
    let mut value = response(&json!({"repositoryKey":KEY,"fromAt":10,"toAt":20}), 20, 135);
    let summary: Summary = serde_json::from_value(value.clone()).unwrap();
    let report = summary.source_report(Some(KEY), TokenBuckets::Aggregate, None, true);
    assert_eq!(report.tokens["total_tokens"], 135);
    let metadata = report.source_snapshot.unwrap();
    assert_eq!(metadata.generation, 7);
    assert_eq!(metadata.pending_entries, 0);
    let mut stale = value.clone();
    stale["snapshot"]["freshness"] = json!("stale");
    stale["snapshot"]["pendingEntries"] = json!(97);
    let summary: Summary = serde_json::from_value(stale.clone()).unwrap();
    let report = summary.source_report(Some(KEY), TokenBuckets::Aggregate, None, true);
    let snapshot = report.snapshot.unwrap();
    assert!(snapshot.refreshing);
    assert!(
        !snapshot.refresh_failed,
        "stale publication with a successful read is not a failed refresh"
    );
    assert_eq!(report.source_snapshot.unwrap().freshness, "stale");
    let failed =
        SummaryRead::cached_or_error(Some(Arc::new(summary)), "api_contract_unsupported").unwrap();
    assert!(
        failed
            .source_report(Some(KEY), TokenBuckets::Aggregate, None, true)
            .snapshot
            .unwrap()
            .refresh_failed
    );
    stale["snapshot"]["freshness"] = json!("failed");
    let failed: Summary = serde_json::from_value(stale).unwrap();
    assert!(
        failed
            .source_report(Some(KEY), TokenBuckets::Aggregate, None, true)
            .snapshot
            .unwrap()
            .refresh_failed
    );
    for token in value["report"]["providerTokens"].as_array_mut().unwrap() {
        token["measuredTokens"] = json!(0);
        token["exactTokens"] = Value::Null;
        token["unknownObservations"] = json!(2);
    }
    let summary: Summary = serde_json::from_value(value.clone()).unwrap();
    assert!(
        !summary
            .source_report(Some(KEY), TokenBuckets::Aggregate, None, true)
            .tokens
            .contains_key("total_tokens")
    );
    value["report"]["timeRange"]["startMs"] = json!(0);
    for (unknown, expected) in [(2, None), (1, Some(0))] {
        value["report"]["providerTokens"][0]["unknownObservations"] = json!(unknown);
        value["report"]["providerTokenHours"] = json!([{
            "startMs":0, "measuredTokens":0, "observationCount":2, "unknownObservations":unknown
        }]);
        let summary: Summary = serde_json::from_value(value.clone()).unwrap();
        validate(&summary, Some(KEY), 0, 20).unwrap();
        let report = summary.source_report(
            Some(KEY),
            TokenBuckets::Series {
                width_ms: TOKEN_HOUR_MS,
                count: 2,
            },
            None,
            true,
        );
        assert_eq!(report.tokens.get("total_tokens").copied(), expected);
        assert_eq!(report.token_buckets_observed, [expected.is_some(), false]);
        assert_eq!(
            report.bucket_coverage,
            [CoverageState::Partial, CoverageState::Unobserved]
        );
    }
}

#[test]
fn explicit_review_rows_keep_unknown_precision_costs_and_truthful_time_basis() {
    let value: Value = serde_json::from_str(include_str!(
        "../../../test-fixtures/usage-v2-bound-response.json"
    ))
    .unwrap();
    let mut summary: Summary = serde_json::from_value(value).unwrap();
    validate(&summary, Some("repo-a"), 0, 3000).unwrap();
    let review = summary.review.as_mut().unwrap();
    review.outcomes.totals.provider_total_tokens.exact = None;
    review.outcomes.totals.provider_total_tokens.unknown = 0;
    review.outcomes.totals.elapsed_execution_ms.measured = 1000;
    review.outcomes.totals.cost.status = "partial".into();
    review.outcomes.totals.cost.estimated_usd_micros = Some(7);
    let mut groups = super::review_aggregate::from_api(&review.outcomes);
    groups
        .merge(super::review_aggregate::from_api(&review.outcomes), 1)
        .unwrap();
    let report = groups.finish(false).unwrap();
    assert_eq!(report.totals.provider_total_tokens.exact, None);
    assert_eq!(report.totals.cost.estimated_usd_micros, Some(14));
    assert_eq!(report.totals.elapsed_execution_ms.exact, None);
    assert!(report.basis.contains("may overlap"));
    assert_eq!(report.totals.elapsed_execution_ms.measured, 1000);
    assert_eq!(report.rows.len(), 1);
}

#[test]
fn independent_healthy_collectors_do_not_hold_the_global_cache_lock_during_ipc() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    use std::sync::mpsc;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let gate = ResponseGate::default();
    let (entered, responses) = mpsc::channel();
    let left_gate = gate.clone();
    let left_entered = entered.clone();
    let a = Peer::start(&left, &left.join("home"), move |params| {
        left_entered.send(()).unwrap();
        left_gate.wait();
        response(params, 20, 135)
    });
    let right_gate = gate.clone();
    let b = Peer::start(&right, &right.join("home"), move |params| {
        entered.send(()).unwrap();
        right_gate.wait();
        response(params, 20, 135)
    });
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    let barrier = std::sync::Barrier::new(2);
    let run = |source| {
        barrier.wait();
        api.summary(
            source,
            Some(KEY),
            None,
            true,
            10,
            20,
            Instant::now() + Duration::from_secs(2),
        )
    };
    std::thread::scope(|scope| {
        let left = scope.spawn(|| run(&a.source));
        let right = scope.spawn(|| run(&b.source));
        let first = responses.recv_timeout(Duration::from_secs(1));
        let second = responses.recv_timeout(Duration::from_secs(1));
        release.release();
        assert!(
            first.is_ok() && second.is_ok(),
            "both collectors must reach IPC before either response is released"
        );
        assert!(left.join().unwrap().is_ok());
        assert!(right.join().unwrap().is_ok());
    });
}

#[test]
fn waiting_cold_lifetime_read_precedes_repeated_period_revalidation() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let revalidation = ResponseGate::default();
    let response_revalidation = revalidation.clone();
    let periods = Arc::new(AtomicUsize::new(0));
    let observed = periods.clone();
    let peer = Peer::start(
        directory.path(),
        &directory.path().join("home"),
        move |params| {
            if params["fromAt"] == 10 {
                if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                    response_gate.wait();
                } else {
                    response_revalidation.wait();
                }
                response(params, 20, 135)
            } else {
                response(params, 20, 270)
            }
        },
    );
    let release = gate.release_on_drop();
    let release_revalidation = revalidation.release_on_drop();
    let api = CollectorApi::default();
    let read = |start, budget| {
        api.summary(
            &peer.source,
            Some(KEY),
            None,
            true,
            start,
            20,
            Instant::now() + budget,
        )
    };

    assert_eq!(
        read(10, Duration::from_millis(100)).err().as_deref(),
        Some("api_refresh_pending")
    );
    assert_eq!(
        read(0, Duration::from_millis(100)).err().as_deref(),
        Some("api_source_busy")
    );
    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    expire_completed_summaries(&api);
    // Browser polls the period first. Its saved result must remain visible,
    // while its revalidation yields to the lifetime query waiting for data.
    let period = read(10, Duration::from_secs(2)).unwrap();
    assert_eq!(period.report.provider_tokens[0].measured_tokens, 135);
    let lifetime = read(0, Duration::from_secs(2));
    release_revalidation.release();
    let lifetime = lifetime.expect("a cached period must not starve a waiting lifetime read");
    assert_eq!(lifetime.report.provider_tokens[0].measured_tokens, 270);
    assert_eq!(lifetime.report.time_range.as_ref().unwrap().start_ms, 0);
    assert_eq!(periods.load(Ordering::SeqCst), 1);
}

#[test]
fn cold_waiter_hints_are_bounded_expire_and_preserve_source_isolation() {
    use crate::usage_api_fixture::{Peer, ResponseGate};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let gate = ResponseGate::default();
    let response_gate = gate.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let a = Peer::start(&left, &left.join("home"), move |params| {
        observed.fetch_add(1, Ordering::SeqCst);
        response_gate.wait();
        response(params, 20, 135)
    });
    let (entered_source, entered) = std::sync::mpsc::channel();
    let b = Peer::start(&right, &right.join("home"), move |params| {
        entered_source.send(()).unwrap();
        response(params, 20, 270)
    });
    let release = gate.release_on_drop();
    let api = CollectorApi::default();
    let read = |source: &crate::config::CodexUsageSource, end, budget| {
        api.summary(
            source,
            Some(KEY),
            None,
            true,
            10,
            end,
            Instant::now() + budget,
        )
    };
    assert_eq!(
        read(&a.source, 20, Duration::from_millis(100))
            .err()
            .as_deref(),
        Some("api_refresh_pending")
    );
    for end in 21..21 + MAX_CACHED as u64 + 1 {
        assert_eq!(
            read(&a.source, end, Duration::ZERO).err().as_deref(),
            Some("api_source_busy")
        );
    }
    {
        let state = api.0.0.lock().unwrap();
        assert_eq!(state.cold_waiters.len(), MAX_CACHED);
        assert!(state.pending_bytes() <= MAX_INFLIGHT_BYTES);
    }
    let independent = read(&b.source, 20, Duration::from_secs(2)).unwrap();
    assert_eq!(independent.report.provider_tokens[0].measured_tokens, 270);
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    expire_completed_summaries(&api);
    let independent = read(&b.source, 20, Duration::from_secs(2)).unwrap();
    assert_eq!(independent.report.provider_tokens[0].measured_tokens, 270);
    entered
        .recv_timeout(Duration::from_secs(2))
        .expect("another source's waiters must not block revalidation");

    release.release();
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    {
        let mut state = api.0.0.lock().unwrap();
        for waiter in state.cold_waiters.values_mut() {
            // Advance only retained waiter age, not request or source time.
            // An abandoned poll must expire without a test timer delay.
            waiter.touched = Instant::now() - COLD_WAITER_FOR;
        }
    }
    expire_completed_summaries(&api);
    let stale = read(&a.source, 20, Duration::from_secs(2)).unwrap();
    assert_eq!(stale.report.provider_tokens[0].measured_tokens, 135);
    assert!(api.wait_until_idle(Instant::now() + Duration::from_secs(2)));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "expired waiters must release the revalidation turn"
    );
    assert!(api.0.0.lock().unwrap().cold_waiters.is_empty());
}

#[test]
fn usage_repository_keeps_only_measured_headlines_when_detail_fails() {
    use crate::automation_test_support::{Fixture, START, WEEK};
    use crate::usage_api_fixture::{Peer, headline_response};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let mut fixture = Fixture::new();
    for mode in [
        "measured",
        "old_empty",
        "old_prefix",
        "unknown",
        "duplicate",
        "unsupported",
        "filtered",
        "filtered_valid_headline",
        "filtered_invalid_contract",
        "filtered_coverageState",
        "filtered_coverage_state",
        "filtered_unavailable_report",
        "filtered_stale_bad_params",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let filtered = mode.starts_with("filtered");
        let stale = mode == "filtered_stale_bad_params";
        let prime = AtomicBool::new(stale);
        let mut cap = capability();
        cap["supportsTokenHeadlines"] = json!(mode != "unsupported");
        if filtered {
            cap["worktreeAttributionVersion"] = json!(1);
        }
        let clock = Arc::new(AtomicU64::new(START + WEEK));
        let source_clock = clock.clone();
        let peer = Peer::with_reply_mode(
            root,
            &root.join("source"),
            Some(cap),
            true,
            move |params| {
                if params["includeReview"] == true {
                    if prime.swap(false, Ordering::SeqCst) {
                        let mut value = response(params, START + WEEK, 135);
                        value["report"]["worktreeAttributionVersion"] = json!(1);
                        value["report"]["filters"] = json!({"repositoryId":KEY,"worktreeKeys":null,"includeUnassigned":false});
                        value["report"]["coverage"]["state"] = json!("unavailable");
                        return json!({"id":2,"result":value});
                    }
                    if stale {
                        return json!({"id":2,"error":{"code":-32602,"message":"private-source-detail"}});
                    }
                    source_clock.store(START + WEEK + 10_000, Ordering::SeqCst);
                    if mode == "filtered_invalid_contract" {
                        return json!({"id":2,"result":{"private":"private-source-detail"}});
                    }
                    if let Some(field) = mode.strip_prefix("filtered_")
                        && field != "valid_headline"
                    {
                        let mut value = response(params, START + WEEK, 135);
                        value["report"]["worktreeCoverage"] = json!({
                            "assignedOperationCount":2,"unassignedOperationCount":0,
                            "assignedTokenObservationCount":2,"unassignedTokenObservationCount":0
                        });
                        if field == "unavailable_report" {
                            value["report"]["coverage"]["state"] = json!("unavailable");
                        } else {
                            // The negotiated source is a string. Neither
                            // object spelling can authorize a measurement.
                            value["source"] = json!({ (field): "unavailable" });
                        }
                        return json!({"id":2,"result":value});
                    }
                    return json!({"id":2,"error":{"code":-32603,"message":"private-source-message","data":"private-source-detail"}});
                }
                let mut value = headline_response(params, START + WEEK);
                if mode == "filtered_valid_headline" {
                    value["report"]["worktreeAttributionVersion"] = json!(1);
                    value["report"]["filters"] =
                        json!({"repositoryId":KEY,"worktreeKeys":null,"includeUnassigned":false});
                    value["report"]["coverage"]["worktrees"] = json!("deferred");
                }
                if matches!(mode, "old_empty" | "old_prefix") {
                    value["snapshot"]["watermarkAtMs"] = json!(START);
                    value["snapshot"]["updatedAtMs"] = json!(START);
                    value["snapshot"]["freshness"] = json!("stale");
                    value["snapshot"]["pendingEntries"] = json!(100);
                }
                if mode == "old_empty" {
                    value["report"]["coverage"]["state"] = json!("unobserved");
                    value["report"]["coverage"]["hasGaps"] = json!(true);
                    for token in value["report"]["providerTokens"].as_array_mut().unwrap() {
                        token["observationCount"] = json!(0);
                        token["unknownObservations"] = json!(0);
                        token["measuredTokens"] = json!(0);
                        token["exactTokens"] = Value::Null;
                    }
                } else if mode == "unknown" {
                    value["report"]["providerTokens"][0]["exactTokens"] = Value::Null;
                    value["report"]["providerTokens"][0]["unknownObservations"] = json!(1);
                } else if mode == "duplicate" {
                    let tokens = value["report"]["providerTokens"].as_array_mut().unwrap();
                    tokens.push(tokens[0].clone());
                }
                json!({"id":2,"result":value})
            },
        );
        fixture.config.codex_usage_sources = vec![peer.source.clone()];
        let service = UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
            Arc::new(MovingClock(clock)),
        );
        let read = |wait_for_refresh| {
            service
                .repository(devcoordinator2_api::params::UsageRepository {
                    repository_id: "project-alpha".into(),
                    range: UsageRange::Hours24,
                    worktree_ids: None,
                    include_unassigned: !filtered,
                    wait_for_refresh,
                })
                .unwrap()
        };
        if stale {
            // A saved reply without attribution cannot hide a new RPC
            // failure when the same assigned-only query is revalidated.
            let (start, end, _, _) = usage_window(&UsageRange::Hours24, START + WEEK);
            let summary = || {
                service
                    .usage
                    .api
                    .summary(
                        &peer.source,
                        Some(KEY),
                        None,
                        false,
                        start,
                        end,
                        Instant::now() + API_BUDGET,
                    )
                    .unwrap()
            };
            assert!(summary().report.worktree_coverage.is_none());
            service.expire_collector_cache();
            let _ = summary();
            assert!(service.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
        }
        read(false);
        let report = read(true);
        assert!(
            service
                .usage
                .cache
                .wait_until_idle(Instant::now() + Duration::from_secs(3))
        );
        assert!(service.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
        let coverage = &report.coverage;
        assert_eq!(
            report
                .worktree_scope
                .as_ref()
                .unwrap()
                .attribution_available,
            mode == "filtered_valid_headline",
            "{mode}"
        );
        let expected = match mode {
            "filtered_invalid_contract" | "filtered_coverageState" | "filtered_coverage_state" => {
                "api_contract_unsupported"
            }
            "filtered_unavailable_report" => "worktree_attribution_unavailable",
            "filtered_stale_bad_params" => "api_params_invalid",
            _ => "api_source_unavailable",
        };
        assert_eq!(
            coverage.unavailable_reasons.get(expected),
            Some(&1),
            "{mode} {expected} in {:?}",
            coverage.unavailable_reasons
        );
        assert!(coverage.loading.is_none());
        assert_eq!(
            coverage.snapshot.as_ref().unwrap().refresh_failed,
            mode != "filtered_unavailable_report"
        );
        let wire = serde_json::to_value(&report).unwrap();
        assert!(!wire.to_string().contains("private-source"));
        if matches!(mode, "measured" | "filtered_valid_headline") {
            assert_eq!(report.totals.total_tokens, Some(120));
            assert_eq!(report.totals.input_tokens, Some(100));
            assert_eq!(report.totals.model_requests, None);
            assert_eq!(report.totals.operations, None);
            assert_eq!(report.totals.tool_calls, None);
            assert_eq!(report.totals.cost.estimated_usd_micros, None);
            assert_eq!(report.totals.cost.status, "unavailable");
            assert_eq!(
                report.totals.cost.unavailable_reasons["unavailable_collectors"],
                1
            );
            assert_eq!(report.totals.cost.cache_write_tokens, None);
            assert_eq!(report.totals.cost.uncached_input_tokens, None);
            for (name, value) in [
                ("input_tokens", 100),
                ("cached_input_tokens", 80),
                ("output_tokens", 20),
                ("reasoning_tokens", 5),
            ] {
                assert_eq!(wire["totals"][name], value);
                assert_eq!(wire["totals"]["cost"][name], value);
            }
            assert_eq!(coverage.available_collectors, 1);
            assert_eq!(report.series.len(), 24);
            assert!(report.activities.is_empty());
            assert!(report.models.is_empty() && report.outcomes.is_empty());
            assert!(report.tools.outcomes.is_empty() && report.tools.families.is_empty());
            assert_eq!(report.time.execution_wall.unknown_intervals, 1);
            assert!(
                report
                    .series
                    .iter()
                    .all(|point| point.total_tokens.is_none()
                        && point.coverage == CoverageState::Partial)
            );
            assert_eq!(
                coverage.unavailable_reasons.get("detail_unavailable"),
                Some(&1)
            );
            assert_eq!(coverage.state, CoverageState::Partial);
            assert!(coverage.has_gaps);
        } else {
            assert_eq!(report.totals.total_tokens, None, "{mode}");
            assert_eq!(coverage.state, CoverageState::Unavailable, "{mode}");
        }
        let requests = peer.requests.lock().unwrap();
        let summaries = requests
            .iter()
            .filter(|request| request["method"] == "localUsage/summary")
            .map(|request| &request["params"])
            .collect::<Vec<_>>();
        assert_eq!(
            summaries.len(),
            if mode == "unsupported"
                || (filtered && !stale && !matches!(mode, "filtered" | "filtered_valid_headline"))
            {
                1
            } else {
                2
            },
            "{mode}"
        );
        for (index, request) in summaries.iter().enumerate() {
            assert_eq!(request["includeReview"], stale || index == 0);
            assert_eq!(request["includeUnassigned"], !filtered);
            assert_eq!(request["repositoryKey"], KEY);
            assert_eq!(
                request["fromAt"],
                usage_window(&UsageRange::Hours24, START + WEEK).0
            );
            assert_eq!(request["toAt"], START + WEEK);
        }
    }
}

#[test]
fn usage_repository_retry_consumes_completed_query_after_clock_advances() {
    use crate::automation_test_support::{Fixture, START, WEEK};
    use crate::usage_api_fixture::{Peer, ResponseGate};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    for (range, supports_headlines) in [
        (UsageRange::Hours24, false),
        (UsageRange::Days7, false),
        (UsageRange::Days30, false),
        (UsageRange::Hours24, true),
    ] {
        let mut fixture = Fixture::new();
        let root = fixture._temporary.path();
        let first = ResponseGate::default();
        let first_response = first.clone();
        let later = ResponseGate::default();
        let later_response = later.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let mut cap = capability();
        if supports_headlines {
            cap["supportsTokenHeadlines"] = json!(true);
        }
        let peer = Peer::with_interleaved_messages(
            root,
            &root.join("usage-source"),
            Some(cap),
            notification_burst(),
            move |params| {
                let first_hour = params["fromAt"].as_u64().unwrap();
                let last_hour = (START + WEEK) / 3_600_000 * 3_600_000;
                if params["includeReview"] == false {
                    let mut value =
                        crate::usage_api_fixture::headline_response(params, START + WEEK);
                    value["report"]["providerTokenHours"] = json!([{
                        "startMs":last_hour, "measuredTokens":120, "observationCount":1, "unknownObservations":0
                    }]);
                    return Ok(value);
                }
                if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                    first_response.wait();
                } else {
                    later_response.wait();
                }
                let mut value = response(params, START + WEEK, 135);
                value["report"]["providerTokenHours"] = json!([
                    {"startMs":first_hour, "measuredTokens":0, "observationCount":1, "unknownObservations":0},
                    {"startMs":last_hour, "measuredTokens":135, "observationCount":1, "unknownObservations":0,
                     "phases":{"implementation":110,"testing":20}}
                ]);
                Ok(value)
            },
        );
        let release_first = first.release_on_drop();
        let release_later = later.release_on_drop();
        fixture.config.codex_usage_sources = vec![peer.source.clone()];
        let clock = Arc::new(AtomicU64::new(START + WEEK));
        let service = UsageService::with_clock(
            fixture.config.clone(),
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
            Arc::new(MovingClock(clock.clone())),
        );
        let params = |wait_for_refresh| devcoordinator2_api::params::UsageRepository {
            repository_id: "project-alpha".into(),
            range: range.clone(),
            worktree_ids: None,
            include_unassigned: true,
            wait_for_refresh,
        };
        let cold = service.repository(params(false)).unwrap();
        if supports_headlines && cold.totals.total_tokens.is_some() {
            assert_eq!(cold.totals.total_tokens, Some(120));
            assert_eq!(cold.coverage.state, CoverageState::Partial);
        } else {
            assert_eq!(cold.totals.total_tokens, None);
        }
        assert!(
            service
                .usage
                .cache
                .wait_until_idle(Instant::now() + Duration::from_secs(3))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if supports_headlines {
            let pending = service.repository(params(false)).unwrap();
            assert_eq!(pending.totals.total_tokens, Some(120));
            let last = pending.series.last().unwrap();
            assert_eq!(last.total_tokens, Some(120));
            assert_eq!(last.phases["unattributed"], 120);
            assert_eq!(pending.totals.model_requests, None);
            assert_eq!(pending.coverage.state, CoverageState::Partial);
            assert!(pending.coverage.loading.is_some());
            assert!(pending.coverage.snapshot.as_ref().unwrap().refreshing);
            assert!(
                pending
                    .coverage
                    .unavailable_reasons
                    .contains_key("api_refresh_pending")
            );
            assert!(
                service
                    .usage
                    .cache
                    .wait_until_idle(Instant::now() + Duration::from_secs(3))
            );
        }
        release_first.release();
        assert!(service.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
        if supports_headlines {
            // A completed detail read can be waiting for its first display
            // continuation while a large list passes through the same bounded
            // source cache. The user must not have to run that rich read twice.
            let views = intervals::CollectionViews::default();
            let (start, end, _, _) = usage_window(&range, START + WEEK);
            for index in 0..=MAX_CACHED {
                let key = format!("repo_{index:040x}");
                let row = service
                    .usage
                    .api
                    .collection_headline(
                        &peer.source,
                        &views,
                        &key,
                        start,
                        end,
                        Instant::now() + API_BUDGET,
                    )
                    .unwrap();
                assert!(matches!(row.report.counts, Counts::Deferred));
            }
            assert!(service.usage.api.0.0.lock().unwrap().entries.len() <= MAX_CACHED);
        }
        clock.store(START + WEEK + 10_000, Ordering::SeqCst);

        let refreshed = service.repository(params(true)).unwrap();
        release_later.release();
        assert!(
            !serde_json::to_string(&refreshed)
                .unwrap()
                .contains("fixture-update")
        );
        assert_eq!(
            refreshed.totals.total_tokens,
            Some(135),
            "Usage retry must consume its completed earlier cutoff before starting a new cutoff"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a moving wall clock must not abandon the completed source query"
        );
        assert_eq!(refreshed.generated_at_ms, START + WEEK + 10_000);
        assert_eq!(
            refreshed.coverage.snapshot.as_ref().unwrap().updated_at_ms,
            Some(START + WEEK),
            "producer generation time is independent of a later report assembly"
        );
        let (start, _, bucket, count) = usage_window(&range, START + WEEK);
        let last = usize::try_from((START + WEEK - 1 - start) / bucket).unwrap();
        assert_eq!(refreshed.series[0].total_tokens, Some(0), "observed zero");
        assert_eq!(refreshed.series[1].total_tokens, None, "absent hour");
        assert_eq!(refreshed.series[last].total_tokens, Some(135));
        assert_eq!(refreshed.series[last].phases["implementation"], 110);
        assert_eq!(refreshed.series[last].phases["testing"], 20);
        assert_eq!(refreshed.series[last].phases["unattributed"], 5);
        assert_eq!(
            refreshed
                .series
                .iter()
                .filter_map(|row| row.total_tokens)
                .sum::<u64>(),
            135
        );
        let record = RepositoryRecord {
            repository_id: "project-alpha".into(),
            display_name: "Project Alpha".into(),
            root_path: fixture.repository.clone(),
        };
        let now = START + WEEK + 10_000;
        let aligned_end = now.div_ceil(bucket) * bucket;
        // Progress and chart callers share the token display entry. They must
        // consume that entry's original cutoff as well as the full detail entry.
        service
            .usage
            .repository_buckets(
                &record,
                range.clone(),
                bucket,
                count,
                now,
                aligned_end,
                true,
            )
            .unwrap();
        assert!(
            service
                .usage
                .cache
                .wait_until_idle(Instant::now() + Duration::from_secs(2))
        );
        let bucketed = service
            .usage
            .repository_buckets(
                &record,
                range.clone(),
                bucket,
                count,
                now,
                aligned_end,
                true,
            )
            .unwrap();
        assert_eq!(bucketed.totals.total_tokens, Some(135));
        assert_eq!(bucketed.series, refreshed.series);
        assert_eq!(bucketed.generated_at_ms, now);
        assert_eq!(
            bucketed.coverage.snapshot.as_ref().unwrap().updated_at_ms,
            Some(START + WEEK)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let requests = peer.requests.lock().unwrap();
        let capabilities = &requests[0]["params"]["capabilities"];
        assert_eq!(capabilities["experimentalApi"], true);
        let opt_out: Vec<_> = capabilities["optOutNotificationMethods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap())
            .collect();
        assert_eq!(opt_out.len(), 91);
        assert!(opt_out.windows(2).all(|pair| pair[0] < pair[1]));
        for method in [
            "account/login/completed",
            "command/exec/outputDelta",
            "error",
            "item/agentMessage/delta",
            "item/commandExecution/outputDelta",
            "item/reasoning/textDelta",
            "rawResponse/completed",
            "rawResponseItem/completed",
            "remoteControl/status/changed",
            "thread/closed",
            "thread/goal/cleared",
            "thread/goal/updated",
            "thread/readState/changed",
            "thread/started",
            "thread/status/changed",
            "thread/tokenUsage/updated",
        ] {
            assert!(opt_out.contains(&method), "{method}");
        }
        let summaries = requests
            .iter()
            .filter(|request| request["method"] == "localUsage/summary")
            .collect::<Vec<_>>();
        let (detail, list) = summaries.split_at(if supports_headlines { 2 } else { 1 });
        for (index, request) in detail.iter().enumerate() {
            assert_eq!(request["params"]["repositoryKey"], KEY);
            assert_eq!(request["params"]["fromAt"], start);
            assert_eq!(request["params"]["toAt"], START + WEEK);
            assert_eq!(request["params"]["includeReview"], index == 0);
            assert_eq!(request["params"]["includeUnassigned"], true);
        }
        assert_eq!(
            list.len(),
            if supports_headlines {
                MAX_CACHED + 1
            } else {
                0
            }
        );
        for (index, request) in list.iter().enumerate() {
            assert_eq!(
                request["params"]["repositoryKey"],
                format!("repo_{index:040x}")
            );
            assert_eq!(request["params"]["includeReview"], false);
            assert_eq!(request["params"]["expectedSnapshot"].is_string(), index > 0);
        }
        assert!(service.wait_for_collector_refresh(Instant::now() + Duration::from_secs(2)));
    }
}
