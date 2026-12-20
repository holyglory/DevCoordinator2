//! Exercise replies through the real delivery loop and a private app-server socket.
use super::*;
use crate::{agent_hub::AgentHubService, persistent_agent::PersistentAgentService};
use devcoordinator2_api::agent_hub as hub;

const A: &str = "11111111-2222-7333-8444-555555555555";
const B: &str = "11111111-2222-7333-8444-666666666666";

#[tokio::test]
async fn idle_and_active_publishers_receive_their_own_replies_without_polling() {
    let world = World::new();
    let db = world.database.clone();
    let state = PersistentAgentService::new(db.clone()).unwrap();
    let settings = state.settings().unwrap();
    let hub = AgentHubService::new(db.clone()).unwrap();
    world.link_admin(77);
    assert_eq!(world.service.deliver_once().await.unwrap(), 1);
    let caller = caller_for(A);
    let register = |name: &str, project: &str| {
        let sender = hub
            .register(
                hub::Register {
                    space: hub::Space::Private,
                    display_name: name.into(),
                    repository_label: Some(project.into()),
                    domain_label: None,
                    current_subject: None,
                    capabilities: vec![],
                    callback_url: None,
                },
                &caller,
            )
            .unwrap();
        hub::AgentAuth {
            agent_id: sender.agent.agent_id,
            token: sender.token, // public-artifact-guard: allow text-secret (ephemeral fixture token returned by register)
        }
    };
    let relay = hub.local_runtime_agent().unwrap();

    let a = register("Design", "Project");
    let b = register("Build", "Project");
    let room = hub
        .room_create(
            hub::RoomCreate {
                auth: a.clone(),
                space: hub::Space::Private,
                name: "One room".into(),
                members: vec![relay.agent_id.clone(), b.agent_id.clone()],
            },
            &caller,
        )
        .unwrap();
    let publish = |auth: &hub::AgentAuth, thread: &str, text: &str| {
        let mut origin = caller.clone();
        origin.client_session = Some(thread.to_owned());
        hub.send(
            hub::Send {
                auth: auth.clone(),
                room_id: room.room_id.clone(),
                body: text.into(),
                attachments: vec![],
                client_message_id: Some("original".into()),
            },
            &origin,
        )
        .unwrap()
    };
    let first = publish(&a, A, "Which color?");
    assert_eq!(first.message_id, publish(&a, B, "Which color?").message_id);
    publish(&b, B, "Which shape?");
    let deliveries = hub
        .local_runtime_receive(&relay.agent_id, None, None, 10)
        .unwrap()
        .deliveries;
    assert_eq!(deliveries.len(), 2);
    for d in deliveries {
        let key = format!("hub-{}", d.delivery_id);
        assert!(world.service.claim_hub(settings.revision, &key).unwrap());
        let mut turn = inbox::Turn::new(&world.service, &hub, &settings, key, None);
        let id = d.delivery_id.clone();
        turn.offer_hub(d);
        turn.handle(json!({"op":"hub","id":id,"forward":true}))
            .await
            .unwrap();
        world.service.finish_turn(None, None).unwrap();
    }
    assert_eq!(world.service.deliver_once().await.unwrap(), 2);
    let id_for = |question: &str| {
        world
            .http
            .sent()
            .iter()
            .position(|v| v["text"].as_str().unwrap().ends_with(question))
            .unwrap() as i64
            + 1
    };
    let color = id_for("Which color?");
    let shape = id_for("Which shape?");
    for (id, text, target) in [
        (11, "Круг, пожалуйста.", shape),
        (12, "Blue, no other changes.", color),
        (13, "Between us only", color),
    ] {
        world.http.push_update(json!({"update_id":id,"message":{"message_id":id,"from":{"id":77},"chat":{"id":77,"type":"private"},"text":text,"reply_to_message":{"message_id":target,"text":"untrusted quote"}}}));
        assert_eq!(world.service.poll_once().await.unwrap(), 1);
        let msg = world.service.agent_messages(1).unwrap().remove(0);
        assert!(
            world
                .service
                .claim_turn(settings.revision, Some(msg.inbox_id), None)
                .unwrap()
        );
        let mut turn = inbox::Turn::new(
            &world.service,
            &hub,
            &settings,
            format!("telegram-{}", msg.inbox_id),
            Some(&msg),
        );
        assert_eq!(
            world.service.describe(&msg, &[]).unwrap()["codex_reply"],
            true
        );
        if id == 11 {
            let result = turn
                .handle(json!({"op":"act","action":{"forward":true}}))
                .await
                .unwrap();
            assert_eq!(result["delivery"]["state"], "queued");
            assert_eq!(result["delivery"]["room_state"], "posted");
        }
        if id == 13 {
            turn.handle(json!({"op":"act","action":{"forward":false,"reply":"Private"}}))
                .await
                .unwrap();
        }
        world.service.finish_message(&msg, None, None, "").unwrap();
    }
    crate::sketch_wake::tests::deliver_ordinary(
        &db,
        world._temporary.path(),
        &[
            (B, "Круг, пожалуйста.", "notLoaded"),
            (A, "Blue, no other changes.", "active"),
        ],
    );
    let replies = hub
        .receive(
            hub::Receive {
                auth: a.clone(),
                room_id: Some(room.room_id.clone()),
                after: None,
                limit: 10,
            },
            &caller,
        )
        .unwrap();
    let texts: Vec<_> = replies
        .deliveries
        .iter()
        .filter(|d| d.message.sender.agent_id == relay.agent_id)
        .map(|d| d.message.body.as_str())
        .collect();
    assert_eq!(
        texts,
        [
            "Telegram reply\nКруг, пожалуйста.",
            "Telegram reply\nBlue, no other changes."
        ]
    );
    // Closing a membership also invalidates a handoff which has not
    // reached the socket yet. Re-adding that member cannot resurrect it.
    world.http.push_update(json!({"update_id":14,"message":{"message_id":14,"from":{"id":77},
        "chat":{"id":77,"type":"private"},"text":"Before leaving","reply_to_message":{"message_id":shape}}}));
    assert_eq!(world.service.poll_once().await.unwrap(), 1);
    let next = world.service.agent_messages(1).unwrap().remove(0);
    // The persistent agent is working on something else. Reading the
    // extra message must perform the same handoff exactly once.
    assert!(
        world
            .service
            .claim_hub(settings.revision, "hub-busy")
            .unwrap()
    );
    let mut busy = inbox::Turn::new(&world.service, &hub, &settings, "hub-busy".into(), None);
    let read = busy
        .handle(json!({"op":"open","id":next.inbox_id}))
        .await
        .unwrap();
    assert_eq!(read["codex_reply"], true);
    let action = json!({"op":"act","id":next.inbox_id,"action":{"mark_read":true}});
    let dispatch = busy.handle(action.clone()).await.unwrap();
    assert_eq!(dispatch["delivery"]["state"], "queued");
    assert_eq!(
        busy.handle(json!({"op":"receipt","id":next.inbox_id}))
            .await
            .unwrap(),
        dispatch["delivery"]
    );
    assert!(busy.handle(action).await.is_err());
    world.service.finish_turn(None, None).unwrap();
    let change = hub::RoomMemberChange {
        auth: a,
        room_id: room.room_id.clone(),
        agent_id: b.agent_id,
    };
    hub.room_member_remove(change.clone(), &caller).unwrap();
    hub.room_member_add(change, &caller).unwrap();
    assert!(world.service.agent_messages(10).unwrap().is_empty());
    assert!(world.service.agent_route(77, shape).unwrap().is_none());
    assert_eq!(
        world.service.agent_route(77, color).unwrap(),
        Some(room.room_id)
    );
    let pending: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM sketch_conversation_deliveries WHERE body IS NOT NULL",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(pending, 0);
}

fn caller_for(thread: &str) -> crate::access::Caller {
    crate::access::Caller {
        via_edge: false,
        pid: 1,
        uid: rustix::process::geteuid().as_raw(),
        gid: rustix::process::geteuid().as_raw(),
        client_kind: devcoordinator2_api::ClientKind::Codex,
        model: None,
        effort: None,
        client_session: Some(thread.into()),
        work: None,
        identity: None,
    }
}

#[tokio::test]
async fn reply_to_direct_send_or_reviewed_alert_requires_the_exact_live_private_origin() {
    let world = World::new();
    let service = &world.service;
    let db = &world.database;
    let state = PersistentAgentService::new(db.clone()).unwrap();
    let settings = state.settings().unwrap();
    world.link_admin(77);
    assert_eq!(service.deliver_once().await.unwrap(), 1);
    // The local caller is the sole authority. Content and a matching
    // session label on an edge request never create a route.
    let caller = caller_for(A);
    service.enqueue_from(77, "Direct", Some(&caller)).unwrap();
    let mut edge = caller_for(A);
    edge.via_edge = true;
    service.enqueue_from(77, A, Some(&edge)).unwrap();
    service
        .enqueue_from(77, B, Some(&caller_for("not-a-thread")))
        .unwrap();
    assert_eq!(service.deliver_once().await.unwrap(), 3);

    alerts::subscribe_project(&world);
    for thread in [B, A] {
        let mut event = alerts::development("ui", 1);
        event.reply_origin = crate::sketch_wake::address(&caller_for(thread));
        service.enqueue_event(&event).unwrap();
    }
    let now = timestamp(world.clock.now_utc()).unwrap();
    let diagnostics = db
        .transaction(|tx| notifications::pending_diagnostics(tx, &now, 0, 10))
        .unwrap();
    assert_eq!(
        diagnostics.len(),
        2,
        "alerts from separate callers must not coalesce"
    );
    let notify = r#"{"decision":"notify","summary":"This needs attention.","next_step":"Review it before publishing."}"#;
    for item in diagnostics {
        assert!(
            db.transaction(|tx| notifications::read_diagnostic(
                tx,
                &now,
                item.id,
                &item.body,
                Some(notify)
            ))
            .unwrap()
        );
    }
    assert_eq!(service.deliver_once().await.unwrap(), 2);
    let inbound = |id: i64, reply: i64, words: &str| {
        json!({"update_id":id,"message":{
        "message_id":id,"from":{"id":77},"chat":{"id":77,"type":"private"},
        "text":words,"reply_to_message":{"message_id":reply,"text":"untrusted quote"}}})
    };
    for (id, reply, text, expected) in [
        (20, 3, "From edge", false),
        (21, 4, "Unknown sender", false),
        (22, 2, "Pasted", false),
        (23, 2, "Reply in private", true),
        (24, 5, "Review the build", true),
        (25, 7, "Continue in that chat", true),
        (26, 6, "Recheck authorization", true),
    ] {
        let mut update = inbound(id, reply, text);
        if id == 22 {
            update["message"]["forward_date"] = json!(123)
        }
        world.http.push_update(update);
        assert_eq!(service.poll_once().await.unwrap(), 1);
        let m = service.agent_messages(1).unwrap().remove(0);
        let desc = service.describe(&m, &[]).unwrap();
        assert_eq!(desc["codex_reply"] == true, expected, "message {id}");
        assert!(
            service
                .claim_turn(settings.revision, Some(m.inbox_id), None)
                .unwrap()
        );
        if id == 26 {
            assert_eq!(desc["recent_deliveries"]["codex"][0]["state"], "accepted");
            let code = service.issue_link_code(77, "New link").unwrap();
            service.link(&code, "owner@example.test").unwrap();
        }
        let answer = if id == 23 {
            "I received your message."
        } else {
            ""
        };
        service.finish_message(&m, None, None, answer).unwrap();
        if id == 23 {
            assert_eq!(service.deliver_once().await.unwrap(), 1);
        }
        if id == 25 {
            crate::sketch_wake::tests::deliver_ordinary(
                db,
                world._temporary.path(),
                &[
                    (A, "Reply in private", "idle"),
                    (B, "Review the build", "idle"),
                    (A, "Continue in that chat", "idle"),
                ],
            );
        }
    }
    let routes: i64 = db
        .read(|c| {
            Ok(
                c.query_row("SELECT count(*) FROM telegram_codex_routes", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(routes, 0);
}
