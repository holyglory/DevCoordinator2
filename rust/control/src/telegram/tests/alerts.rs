use super::*;
use crate::agent_hub::AgentHubService;
use crate::agent_runtime::AgentRuntime;
use crate::persistent_agent::PersistentAgentService;

pub(super) fn subscribe_project(world: &World) {
    world.database.call(|db|{
        db.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
            VALUES('r1','/never-forward','Test controls','t',1000,'t')",[])?;
        Ok(())
    }).unwrap();
    world
        .service
        .subscribe(World::subscription(77, "repository:r1"))
        .unwrap();
}

pub(super) fn development(test: &str, index: usize) -> TelegramEvent {
    development_with_databases(test, index, vec![])
}

pub(super) fn development_with_databases(
    test: &str,
    index: usize,
    database_incidents: Vec<crate::test_databases::DatabaseIncident>,
) -> TelegramEvent {
    use devcoordinator2_api::{
        params::ValidationTier,
        results::{ProofKind, TestStatus},
    };
    TelegramEvent::from(crate::test_lifecycle::TestLifecycleEvent {
        reply_origin: None,
        database_incidents,
        requester: Value::Null,
        remote_checks: vec![(
            "graphics".into(),
            2,
            devcoordinator2_api::results::RemoteRole::Execute,
        )],
        kind: "test.finished",
        run_id: format!("run-{index}"),
        test: test.into(),
        status: Some(TestStatus::Failed),
        exit_code: Some(1),
        repository_id: "r1".into(),
        worktree_id: "wt1".into(),
        duration_seconds: Some(2.5),
        caller_uid: 12345,
        client: "codex".into(),
        requested_tier: Some(ValidationTier::Development),
        proof: Some(ProofKind::Selected),
        cleanup_failed: false,
        termination_reason: None,
    })
    .with("message", "never-forward")
    .with("database_incidents", json!([{"storage": "never-forward"}]))
    .with("stdout", "never-forward")
    .with("caller_uid", "never-forward")
}

#[test]
fn busy_agent_reads_the_exact_group_once_without_losing_idle_diagnostics() {
    use notifications::{Diagnostic, pending_diagnostics, read_diagnostic};

    let world = World::new();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let deliver = || rt.block_on(world.service.deliver_once()).unwrap();
    let now = || timestamp(world.clock.now_utc()).unwrap();
    let list = |after, limit| {
        world
            .database
            .transaction(|tx| pending_diagnostics(tx, &now(), after, limit))
            .unwrap()
    };
    let read = |item: &Diagnostic, answer: Option<&str>| {
        world
            .database
            .transaction(|tx| read_diagnostic(tx, &now(), item.id, &item.body, answer))
    };
    let next = || world.service.next_notification().unwrap();
    let announcement = r#"{"decision":"notify","summary":"This needs attention.","next_step":"Review it before publishing."}"#;
    let health = TelegramEvent::new("alert.opened")
        .with("alert_kind", "host_disk")
        .with("message", "never-forward");
    world.link_admin(77);
    assert_eq!(deliver(), 1);
    // The agent sees a real diagnostic even without a single subscriber.
    assert_eq!(world.service.enqueue_event(&health).unwrap(), 0);
    assert_eq!(deliver(), 0);
    let active = list(0, 1).pop().unwrap();
    assert_eq!(active.kind, "alert.opened");
    assert!(active.body.contains("free space"));
    let host: Value = serde_json::from_str(&active.body).unwrap();
    assert_eq!(host["context"]["scope"], "server");
    assert!(host["context"]["responsible_chat"].is_null());
    assert!(!active.body.contains("never-forward"));
    assert_eq!(next().unwrap().0, active.id);
    assert!(
        world
            .service
            .claim_turn(state.settings().unwrap().revision, None, Some(active.id))
            .unwrap()
    );
    assert!(!read(&active, None).unwrap());
    assert!(list(0, 1).is_empty());

    // No dispatch while busy. Even a diagnostic without routing scope
    // remains available, regardless of outbox cleanup and elapsed time.
    let unscoped = TelegramEvent::new("component.failed").with("name", "web");
    assert_eq!(world.service.enqueue_event(&unscoped).unwrap(), 0);
    let waiting = list(0, 1).pop().unwrap();
    assert_eq!(waiting.kind, "component.failed");
    assert!(next().is_none());
    // Both access checks apply again when acknowledging a listed item.
    // Events arriving under a filter are not backfilled if it is removed.
    let mut settings = state.settings().unwrap();
    settings.event_filters.push(waiting.kind.clone());
    let mut settings = state.save_settings(settings, "fixture").unwrap();
    assert!(list(0, 1).is_empty());
    assert!(!read(&waiting, None).unwrap());
    assert_eq!(world.service.enqueue_event(&unscoped).unwrap(), 0);
    settings.event_filters.clear();
    settings.chat_allowlist = vec![78];
    let mut settings = state.save_settings(settings, "fixture").unwrap();
    assert!(list(0, 1).is_empty());
    assert!(!read(&waiting, None).unwrap());
    settings.chat_allowlist = vec![77];
    state.save_settings(settings, "fixture").unwrap();
    assert_eq!(list(0, 10).len(), 1);
    subscribe_project(&world);
    let database = crate::test_databases::DatabaseIncident::new(
        "types".into(),
        crate::repository_config::PostgresStorage::Memory,
    );
    assert_eq!(
        world
            .service
            .enqueue_event(&development_with_databases("types", 1, vec![database]))
            .unwrap(),
        1
    );
    let first = list(waiting.id, 1).pop().unwrap();
    assert!(list(first.id, 1).is_empty());
    assert_eq!(
        world
            .service
            .enqueue_event(&development("browser", 2))
            .unwrap(),
        1
    );
    // A burst of later runs must not evict the database incident from the
    // review before the agent can decide what to do with it.
    for index in 3..=13 {
        assert_eq!(
            world
                .service
                .enqueue_event(&development("browser", index))
                .unwrap(),
            1
        );
    }
    assert!(!read(&first, None).unwrap());
    let group = list(waiting.id, 1).pop().unwrap();
    assert_eq!(group.id, first.id);
    assert!(group.body.contains("types") && group.body.contains("browser"));
    let grouped: Value = serde_json::from_str(&group.body).unwrap();
    assert_eq!(grouped["count"], 12);
    assert_eq!(grouped["runs"][0]["run_id"], "run-1");
    assert_eq!(grouped["runs"][11]["run_id"], "run-12");
    assert_eq!(
        grouped["runs"][0]["database_incidents"][0]["storage"],
        "memory"
    );
    assert!(grouped["runs"][1].get("database_incidents").is_none());
    assert!(!group.body.contains("never-forward"));
    assert!(read(&group, Some(r#"{"decision":"quiet","chat_id":77}"#)).is_err());
    assert_eq!(world.outbox_count(), 0);
    assert!(read(&group, None).unwrap());
    assert!(!read(&group, Some(announcement)).unwrap());
    assert_eq!(world.outbox_count(), 0);
    assert_eq!(state.session().unwrap().event_cursor, group.id as u64);
    let remaining = list(group.id, 1).pop().unwrap();
    let facts: Value = serde_json::from_str(&remaining.body).unwrap();
    assert_eq!(facts["count"], 1);
    assert_eq!(facts["runs"][0]["run_id"], "run-13");
    assert!(facts["runs"][0].get("database_incidents").is_none());
    assert!(read(&remaining, Some(r#"{"decision":"quiet"}"#)).unwrap());
    assert_eq!(deliver(), 0);

    // An explicit choice can send or suppress even a critical notice.
    // The active request remains unchanged.
    let urgent = development("export", 3).with("cleanup_failed", true);
    for decision in [Some(announcement), None] {
        assert_eq!(world.service.enqueue_event(&urgent).unwrap(), 1);
        let item = list(group.id, 1).pop().unwrap();
        assert!(read(&item, decision).unwrap());
        assert_eq!(deliver(), u32::from(decision.is_some()));
        if decision.is_some() {
            let sent = world.http.sent().pop().unwrap();
            assert_eq!(sent["chat_id"], 77);
            let text = sent["text"].as_str().unwrap();
            assert!(text.contains("This needs attention."));
            assert!(!text.contains("cleanup"));
        }
    }
    // There is no deadline that can overrule a late choice.
    assert_eq!(world.service.enqueue_event(&urgent).unwrap(), 1);
    let late = list(group.id, 1).pop().unwrap();
    world.clock.advance(200);
    assert!(read(&late, Some(announcement)).unwrap());
    assert_eq!(deliver(), 1);
    let sent = world.http.sent().pop().unwrap();
    let text = sent["text"].as_str().unwrap();
    assert!(text.contains("This needs attention."));
    assert!(!text.contains("cleanup"));
    assert_eq!(deliver(), 0);
    world
        .service
        .finish_notification(active.id, Some("agent-session"), Some(announcement))
        .unwrap();
    assert_eq!(next().unwrap().0, waiting.id);
    assert!(
        world
            .service
            .claim_turn(state.settings().unwrap().revision, None, Some(waiting.id))
            .unwrap()
    );
    world
        .service
        .finish_notification(waiting.id, Some("agent-session"), Some(announcement))
        .unwrap();
    assert!(next().is_none());
    assert!(list(0, 10).is_empty());
    assert_eq!(world.outbox_count(), 0);
}

#[test]
fn installer_reviews_survive_a_busy_agent_and_restart_without_fallback() {
    use crate::test_admission::installer::{Observation, Operation, Phase, Report, record};
    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    let runtime = world._temporary.path().join("run");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
    let uid = rustix::process::geteuid().as_raw();
    let restart = || {
        let mut service = TelegramService::with_dependencies(
            world.database.clone(),
            Some(world.http.clone()),
            world.clock.clone(),
            Arc::new(TestRandom),
        );
        service.installer = Some(Arc::new(installer::Source::new(&runtime, uid)));
        service
    };
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let hub = AgentHubService::new(world.database.clone()).unwrap();
    let settings = state.settings().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    world.link_admin(77);
    assert_eq!(rt.block_on(world.service.deliver_once()).unwrap(), 1);
    world
        .service
        .subscribe(World::subscription(77, SCOPE_SERVER))
        .unwrap();
    let service = restart();
    let step = |service: &TelegramService| {
        service
            .maintenance_step(false, StdDuration::from_secs(3))
            .unwrap()
    };
    assert!(service.claim_hub(settings.revision, "hub-busy").unwrap());
    let mut turn = inbox::Turn::new(&service, &hub, &settings, "hub-busy".into(), None);
    let mut call = |value| rt.block_on(turn.handle(value));
    let busy = Report {
        verified_pid: Some(std::process::id()),
        transaction_sha256: Some("d".repeat(64)),
        installed_commit: Some("a".repeat(40)),
        requested_commit: Some("b".repeat(40)),
        observation: Observation::Busy {
            operation: Operation::Activation,
            target_commit: Some("c".repeat(40)),
        },
    };
    // Two distinct conflicts and multiple phases between worker steps.
    for _ in 0..3 {
        record(&runtime, uid, busy.clone());
    }
    record(
        &runtime,
        uid,
        Report {
            verified_pid: None,
            observation: Observation::Checkout {},
            ..busy.clone()
        },
    );
    for phase in [Phase::Draining, Phase::Switching, Phase::Failed] {
        record(
            &runtime,
            uid,
            Report {
                observation: Observation::Maintenance {
                    phase,
                    wait_deadline_at_ms: None,
                    estimated_switch_ms: None,
                    reopened_at_ms: None,
                    active_count: None,
                },
                ..busy.clone()
            },
        );
    }
    assert_eq!(step(&service), 0);
    assert_eq!(step(&service), 0);
    world.clock.advance(600);
    assert_eq!(step(&restart()), 0);
    assert!(service.next_notification().unwrap().is_none());
    assert_eq!(world.outbox_count(), 0);
    let page = call(json!({})).unwrap();
    let diagnostics = page["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    let conflict = &diagnostics[0];
    assert_eq!(conflict["kind"], "installer.conflict");
    assert_eq!(conflict["facts"]["subscriber_count"], 1);
    let reports = &conflict["facts"]["context"]["installer"];
    assert_eq!(reports.as_array().unwrap().len(), 2);
    assert_eq!(reports[0]["report"], json!(busy));
    assert_eq!(reports[1]["report"]["observation"]["reason"], "checkout");
    assert!(reports[1]["report"]["verified_pid"].is_null());
    assert!(!page.to_string().contains("boot_id"));
    let phases = &diagnostics[1]["facts"]["context"]["installer"];
    assert_eq!(phases.as_array().unwrap().len(), 3);
    assert_eq!(phases[2]["report"]["observation"]["phase"], "failed");
    let quiet = json!({"op":"diagnostic","id":conflict["id"],"version":conflict["version"]});
    assert_eq!(call(quiet.clone()).unwrap()["read"], true);
    assert!(call(quiet).is_err());
    service.finish_turn(Some("same-session"), None).unwrap();
    let resumed = restart();
    assert_eq!(step(&resumed), 0);
    let (id, kind, _) = resumed.next_notification().unwrap().unwrap();
    assert_eq!(kind, "installer.maintenance");
    assert!(
        resumed
            .claim_turn(settings.revision, None, Some(id))
            .unwrap()
    );
    resumed
        .finish_notification(id, None, Some("NO_REPLY"))
        .unwrap();
    assert_eq!(step(&restart()), 0);
    assert!(service.next_notification().unwrap().is_none());
    let mut filtered = state.settings().unwrap();
    filtered.event_filters.push("installer.conflict".into());
    let mut filtered = state.save_settings(filtered, "fixture").unwrap();
    record(
        &runtime,
        uid,
        Report {
            verified_pid: None,
            observation: Observation::UnknownOwner {},
            ..busy.clone()
        },
    );
    assert_eq!(step(&service), 0);
    filtered.event_filters.clear();
    state.save_settings(filtered, "fixture").unwrap();
    assert_eq!(step(&restart()), 0);
    assert!(service.next_notification().unwrap().is_none());
    assert_eq!(world.outbox_count(), 0);
}

#[test]
fn subscriber_scope_survives_review_interruption_retry_and_late_results() {
    let world = World::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let deliver = || rt.block_on(world.service.deliver_once()).unwrap();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    world.link_admin(77);
    assert_eq!(deliver(), 1);
    subscribe_project(&world);
    let subscribe = |id, scope| {
        world
            .service
            .subscribe(World::subscription(id, scope))
            .unwrap()
    };
    world
        .database
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO users(user_id,email,administrator,created_at,created_by)
            VALUES('viewer','viewer@example.test',0,'t','fixture')",
                [],
            )?;
            tx.execute(
                "INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by)
            VALUES('viewer','d1','viewer','t','fixture')",
                [],
            )?;
            tx.execute(
                "INSERT INTO telegram_chats(chat_id,email,linked_at)
            VALUES(78,'owner@example.test','t'),(79,'viewer@example.test','t')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    subscribe(77, "deployment:d1");
    subscribe(78, "repository:other");
    subscribe(79, "deployment:d1");

    let claim = || {
        let (id, _, body) = world.service.next_notification().unwrap().unwrap();
        assert!(!body.contains("never-forward"));
        assert!(!body.contains("owner@example.test"));
        assert!(
            world
                .service
                .claim_turn(state.settings().unwrap().revision, None, Some(id))
                .unwrap()
        );
        id
    };
    let finish = |id, answer| {
        world
            .service
            .finish_notification(id, Some("agent-session"), Some(answer))
            .unwrap()
    };
    let announcement = r#"{"decision":"notify","summary":"A check needs attention.","next_step":"Review it before publishing."}"#;
    let critical = development("browser", 1)
        .with("tier", "pre-merge")
        .with("proof", "complete")
        .with("deployment_id", "d1");
    // The owner subscribes twice and another administrator is unrelated.
    assert_eq!(world.service.enqueue_event(&critical).unwrap(), 2);
    world.clock.advance(46);
    let id = claim();
    assert_eq!(deliver(), 0);
    finish(id, announcement);
    world.http.fail_sends(1);
    assert_eq!(deliver(), 1);
    assert_eq!(world.http.sent().last().unwrap()["chat_id"], 79);
    for scope in ["repository:r1", "deployment:d1"] {
        world
            .service
            .unsubscribe(World::subscription(77, scope))
            .unwrap();
        subscribe(77, scope);
    }
    world.clock.advance(4);
    assert_eq!(deliver(), 0);
    assert_eq!(world.outbox_count(), 0);

    // Revoke the viewer grant during review. The agent can also keep
    // a pre-merge failure quiet.
    assert_eq!(world.service.enqueue_event(&critical).unwrap(), 2);
    world.clock.advance(46);
    let id = claim();
    world
        .database
        .call(|db| {
            db.execute("DELETE FROM grants WHERE user_id='viewer'", [])?;
            Ok(())
        })
        .unwrap();
    finish(id, r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 0);

    // An interrupted review is retained for retry, never sent automatically.
    assert_eq!(world.service.enqueue_event(&critical).unwrap(), 1);
    world.clock.advance(46);
    claim();
    let runtime = AgentRuntime::new(
        state.clone(),
        world.service.clone(),
        AgentHubService::new(world.database.clone()).unwrap(),
        Path::new("/tmp/not-used.sock"),
    );
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    assert!(rt.block_on(runtime.step(shutdown)).unwrap());
    assert_eq!(deliver(), 0);
    assert!(state.session().unwrap().active_request_id.is_none());

    // Another diagnostic may be reviewed while the first is backing off.
    let cleanup = development("browser", 4).with("cleanup_failed", true);
    assert_eq!(world.service.enqueue_event(&cleanup).unwrap(), 1);
    let id = claim();
    world.clock.advance(121);
    assert_eq!(deliver(), 0);
    finish(id, announcement);
    assert_eq!(deliver(), 1);
    let interrupted = world.service.next_notification().unwrap().unwrap();
    assert!(interrupted.2.contains("retry_review"));
    finish(claim(), r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 0);

    // Even late reviews need explicit approval. Transport retries preserve
    // the approved wording and never create a second approval request.
    for retry in [false, true] {
        assert_eq!(world.service.enqueue_event(&cleanup).unwrap(), 1);
        world.clock.advance(121);
        if retry {
            world.http.fail_sends(1);
        }
        assert_eq!(deliver(), 0);
        let id = claim();
        finish(id, announcement);
        if retry {
            assert_eq!(deliver(), 0)
        }
        world.clock.advance(4);
        assert_eq!(deliver(), 1);
        let sent = world.http.sent().pop().unwrap();
        assert!(
            sent["text"]
                .as_str()
                .unwrap()
                .contains("A check needs attention.")
        );
        assert!(!sent["text"].as_str().unwrap().contains("cleanup"));
        assert!(world.service.next_notification().unwrap().is_none());
    }

    // Losing the last subscriber does not discard an unread diagnostic.
    assert_eq!(world.service.enqueue_event(&cleanup).unwrap(), 1);
    world
        .service
        .unsubscribe(World::subscription(77, "repository:r1"))
        .unwrap();
    world.clock.advance(121);
    assert_eq!(deliver(), 0);
    subscribe(77, "repository:r1");
    finish(claim(), announcement);
    assert_eq!(deliver(), 0);

    let urgent = development("browser", 5).with("termination", "memory_pressure");
    assert_eq!(world.service.enqueue_event(&urgent).unwrap(), 1);
    finish(claim(), r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 0);

    assert_eq!(world.service.enqueue_event(&critical).unwrap(), 1);
    world.clock.advance(46);
    finish(claim(), announcement);
    assert_eq!(deliver(), 1);
    assert!(
        world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("A check needs attention.")
    );
    assert!(world.service.next_notification().unwrap().is_none());

    // A selected test or retry can inherit the default release tier.
    for (index, proof) in ["selected", "retry"].iter().enumerate() {
        let check = development("types", index)
            .with("tier", "release")
            .with("proof", *proof);
        assert_eq!(world.service.enqueue_event(&check).unwrap(), 1);
    }
    assert_eq!(world.outbox_count(), 0);
    world.clock.advance(46);
    finish(claim(), r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 0);
    assert_eq!(world.outbox_count(), 0);

    // Malformed output is never a subscriber decision. Wait without a
    // fallback, retry the same item, and accept a later quiet decision.
    world.service.enqueue_event(&urgent).unwrap();
    let pending = claim();
    finish(pending, "Notify everyone");
    assert!(world.service.next_notification().unwrap().is_none());
    world.clock.advance(180);
    assert_eq!(deliver(), 0);
    assert_eq!(claim(), pending);
    finish(pending, "NO_REPLY");
    assert_eq!(deliver(), 0);

    // A settings change before completion revokes a pending decision.
    world.service.enqueue_event(&urgent).unwrap();
    let active = claim();
    let mut settings = state.settings().unwrap();
    settings.event_filters.push("test.finished".into());
    let mut settings = state.save_settings(settings, "fixture").unwrap();
    finish(active, announcement);
    assert_eq!(world.outbox_count(), 0);

    // With the agent disabled, no Coordinator diagnostic is delivered to Telegram.
    settings.event_filters.clear();
    settings.enabled = false;
    state.save_settings(settings, "fixture").unwrap();
    for index in 0..15 {
        assert_eq!(
            world
                .service
                .enqueue_event(&development("types", index))
                .unwrap(),
            0
        );
    }
    world
        .service
        .enqueue_event(&development("browser", 25).with("worktree_id", "wt2"))
        .unwrap();
    assert_eq!(world.outbox_count(), 0);
    assert_eq!(deliver(), 0);
    assert!(world.service.next_notification().unwrap().is_none());
}

#[test]
fn agent_controls_notification_delivery_without_deadline_fallback() {
    use notifications::{pending_diagnostics, read_diagnostic};

    let world = World::new();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _state = PersistentAgentService::new(world.database.clone()).unwrap();
    world.link_admin(77);
    assert_eq!(rt.block_on(world.service.deliver_once()).unwrap(), 1);
    subscribe_project(&world);
    let now = || timestamp(world.clock.now_utc()).unwrap();
    let list = |after| {
        world
            .database
            .transaction(|tx| pending_diagnostics(tx, &now(), after, 10))
            .unwrap()
    };

    // Enqueueing only wakes the agent. It never creates a Telegram outbox row.
    let event = development("agent-controlled", 1);
    assert_eq!(world.service.enqueue_event(&event).unwrap(), 1);
    assert_eq!(world.outbox_count(), 0);
    let item = list(0).pop().expect("agent diagnostic");
    assert!(
        world
            .database
            .transaction(|tx| {
                read_diagnostic(
                    tx,
                    &now(),
                    item.id,
                    &item.body,
                    Some(r#"{"decision":"quiet"}"#),
                )
            })
            .unwrap()
    );
    assert_eq!(world.outbox_count(), 0);
    assert_eq!(rt.block_on(world.service.deliver_once()).unwrap(), 0);

    // An explicit agent decision is the only path that creates a subscriber
    // delivery. Its text is the agent's bounded message, without a fallback
    // headline silently appended by the service.
    assert_eq!(world.service.enqueue_event(&event).unwrap(), 1);
    let item = list(0).pop().expect("second agent diagnostic");
    // Use the database transaction form above so this test does not depend on
    // a convenience API that could bypass the active agent lock.
    world
        .database
        .transaction(|tx| {
            read_diagnostic(
                tx,
                &now(),
                item.id,
                &item.body,
                Some(r#"{"decision":"notify","summary":"Please review this result.","next_step":"Open the check details."}"#),
            )
        })
        .unwrap();
    assert_eq!(world.outbox_count(), 1);
    assert_eq!(rt.block_on(world.service.deliver_once()).unwrap(), 1);
    let sent = world.http.sent().pop().unwrap();
    assert_eq!(
        sent["text"],
        "Please review this result.\nOpen the check details."
    );
}
