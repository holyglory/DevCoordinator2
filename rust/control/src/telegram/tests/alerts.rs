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
    use devcoordinator2_api::{
        params::ValidationTier,
        results::{ProofKind, TestStatus},
    };
    TelegramEvent::from(crate::test_lifecycle::TestLifecycleEvent {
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
    .with("stdout", "never-forward")
    .with("caller_uid", "never-forward")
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

    // Revoke the viewer grant during review. A pre-merge failure can never
    // be suppressed, even if the agent tries to treat it as routine.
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
    assert_eq!(deliver(), 1);
    let sent = world.http.sent().pop().unwrap();
    assert_eq!(sent["chat_id"], 77);
    assert!(sent["text"].as_str().unwrap().contains("Pre-merge check"));

    // Never replay an interrupted CLI invocation. A pending notification
    // survives in the outbox and reaches only its intended audience.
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
    assert_eq!(deliver(), 1);
    assert!(state.session().unwrap().active_request_id.is_none());

    // A busy provider must not delay an important alert indefinitely.
    let cleanup = development("browser", 4).with("cleanup_failed", true);
    assert_eq!(world.service.enqueue_event(&cleanup).unwrap(), 1);
    let id = claim();
    world.clock.advance(121);
    assert_eq!(deliver(), 1);
    assert!(
        world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("cleanup")
    );
    finish(id, announcement);
    assert_eq!(deliver(), 0);

    let urgent = development("browser", 5).with("termination", "memory_pressure");
    assert_eq!(world.service.enqueue_event(&urgent).unwrap(), 1);
    finish(claim(), r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 1);
    assert!(
        world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("memory")
    );

    assert_eq!(world.service.enqueue_event(&critical).unwrap(), 1);
    world.clock.advance(46);
    finish(
        claim(),
        r#"{"decision":"notify","chat_id":78,"summary":"never-forward","next_step":"never-forward"}"#,
    );
    assert_eq!(deliver(), 1);
    assert!(
        !world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("never-forward")
    );
    assert!(world.service.next_notification().unwrap().is_none());

    // A selected test or retry can inherit the default release tier.
    for (index, proof) in ["selected", "retry"].iter().enumerate() {
        let check = development("types", index)
            .with("tier", "release")
            .with("proof", *proof);
        assert_eq!(world.service.enqueue_event(&check).unwrap(), 1);
    }
    assert_eq!(world.outbox_count(), 1);
    world.clock.advance(46);
    finish(claim(), r#"{"decision":"quiet"}"#);
    assert_eq!(deliver(), 0);
    assert_eq!(world.outbox_count(), 0);

    // With no provider, development repeats still arrive as one useful
    // report. A separate worktree never shares that report.
    let mut settings = state.settings().unwrap();
    settings.enabled = false;
    state.save_settings(settings, "fixture").unwrap();
    for index in 0..15 {
        assert_eq!(
            world
                .service
                .enqueue_event(&development("types", index))
                .unwrap(),
            1
        );
    }
    world
        .service
        .enqueue_event(&development("browser", 25).with("worktree_id", "wt2"))
        .unwrap();
    assert_eq!(world.outbox_count(), 2);
    assert_eq!(deliver(), 0);
    world.clock.advance(46);
    assert!(world.service.next_notification().unwrap().is_none());
    assert_eq!(deliver(), 2);
    let sent = world.http.sent();
    let report = sent[sent.len() - 2]["text"].as_str().unwrap();
    assert!(report.contains("15 test runs"));
    assert!(report.contains("Test controls"));
    assert!(!report.contains("exit 1"));
    assert!(!report.contains("never-forward"));
}
