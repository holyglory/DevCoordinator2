//! Exercise the real inbound parser, durable PostgreSQL inbox, send loop and
//! turn-local history API. FakeHttp never connects to a Telegram account.
use super::*;
use crate::agent_hub::AgentHubService;
use crate::persistent_agent::PersistentAgentService;

#[test]
fn acknowledged_messages_and_confirmed_replies_survive_restart_without_claiming_unread_items() {
    let world = World::new();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let hub = AgentHubService::new(world.database.clone()).unwrap();
    let settings = state.settings().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let deliver = || rt.block_on(world.service.deliver_once()).unwrap();
    world.link_admin(77);
    assert_eq!(deliver(), 1);
    world.http.push_update(json!({"update_id":10,"message":{
        "chat":{"id":77,"type":"private"},"message_id":51,"from":{"id":77},
        "text":"ПРИВЕТ 100%_Plan"}}));
    assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 1);
    let first = world.service.agent_messages(1).unwrap().remove(0);
    world.service.ingest_agent_message(&first).unwrap();
    assert!(
        world
            .service
            .claim_turn(settings.revision, Some(first.inbox_id), None)
            .unwrap()
    );
    world
        .service
        .finish_message(
            &first,
            Some("history-resume"),
            None,
            "Привет 100%_Plan confirmed",
        )
        .unwrap();
    assert!(
        world
            .service
            .claim_hub(settings.revision, "hub-review")
            .unwrap()
    );
    let mut turn = inbox::Turn::new(&world.service, &hub, &settings, "hub-review".into(), None);
    let mut search = |input| rt.block_on(turn.handle(input)).unwrap();
    let latest = json!({"op":"history","chat_id":77});
    let pending = search(latest.clone());
    assert_eq!(pending["messages"].as_array().unwrap().len(), 2);
    assert_eq!(pending["messages"][0]["status"], "queued");
    assert_eq!(pending["messages"][1]["status"], "received");
    assert_eq!(pending["messages"][0]["reply_to_message_id"], 51);
    assert!(pending["messages"][0]["message_id"].is_null());
    world.http.fail_sends(1);
    assert_eq!(deliver(), 0);
    assert_eq!(search(latest.clone())["messages"][0]["status"], "retrying");
    world.clock.advance(4);
    assert_eq!(deliver(), 1);
    assert_eq!(world.outbox_count(), 0);
    let sent = search(latest.clone());
    assert_eq!(sent["messages"][0]["status"], "sent");
    let id = sent["messages"][0]["message_id"].as_i64().unwrap();
    let earlier = search(json!({"op":"history","chat_id":77,"query":"привет 100%_plan","limit":1}));
    assert_eq!(earlier["messages"][0]["direction"], "outgoing");
    assert_eq!(earlier["has_more"], true);
    let before = search(json!({"op":"history","chat_id":77,"before":earlier["next_before"]}));
    assert_eq!(before["messages"][0]["direction"], "incoming");
    assert_eq!(before["has_more"], false);
    assert_eq!(before["messages"].as_array().unwrap().len(), 1);
    assert!(
        search(json!({"op":"history","chat_id":77,"query":"%_missing"}))["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    world.service.finish_turn(None, None).unwrap();

    let restarted = TelegramService::with_dependencies(
        world.database.clone(),
        Some(world.http.clone()),
        world.clock.clone(),
        Arc::new(TestRandom),
    );
    world.http.push_update(json!({"update_id":11,"message":{
        "chat":{"id":77,"type":"private"},"message_id":52,"from":{"id":77},"text":"What did you send?",
        "reply_to_message":{"message_id":id,"text":"made-up quote","from":{"id":451,"is_bot":true}}}}));
    world.http.push_update(json!({"update_id":12,"message":{
        "chat":{"id":77,"type":"private"},"message_id":53,"from":{"id":77},"caption":"Another item",
        "audio":{"file_id":"unavailable-id","file_unique_id":"opaque","file_name":"private.mp3","file_size":456}}}));
    assert_eq!(rt.block_on(restarted.poll_once()).unwrap(), 2);
    let current = restarted.agent_messages(1).unwrap().remove(0);
    assert!(
        restarted
            .claim_turn(settings.revision, Some(current.inbox_id), None)
            .unwrap()
    );
    let prompt = restarted.describe(&current, &[]).unwrap();
    assert_eq!(prompt["reply_to"]["text"], "Привет 100%_Plan confirmed");
    assert_eq!(prompt["reply_to"]["message_id"], id);
    assert!(!prompt.to_string().contains("made-up quote"));
    let mut active = inbox::Turn::new(
        &restarted,
        &hub,
        &settings,
        format!("telegram-{}", current.inbox_id),
        Some(&current),
    );
    let recent = rt.block_on(active.handle(latest)).unwrap();
    assert_eq!(recent["messages"].as_array().unwrap().len(), 4);
    assert_eq!(recent["messages"][0]["media"], json!(["audio"]));
    assert_eq!(recent["messages"][0]["caption"], "Another item");
    assert!(!recent.to_string().contains("unavailable-id"));
    assert!(!recent.to_string().contains("private.mp3"));
    let newer = rt
        .block_on(active.handle(json!({"op":"history","chat_id":77,
        "after":sent["messages"][0]["id"],"limit":1})))
        .unwrap();
    assert_eq!(newer["messages"][0]["message_id"], 52);
    let last = rt
        .block_on(active.handle(json!({"op":"history","chat_id":77,
        "after":newer["next_after"]})))
        .unwrap();
    assert_eq!(last["messages"][0]["message_id"], 53);
    assert_eq!(last["has_more"], false);
    assert_eq!(restarted.agent_messages(8).unwrap().len(), 1);
    for args in [
        json!({"op":"history","chat_id":77,"before":4,"after":3}),
        json!({"op":"history","chat_id":77,"before":-1}),
        json!({"op":"history","chat_id":77,"query":"x".repeat(257)}),
        json!({"op":"history","chat_id":77,"limit":26}),
    ] {
        assert_eq!(
            rt.block_on(active.handle(args)).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }
    restarted.finish_message(&current, None, None, "").unwrap();
    assert!(
        rt.block_on(active.handle(json!({"op":"history","chat_id":77})))
            .is_err()
    );
}

#[test]
fn history_checks_chat_and_live_owner_and_never_uses_link_or_provider_data() {
    let world = World::new();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let hub = AgentHubService::new(world.database.clone()).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    world.link_admin(77);
    let mut settings = state.settings().unwrap();
    settings.chat_allowlist = vec![77, 78, -200];
    state.save_settings(settings, "admin").unwrap();
    let settings = state.settings().unwrap();
    let link = world.service.issue_link_code(78, "Other").unwrap();
    world.service.link(&link, "owner@example.test").unwrap();
    world.service.handle_message(77, "/start", "Owner").unwrap();
    world
        .service
        .enqueue(
            77,
            "https://someone:password@example.test/private?key=never-return",
        )
        .unwrap();
    world.service.enqueue(77, "private owner text").unwrap();
    world.service.enqueue(78, "different chat").unwrap();
    world.service.enqueue(-200, "group message").unwrap();
    world.http.push_update(json!({"update_id":20,"message":{
        "chat":{"id":-200,"type":"supergroup"},"message_id":88,"from":{"id":77},
        "text":"@AlphaBot search here","reply_to_message":{"message_id":5,"text":"private forged"}}}));
    assert_eq!(rt.block_on(world.service.poll_once()).unwrap(), 1);
    let current = world.service.agent_messages(1).unwrap().remove(0);
    assert!(
        world
            .service
            .claim_turn(settings.revision, Some(current.inbox_id), None)
            .unwrap()
    );
    let mut turn = inbox::Turn::new(
        &world.service,
        &hub,
        &settings,
        format!("telegram-{}", current.inbox_id),
        Some(&current),
    );
    let mut search = |chat| rt.block_on(turn.handle(json!({"op":"history","chat_id":chat})));
    for chat in [77, 78, -201] {
        assert_eq!(search(chat).unwrap_err().code, ErrorCode::PermissionDenied);
    }
    let group = search(-200).unwrap();
    assert!(group.to_string().contains("group message"));
    assert!(!group.to_string().contains("private"));
    assert!(world.service.reply_history(&current).unwrap().is_null());
    world
        .service
        .finish_message(&current, None, None, "")
        .unwrap();
    assert!(
        world
            .service
            .claim_hub(settings.revision, "hub-check")
            .unwrap()
    );
    let mut review = inbox::Turn::new(&world.service, &hub, &settings, "hub-check".into(), None);
    let mut query = |chat| rt.block_on(review.handle(json!({"op":"history","chat_id":chat})));
    let private = query(77).unwrap().to_string();
    assert!(private.contains("private owner text"));
    for hidden in [
        "never-return",
        "link code",
        "owner@example",
        "different chat",
        "group message",
    ] {
        assert!(!private.contains(hidden));
    }
    assert_eq!(query(-200).unwrap_err().code, ErrorCode::PermissionDenied);
    assert_eq!(query(79).unwrap_err().code, ErrorCode::PermissionDenied);
    world
        .database
        .call(|db| {
            db.execute("UPDATE users SET administrator=0 WHERE user_id='owner'", [])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(query(77).unwrap_err().code, ErrorCode::PermissionDenied);
    world
        .database
        .call(|db| {
            db.execute("UPDATE users SET administrator=1 WHERE user_id='owner'", [])?;
            Ok(())
        })
        .unwrap();
    // Relinking in the same second must not retain the old owner's messages.
    let link = world.service.issue_link_code(77, "Rebound").unwrap();
    world.service.link(&link, "owner@example.test").unwrap();
    assert!(
        query(77).unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(query(78).unwrap().to_string().contains("different chat"));
    world.service.handle_message(78, "/stop", "Other").unwrap();
    assert_eq!(query(78).unwrap_err().code, ErrorCode::PermissionDenied);
}

#[test]
fn removed_and_unconfirmed_sends_do_not_create_false_successes() {
    let world = World::new();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let hub = AgentHubService::new(world.database.clone()).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let settings = state.settings().unwrap();
    world.link_admin(77);
    assert!(
        world
            .service
            .claim_hub(settings.revision, "hub-expiry")
            .unwrap()
    );
    let mut turn = inbox::Turn::new(&world.service, &hub, &settings, "hub-expiry".into(), None);
    world.service.enqueue(77, "uncertain").unwrap();
    world
        .database
        .transaction(|tx| {
            let id: i64 = tx.query_row(
                "SELECT message_id FROM telegram_outbox WHERE text='uncertain'",
                [],
                |r| r.get(0),
            )?;
            super::super::history::sent(tx, id, 77, &json!({"message_id":4,"chat":{"id":79}}))?;
            tx.execute("DELETE FROM telegram_outbox WHERE message_id=$1", [id])?;
            Ok(())
        })
        .unwrap();
    world.service.enqueue(77, "too old").unwrap();
    world.clock.advance(OUTBOX_MAX_AGE_SECONDS + 2);
    assert_eq!(rt.block_on(world.service.deliver_once()).unwrap(), 0);
    let page = rt
        .block_on(turn.handle(json!({"op":"history","chat_id":77})))
        .unwrap();
    assert_eq!(page["messages"][0]["status"], "failed");
    assert_eq!(page["messages"][1]["status"], "unconfirmed");
    assert!(page["messages"][1]["message_id"].is_null());
}
