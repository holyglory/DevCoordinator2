//! Called by the Telegram album acceptance journey after the agent has
//! interpreted the reply, before the next album is sent.
use super::*;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use tungstenite::{Message, WebSocket};

const THREAD: &str = "11111111-2222-7333-8444-555555555555";

fn request(socket: &mut WebSocket<UnixStream>, method: &str) -> Value {
    request_for(socket, method, THREAD)
}

fn request_for(socket: &mut WebSocket<UnixStream>, method: &str, thread: &str) -> Value {
    let v: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(v["method"], method);
    if method.starts_with("thread/") || method == "turn/start" {
        assert_eq!(v["params"]["threadId"], thread);
    }
    v
}

fn reply(socket: &mut WebSocket<UnixStream>, req: &Value, result: Value) {
    socket
        .send(Message::Text(
            json!({"id": req["id"], "result":result}).to_string().into(),
        ))
        .unwrap();
}

pub(crate) fn deliver_replies(db: &Database, root: &Path, expected: &str) {
    let home = root.join("isolated-codex");
    let socket = root.join("app.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let source = CodexUsageSource {
        uid: rustix::process::geteuid().as_raw(),
        codex_home: home.clone(),
        executable: root.join("unused"),
        api_socket: Some(socket),
    };
    let pending = || {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM sketch_conversation_deliveries WHERE body IS NOT NULL",
                [],
                |r| r.get::<_, usize>(0),
            )?)
        })
        .unwrap()
    };
    let count = pending();
    assert!(count >= 3);
    // No implicit switch to a different Unix account.
    assert!(
        step(
            db,
            &[CodexUsageSource {
                uid: source.uid + 1,
                ..source.clone()
            }]
        )
        .unwrap()
        .is_some()
    );
    assert_eq!(pending(), count);
    assert!(
        step(db, std::slice::from_ref(&source)).unwrap().is_none(),
        "retry must preserve per-chat ordering"
    );
    let ready = || {
        db.transaction(|tx|{
        tx.execute("UPDATE sketch_conversation_deliveries SET next_attempt=now() WHERE body IS NOT NULL",[])?;
        Ok(())
    }).unwrap()
    };
    ready();
    let peer = std::thread::spawn(move || {
        let mut accepted = Vec::new();
        // One mismatched resume and one lost acknowledgement. The retry
        // recognizes the same client message in the running conversation.
        for n in 0..count + 2 {
            let mut socket = accept(&listener);
            let init = request(&mut socket, "initialize");
            reply(&mut socket, &init, json!({"codexHome":home}));
            request(&mut socket, "initialized");
            let read = request(&mut socket, "thread/read");
            assert_eq!(read["params"]["includeTurns"], false);
            let status = match n {
                0 | 1 => "notLoaded",
                2 | 3 => "active",
                _ => "idle",
            };
            reply(
                &mut socket,
                &read,
                json!({"thread":{"id":THREAD,"status":{"type":status}}}),
            );
            if n <= 1 {
                let resume = request(&mut socket, "thread/resume");
                assert_eq!(
                    resume["params"],
                    json!({"threadId":THREAD,"excludeTurns":true})
                );
                reply(
                    &mut socket,
                    &resume,
                    json!({"thread":{"id":if n==0 {"wrong-thread"}else{THREAD}}}),
                );
                if n == 0 {
                    assert!(socket.read().is_err());
                    continue;
                }
            }
            if n == 2 {
                let recent = request(&mut socket, "thread/items/list");
                assert_eq!(recent["params"]["sortDirection"], "desc");
                reply(
                    &mut socket,
                    &recent,
                    json!({"data":[
                    {"item":{"type":"commandExecution"},"startedAtMs":1}
                ],"nextCursor":"older"}),
                );
                let recent = request(&mut socket, "thread/items/list");
                assert_eq!(recent["params"]["cursor"], "older");
                let previous: &Value = accepted.last().unwrap();
                reply(
                    &mut socket,
                    &recent,
                    json!({"data":[{"item":{"type":"userMessage","clientId":previous["clientUserMessageId"]}}],"nextCursor":null}),
                );
                assert!(socket.read().is_err());
                continue;
            }
            let turn = request(&mut socket, "turn/start");
            assert_eq!(turn["params"].as_object().unwrap().len(), 3);
            accepted.push(turn["params"].clone());
            if n != 1 {
                reply(
                    &mut socket,
                    &turn,
                    json!({"turn":{"id":"real-turn-receipt"}}),
                );
            }
        }
        accepted
    });
    for attempt in 0..count + 2 {
        ready();
        let id = step(db, std::slice::from_ref(&source)).unwrap().unwrap();
        let receipt = db
            .read_transaction(|tx| crate::telegram::inbox::sketch_receipt(tx, 77, id))
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt["state"],
            match attempt {
                0 => "queued",
                1 => "awaiting_confirmation",
                _ => "accepted",
            }
        );
        assert_eq!(pending(), count - (attempt + 1).saturating_sub(2));
    }
    assert!(step(db, &[source]).unwrap().is_none());
    let accepted = peer.join().unwrap();
    assert_eq!(accepted.len(), count);
    let last = accepted.last().unwrap();
    assert_eq!(last["input"][0]["text"], expected);
    assert!(
        last["clientUserMessageId"]
            .as_str()
            .unwrap()
            .ends_with("-10")
    );
    assert_eq!(
        accepted
            .iter()
            .filter(|v| v["input"][0]["text"] == expected)
            .count(),
        1
    );
}

#[test]
fn return_address_requires_a_local_codex_publisher() {
    let mut caller = Caller::from_client(
        1,
        1000,
        1000,
        devcoordinator2_api::ClientContext {
            kind: ClientKind::Codex,
            session: Some(THREAD.to_owned()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(origin(&caller), Some(THREAD));
    caller.via_edge = true;
    assert_eq!(origin(&caller), None);
    caller.via_edge = false;
    caller.client_kind = ClientKind::Claude;
    assert_eq!(origin(&caller), None);
    caller.client_kind = ClientKind::Codex;
    caller.client_session = Some("project name".into());
    assert_eq!(origin(&caller), None);
}

fn accept(listener: &UnixListener) -> WebSocket<UnixStream> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let stream = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            _ => panic!("expected a local app-server connection"),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    tungstenite::accept(stream).unwrap()
}

pub(crate) fn deliver_ordinary(db: &Database, root: &Path, deliveries: &[(&str, &str, &str)]) {
    // The production transport is blocking, and must run off the async test thread.
    std::thread::scope(|scope| {
        let home = root.join("reply-codex");
        let socket = root.join("replies.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let source = CodexUsageSource {
            uid: rustix::process::geteuid().as_raw(),
            codex_home: home.clone(),
            executable: root.join("unused"),
            api_socket: Some(socket),
        };
        let peer = scope.spawn(move || {
            for &(thread, text, status) in deliveries {
                let mut socket = accept(&listener);
                let mut next = |method: &str, response: Value| {
                    let msg = request_for(&mut socket, method, thread);
                    if !response.is_null() {
                        reply(&mut socket, &msg, response)
                    }
                    msg
                };
                next("initialize", json!({"codexHome":home}));
                next("initialized", Value::Null);
                next(
                    "thread/read",
                    json!({"thread":{"id":thread,"status":{"type":status}}}),
                );
                if status == "notLoaded" {
                    next("thread/resume", json!({"thread":{"id":thread}}));
                }
                let turn = next("turn/start", json!({"turn":{"id":"codex-receipt"}}));
                let input = turn["params"]["input"][0]["text"].as_str().unwrap();
                assert!(input.contains(text));
                assert!(!input.contains("untrusted quote"));
                assert!(
                    turn["params"]["clientUserMessageId"]
                        .as_str()
                        .unwrap()
                        .starts_with("dc2-reply-")
                );
            }
        });
        scope
            .spawn(move || {
                for _ in deliveries {
                    let update = step(db, std::slice::from_ref(&source)).unwrap().unwrap();
                    let receipt = db
                        .read_transaction(|tx| {
                            crate::telegram::inbox::delivery_receipt(tx, 77, update)
                        })
                        .unwrap()
                        .unwrap();
                    assert_eq!(receipt["state"], "accepted");
                }
                assert!(step(db, &[source]).unwrap().is_none());
            })
            .join()
            .unwrap();
        peer.join().unwrap();
    });
}
