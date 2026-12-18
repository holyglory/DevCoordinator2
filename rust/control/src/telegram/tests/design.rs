use super::*;
use crate::access::Caller;
use crate::events::{EventService, EventVisibility};
use crate::persistent_agent::PersistentAgentService;
use crate::sketches::{
    SketchService,
    tests::{config, manifest},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use devcoordinator2_api::{ClientContext, params};

const REPO: &str = "r1111111111111111";
const SURFACE: &str = "controller-device";

fn publication(root: &Path, sequence: u8) -> params::SketchPublish {
    let record = root.join("generation.json");
    fs::write(&record, b"private generation record").unwrap();
    let images=[3,1,2].into_iter().map(|pos| {
        let path=root.join(format!("{sequence}-{pos}.png"));
        let mut bytes=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk/x8AAusB9Y9Z4rUAAAAASUVORK5CYII=").unwrap();
        bytes.extend([sequence,pos]);
        fs::write(&path,bytes).unwrap();
        params::SketchImageInput {
            title:format!("Direction {pos}"),
            display_order:u16::from(pos),
            path:path.to_string_lossy().into_owned(),
            manifest:manifest("Compare these directions for the controller surface using the same workflow and viewport."),
        }
    }).collect();
    params::SketchPublish {
        repository_id: REPO.into(),
        sketch_set: "Controller designs".into(),
        source_skill: "Image Gen".into(),
        manifest_version: 2,
        generation_record_path: record.to_string_lossy().into_owned(),
        images,
        idempotency_key: format!("publication-{sequence}"),
    }
}

#[test]
fn private_sketch_album_retries_restarts_and_selects_through_shared_history() {
    let world = World::new();
    let root = world._temporary.path();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let events = EventService::new(world.database.clone()).unwrap();
    world.link_admin(77);
    world.database.transaction(|tx|{
        tx.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,$2,'Controls','t',1000,'t')",crate::database::params![REPO,root.to_string_lossy()])?;
        tx.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES ('viewer','viewer@example.test',0,'t','fixture')",[])?;
        tx.execute("INSERT INTO telegram_chats(chat_id,email,linked_at) VALUES (78,'owner@example.test','t'),(-200,'owner@example.test','t'),(88,'viewer@example.test','t')",[])?;
        Ok(())
    }).unwrap();
    let allow = |ids| {
        let mut settings = state.settings().unwrap();
        settings.chat_allowlist = ids;
        state.save_settings(settings, "admin").unwrap();
    };
    allow(vec![77, -200, 88]);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let restart = || {
        TelegramService::with_dependencies(
            world.database.clone(),
            Some(world.http.clone()),
            world.clock.clone(),
            Arc::new(TestRandom),
        )
        .with_sketch_events(events.clone())
    };
    let deliver = || rt.block_on(restart().deliver_once()).unwrap();
    assert_eq!(deliver(), 1); // Account link.
    let caller = Caller::from_client(1, 1000, 1000, ClientContext::default(), None).unwrap();
    let sketches =
        SketchService::with_clock(&config(root), world.database.clone(), world.clock.clone());
    let publish = |sequence| {
        sketches
            .publish(publication(root, sequence), &caller)
            .unwrap()
    };
    let current = || {
        sketches
            .resolve(params::SketchResolve {
                repository_id: REPO.into(),
                surface_id: SURFACE.into(),
            })
            .unwrap()
    };
    let reply = |id: i64, sender: i64, chat: i64, reply_to: i64, text: &str| {
        world.http.push_update(json!({"update_id":id,"message":{
            "message_id":id,"chat":{"type":"private","id":chat},"from":{"id":sender},
            "text":text,"reply_to_message":{"message_id":reply_to,"media_group_id":"album"}
        }}));
        assert_eq!(rt.block_on(restart().poll_once()).unwrap(), 1);
    };
    let first = publish(1);
    assert_eq!(first.batch_id, publish(1).batch_id);
    assert_eq!(world.outbox_count(), 1);
    world.http.fail_sends(1);
    assert_eq!(deliver(), 0);
    assert_eq!(deliver(), 0);
    world.clock.advance(3);
    let (a, b) = (restart(), restart());
    let (first_attempt, second_attempt) =
        rt.block_on(async { tokio::join!(a.deliver_once(), b.deliver_once()) });
    assert_eq!(first_attempt.unwrap() + second_attempt.unwrap(), 1);
    assert_eq!(deliver(), 0);
    {
        let http = world.http.state.lock().unwrap();
        assert_eq!(http.albums.len(), 1);
        let (recipient, items) = &http.albums[0];
        assert_eq!(*recipient, 77);
        assert_eq!(items.len(), 3);
        for (n, item) in items.iter().enumerate() {
            let pos = n + 1;
            assert!(
                item.caption
                    .starts_with(&format!("{pos}/3 · Direction {pos}"))
            );
            assert!(item.caption.contains("Controls · Controller designs"));
            assert!(item.caption.contains("1,3"));
            assert_eq!(
                item.png,
                fs::read(root.join(format!("1-{pos}.png"))).unwrap()
            );
        }
    }
    reply(1, 88, 77, 101, "1");
    reply(2, 88, 88, 101, "2");
    reply(3, 78, 78, 101, "3");
    reply(4, 77, 77, 101, "1,1");
    reply(5, 77, 77, 102, "0");
    assert_eq!(current().revision, 1);
    assert_eq!(deliver(), 2); // Only the two invalid owner replies.
    let watcher = events
        .subscribe(
            params::EventWait {
                cursor: None,
                limit: 10,
                filters: vec![params::EventFilter {
                    filter_id: "design".into(),
                    categories: vec![params::EventCategory::Other],
                    kinds: vec!["sketch.activation.changed".into()],
                    repository_ids: vec![REPO.into()],
                    deployment_ids: vec![],
                    deadline_at: None,
                }],
            },
            EventVisibility::unrestricted(),
        )
        .unwrap();
    reply(6, 77, 77, 103, "3, 1");
    let live = rt.block_on(async {
        tokio::time::timeout(StdDuration::from_secs(3), watcher.receive())
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(live.events.len(), 1);
    assert!(matches!(&live.events[0].event.event,
        devcoordinator2_api::results::OwnedEvent::Other(event) if event.subject_id == SURFACE));
    let selected = current();
    assert_eq!(selected.revision, 2);
    assert_eq!(selected.current.len(), 2);
    assert!(
        selected
            .current
            .iter()
            .all(|i| matches!(i.display_order, Some(1 | 3)))
    );
    let history = sketches
        .story(params::SketchStory {
            repository_id: REPO.into(),
            surface_id: SURFACE.into(),
            offset: 0,
            activation_offset: 0,
            limit: 100,
            include_legacy: true,
        })
        .unwrap();
    assert_eq!(history.activations.len(), 1);
    assert_eq!(history.activations[0].actor, "owner@example.test");
    assert_eq!(
        history.activations[0].sketch_ids,
        vec![
            first.sketches[0].sketch_id.clone(),
            first.sketches[2].sketch_id.clone()
        ]
    );
    assert_eq!(history.nodes.len(), 3);
    let notifications = sketches
        .message_poll(params::AgentMessagePoll {
            repository_id: REPO.into(),
            after_id: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(notifications.messages.len(), 1);
    assert_eq!(notifications.messages[0].kind, "sketch.activation");
    assert_eq!(deliver(), 1);
    assert_eq!(rt.block_on(restart().poll_once()).unwrap(), 0);
    reply(7, 77, 77, 102, "2");
    assert_eq!(current().revision, 2);
    assert_eq!(deliver(), 1);
    assert!(
        world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("did not change")
    );
    let second = publish(2);
    assert_eq!(deliver(), 1);
    sketches
        .activate(
            params::SketchActivate {
                repository_id: REPO.into(),
                surface_id: SURFACE.into(),
                expected_revision: 3,
                sketch_ids: vec![second.sketches[0].sketch_id.clone()],
                action: params::SketchActivationAction::Select,
                rationale: "Console choice".into(),
            },
            &caller,
        )
        .unwrap();
    reply(8, 77, 77, 202, "2");
    assert_eq!(current().current[0].sketch_id, second.sketches[0].sketch_id);
    assert_eq!(deliver(), 1);
    publish(3);
    assert_eq!(deliver(), 1);
    let fourth = publish(4);
    assert_eq!(deliver(), 1);
    reply(9, 77, 77, 301, "2");
    assert_eq!(current().revision, 6);
    reply(10, 77, 77, 402, "2");
    assert_eq!(current().current[0].sketch_id, fourth.sketches[1].sketch_id);
    assert_eq!(deliver(), 2);
    publish(5);
    assert_eq!(world.outbox_count(), 1);
    allow(vec![88]);
    assert_eq!(deliver(), 0);
    assert_eq!(world.outbox_count(), 0);
    assert_eq!(world.http.state.lock().unwrap().albums.len(), 4);
    // The same Telegram message number in another authorized chat does
    // not inherit this chat's album or turn the choice into an agent command.
    allow(vec![78]);
    reply(11, 78, 78, 401, "1");
    assert_eq!(current().revision, 8);
    assert_eq!(deliver(), 1);
    assert!(
        world.http.sent().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("couldn't match")
    );
    allow(vec![77]);
    let damaged = publish(6);
    let path = root
        .join("state/sketches")
        .join(REPO)
        .join(damaged.batch_id)
        .join(format!("{}.png", damaged.sketches[1].sketch_id));
    fs::write(&path, b"changed").unwrap();
    assert_eq!(deliver(), 0);
    assert_eq!(world.http.state.lock().unwrap().albums.len(), 4);
    fs::copy(root.join("6-2.png"), path).unwrap();
    world.clock.advance(3);
    assert_eq!(deliver(), 1);
    allow(vec![78]);
    reply(12, 77, 77, 501, "3");
    assert_eq!(current().revision, 9);
    assert_eq!(deliver(), 0);
    assert!(world.service.agent_messages(20).unwrap().is_empty());
}

async fn receive_album(listener: tokio::net::TcpListener, kind: &str) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut client, _) = listener.accept().await.unwrap();
    let mut raw = Vec::new();
    loop {
        let read = client.read_buf(&mut raw).await.unwrap();
        assert_ne!(read, 0);
        assert!(raw.len() < 32 * 1024);
        let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&raw[..end]).to_lowercase();
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        if raw.len() >= end + 4 + length {
            break;
        }
    }
    let request = String::from_utf8_lossy(&raw);
    assert!(request.starts_with("POST /botfixture/sendMediaGroup "));
    assert!(request.contains("multipart/form-data"));
    assert!(request.contains("name=\"chat_id\"\r\n\r\n77"));
    let media = request
        .split("name=\"media\"\r\n\r\n")
        .nth(1)
        .unwrap()
        .split("\r\n")
        .next()
        .unwrap();
    let media: Vec<Value> = serde_json::from_str(media).unwrap();
    assert_eq!(media.len(), 3);
    for (i, item) in media.iter().enumerate() {
        let n = i + 1;
        assert_eq!(item["type"], kind);
        assert_eq!(item["caption"], format!("{n}/3"));
        assert_eq!(item["media"], format!("attach://sketch{n}"));
        let field = format!("name=\"sketch{n}\"; filename=\"sketch{n}.png\"");
        assert!(request.contains(&field));
    }
    let body = json!({
        "ok":true, "result":[{"message_id":1},{"message_id":2},{"message_id":3}]
    })
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    client.write_all(response.as_bytes()).await.unwrap();
}

#[test]
fn multipart_album_uses_numbered_png_attachments_on_the_authenticated_transport() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        for (width, kind) in [(1, "photo"), (10_000, "document")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let mut http = ReqwestTelegramHttp::new(&base, "fixture".into()).unwrap();
            http.client = reqwest::Client::builder().no_proxy().build().unwrap();
            let items = (1..=3)
                .map(|pos| TelegramSketch {
                    caption: format!("{pos}/3"),
                    png: vec![pos; 10],
                    width: if pos == 2 { width } else { 1 },
                    height: 1,
                })
                .collect();
            let (_, reply) = tokio::time::timeout(StdDuration::from_secs(5), async {
                tokio::join!(
                    receive_album(listener, kind),
                    http.send_media_group(77, items, SEND_TIMEOUT)
                )
            })
            .await
            .unwrap();
            assert_eq!(reply.unwrap()[2]["message_id"], 3);
        }
    });
}
