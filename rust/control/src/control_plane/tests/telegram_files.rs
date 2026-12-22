//! Exercise the real typed dispatcher, private database, HTTP adapter and
//! restart boundary. No installed daemon, project inputs or external chat.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const IMAGES: [&str; 3] = [
    "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAR0lEQVR4nJ3LyQkAIAwEwLy3N/svJ+JDUHIvzHdEIboG5ITJuaF9ntA7f2gcE6rjhfQEIT5xCE4avFMFcxoBRAARQAQQAbIB+iIoeAL+Lx0AAAAASUVORK5CYII=",
    "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAARklEQVR4nJ3LyQkAIAwEwLy3N/svJ4IgKLkX5jsiCtE1cMLk3NA+T+idPzSOCdXxQnqCEJ84BCcN3qmCOY0AIoAIIAKIgA3Rqyh4L7OJjwAAAABJRU5ErkJggg==",
    "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAARklEQVR4nJ3LuQ0AIAwEsNS3G/uPAymQEJD3JLcWyBwdoqF1dqifE4rnCpXzhvQYIT52CI4bvBMF8yThP3kAEUAEEAFEUAsleyh4ymCuVgAAAABJRU5ErkJggg==",
];
const UPLOAD: &str = "agent.runtime.telegram.upload";
const CHUNK: &str = "agent.runtime.telegram.chunk";
const SEND: &str = "agent.runtime.telegram.send";
const STATUS: &str = "agent.runtime.telegram.status";
const THREAD: &str = "11223344-2222-7333-8444-555555555555";

struct Fixture {
    _root: tempfile::TempDir,
    database: Database,
    config: Config,
    listener: tokio::net::TcpListener,
    caller: Caller,
}

impl Fixture {
    fn new(runtime: &tokio::runtime::Runtime) -> Self {
        let root = tempdir().unwrap();
        let database = Database::open(root.path().join("authority.sqlite3")).unwrap();
        database.call(|db|{
            db.execute_batch("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES ('owner','owner@example.test',1,'2026-01-01T00:00:00Z','fixture');
             INSERT INTO telegram_chats(chat_id,email,label,linked_at) VALUES (77,'owner@example.test','Owner','2026-01-01T00:00:00Z')")?;
            Ok(())
        }).unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let mut cfg = config(root.path());
        let path = root.path().join("test-sender");
        std::fs::write(&path, "fixture").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        cfg.telegram_token_file = Some(path);
        cfg.telegram_api = format!("http://{}", listener.local_addr().unwrap());
        Self {
            _root: root,
            database,
            config: cfg,
            listener,
            caller: Caller {
                client_session: Some(THREAD.into()),
                ..local()
            },
        }
    }
    fn start(&self) -> ControlPlane {
        ControlPlane::with_adapters(
            self.config.clone(),
            self.database.clone(),
            Arc::new(|_: &crate::access::RouteAccessSection| Ok(())),
            Arc::new(crate::platform::FixedClock(datetime!(2026-09-03 12:00 UTC))),
        )
        .unwrap()
    }
    fn call(&self, plane: &ControlPlane, op: &str, request: Value) -> Value {
        plane.execute(op, request, &self.caller).unwrap()
    }
    fn upload(
        &self,
        plane: &ControlPlane,
        key: &str,
        kind: &str,
        name: &str,
        bytes: &[u8],
    ) -> Value {
        let request = json!({"chat_id":77,"request_key":key,"kind":kind,"filename":name,
            "bytes":bytes.len(),"sha256":Sha256::digest(bytes).iter().map(|b|format!("{b:02x}")).collect::<String>()});
        let receipt = self.call(plane, UPLOAD, request);
        assert_eq!(receipt["state"], "uploading");
        for (i, piece) in bytes.chunks(32768).enumerate() {
            let result = self.call(
                plane,
                CHUNK,
                json!({"request_key":key,"offset":i*32768,"base64":STANDARD.encode(piece)}),
            );
            assert_eq!(result["received"], i * 32768 + piece.len());
        }
        self.call(plane, SEND, json!({"chat_id":77,"request_key":key}))
    }

    async fn receive(&self, method: &str, field: &str, name: &str, bytes: &[u8], reply: Value) {
        let (mut client, _) = self.listener.accept().await.unwrap();
        let mut raw = Vec::new();
        loop {
            assert_ne!(client.read_buf(&mut raw).await.unwrap(), 0);
            assert!(raw.len() < bytes.len() + 32768);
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
        let visible = String::from_utf8_lossy(&raw);
        assert!(visible.starts_with(&format!("POST /botfixture/{method} ")));
        assert!(visible.contains("multipart/form-data"));
        assert!(visible.contains("name=\"chat_id\"\r\n\r\n77\r\n"));
        assert!(visible.contains(&format!("name=\"{field}\"; filename=\"{name}\"")));
        assert!(raw.windows(bytes.len()).any(|w| w == bytes));
        if reply.is_null() {
            return;
        }
        let body = reply.to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        client.write_all(response.as_bytes()).await.unwrap();
    }
}

fn accepted(id: i64) -> Value {
    json!({"ok":true,"result":{"message_id":id,"chat":{"type":"private","id":77}}})
}

#[test]
fn three_private_renders_retain_individual_receipts_after_restart() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let f = Fixture::new(&runtime);
    let images = IMAGES.map(|b| STANDARD.decode(b).unwrap());
    {
        let plane = f.start();
        for (i, image) in images.iter().enumerate() {
            let key = format!("render-{i}");
            let receipt = f.upload(&plane, &key, "photo", &format!("{key}.png"), image);
            assert_eq!(receipt["state"], "queued");
            assert!(receipt["message_id"].is_null());
        }
    }
    {
        let plane = f.start();
        let receive = async {
            for (i, image) in images.iter().enumerate() {
                f.receive(
                    "sendPhoto",
                    "photo",
                    &format!("render-{i}.png"),
                    image,
                    accepted(41 + i as i64),
                )
                .await;
            }
        };
        let (sent, _) = runtime
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(12), async {
                    tokio::join!(plane.telegram().deliver_once(), receive)
                })
                .await
            })
            .unwrap();
        assert_eq!(sent.unwrap(), 3);
    }
    let plane = f.start();
    for i in 0..3 {
        let key = format!("render-{i}");
        let receipt = f.call(&plane, STATUS, json!({"request_key":key}));
        assert_eq!(receipt["request_key"], key);
        assert_eq!(receipt["state"], "accepted");
        assert_eq!(receipt["message_id"], 41 + i);
        assert_eq!(
            f.call(&plane, SEND, json!({"chat_id":77,"request_key":key})),
            receipt
        );
        assert!(!receipt.to_string().contains(".png"));
    }
    assert_eq!(
        runtime.block_on(plane.telegram().deliver_once()).unwrap(),
        0
    );
    let routed:i64=f.database.read(|db|db.query_row("SELECT count(*) FROM telegram_visible_history h JOIN telegram_codex_routes r USING(history_id)
        WHERE h.chat_id=77 AND h.status='sent' AND h.message_id BETWEEN 41 AND 43 AND h.media='[\"photo\"]'::jsonb AND r.thread_id=$1",[THREAD],|r|r.get(0)).map_err(Into::into)).unwrap();
    assert_eq!(routed, 3);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn info(key: &str, bytes: &[u8]) -> Value {
    json!({"chat_id":77,"request_key":key,"filename":"sample.bin","kind":"document","bytes":bytes.len(),
           "sha256":crate::storage::hex(&Sha256::digest(bytes))})
}

impl Fixture {
    fn status(&self, plane: &ControlPlane, key: &str) -> Value {
        self.call(plane, STATUS, json!({"request_key":key}))
    }
    fn change(&self, sql: &str) {
        self.database
            .call(|db| {
                db.execute_batch(sql)?;
                Ok(())
            })
            .unwrap()
    }
    fn retained(&self) -> (i64, i64, i64) {
        self.database.read(|db|Ok(db.query_row("SELECT (SELECT count(*) FROM telegram_file_chunks),
                 (SELECT count(*) FROM telegram_file_transfers WHERE filename IS NOT NULL OR caption IS NOT NULL),
                 (SELECT count(*) FROM telegram_outbox WHERE file_transfer_id IS NOT NULL)",[],
             |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?)).unwrap()
    }
}

#[test]
fn private_mixed_files_survive_partial_failure_without_overstating_or_replaying_delivery() {
    let rt = runtime();
    let f = Fixture::new(&rt);
    let plane = f.start();
    let items = [
        ("audio", "clip.mp3", "sendAudio", accepted(301), "accepted"),
        (
            "video",
            "movie.mp4",
            "sendVideo",
            json!({"ok":false,"description":"private response"}),
            "failed",
        ),
        (
            "document",
            "payload.bin",
            "sendDocument",
            accepted(303),
            "accepted",
        ),
        (
            "voice",
            "audio.ogg",
            "sendVoice",
            Value::Null,
            "unconfirmed",
        ),
        (
            "animation",
            "anim.gif",
            "sendAnimation",
            json!({"ok":true,"result":{"message_id":305,"chat":{"type":"private","id":13}}}),
            "unconfirmed",
        ),
        (
            "sticker",
            "icon.webp",
            "sendSticker",
            json!({"ok":true,"result":{"chat":{"type":"private","id":77}}}),
            "unconfirmed",
        ),
        (
            "video_note",
            "note.mp4",
            "sendVideoNote",
            accepted(307),
            "accepted",
        ),
        (
            "document",
            "opaque.xyz",
            "sendDocument",
            accepted(301),
            "unconfirmed",
        ),
        (
            "photo",
            "render.png",
            "sendPhoto",
            json!({"ok":true,"result":{"message_id":309,"chat":{"type":"group","id":77}}}),
            "unconfirmed",
        ),
    ];
    let bytes: Vec<_> = (0..items.len())
        .map(|i| vec![i as u8; if i == 2 { 82_521 } else { 319 }])
        .collect();
    for (i, (field, name, ..)) in items.iter().enumerate() {
        f.upload(&plane, &format!("file-{i}"), field, name, &bytes[i]);
    }
    let receive = async {
        for (i, (field, name, method, reply, _)) in items.iter().enumerate() {
            f.receive(method, field, name, &bytes[i], reply.clone())
                .await;
        }
    };
    let (sent, _) = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(plane.telegram().deliver_once(), receive)
        })
        .await
        .unwrap()
    });
    assert_eq!(sent.unwrap(), 3);
    drop(plane);
    let plane = f.start();
    for (i, (_, _, _, _, state)) in items.iter().enumerate() {
        let key = format!("file-{i}");
        let receipt = f.status(&plane, &key);
        assert_eq!(receipt["state"], *state, "{key}");
        assert!(!receipt.to_string().contains("private response"));
        if *state == "accepted" {
            assert_eq!(receipt["message_id"], 301 + i)
        } else {
            assert!(receipt["message_id"].is_null());
            assert!(receipt["reason"].is_string())
        }
        assert_eq!(
            receipt,
            f.call(&plane, SEND, json!({"chat_id":77,"request_key":key}))
        );
    }
    assert_eq!(rt.block_on(plane.telegram().deliver_once()).unwrap(), 0);
    assert_eq!(f.retained(), (0, 0, 0));
    assert_eq!(
        f.call(&plane, SEND, json!({"chat_id":-98,"text":"ordinary text"})),
        json!({})
    );
}

#[test]
fn private_transfer_is_resume_safe_bound_to_sender_and_content_and_cannot_read_paths() {
    let rt = runtime();
    let f = Fixture::new(&rt);
    let plane = f.start();
    let bytes = vec![7u8; 32771];
    let begin = info("recheck", &bytes);
    for invalid in [
        json!({"kind":"path"}),
        json!({"filename":"/private/path"}),
        json!({"filename":"../name"}),
        json!({"filename":"a\r\nb.txt"}),
        json!({"path":"local"}),
        json!({"file_id":"untrusted"}),
        json!({"bytes":0}),
        json!({"bytes":52_428_801}),
        json!({"kind":"photo","bytes":10_485_761}),
        json!({"kind":"video_note","caption":"not supported"}),
        json!({"caption":"🎵".repeat(513)}),
        json!({"request_key":"spaced key"}),
        json!({"sha256":"not a digest"}),
        json!({"chat_id":-77}),
        json!({"chat_id":88}),
    ] {
        let mut p = begin.clone();
        p.as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(plane.execute(UPLOAD, p, &f.caller).is_err());
    }
    let edge = Caller {
        via_edge: true,
        ..f.caller.clone()
    };
    for denied in [&edge, &public("owner@example.test")] {
        assert!(plane.execute(UPLOAD, begin.clone(), denied).is_err());
    }
    let first =
        json!({"request_key":"recheck","offset":0,"base64":STANDARD.encode(&bytes[..32768])});
    let last =
        json!({"request_key":"recheck","offset":32768,"base64":STANDARD.encode(&bytes[32768..])});
    let commit = json!({"chat_id":77,"request_key":"recheck"});
    assert_eq!(f.call(&plane, UPLOAD, begin.clone())["received"], 0);
    for denied in [
        edge,
        Caller {
            uid: 1001,
            ..f.caller.clone()
        },
        Caller {
            client_session: None,
            ..f.caller.clone()
        },
        Caller {
            client_session: Some("11111111-2222-7333-8444-666666666666".into()),
            ..f.caller.clone()
        },
    ] {
        assert!(plane.execute(UPLOAD, begin.clone(), &denied).is_err());
        assert!(plane.execute(CHUNK, first.clone(), &denied).is_err());
        assert!(
            plane
                .execute(STATUS, json!({"request_key":"recheck"}), &denied)
                .is_err()
        );
        assert!(plane.execute(SEND, commit.clone(), &denied).is_err());
    }
    assert!(plane.execute(CHUNK, last.clone(), &f.caller).is_err());
    assert!(plane.execute(SEND, commit.clone(), &f.caller).is_err());
    let partial = f.call(&plane, CHUNK, first.clone());
    assert_eq!(partial["received"], 32768);
    assert_eq!(partial, f.call(&plane, CHUNK, first));
    drop(plane);
    let plane = f.start();
    assert_eq!(partial, f.call(&plane, UPLOAD, begin.clone()));
    let mut renamed = begin.clone();
    renamed["filename"] = json!("other.txt");
    assert!(plane.execute(UPLOAD, renamed, &f.caller).is_err());
    assert!(
        plane
            .execute(
                CHUNK,
                json!({"request_key":"recheck","offset":0,"base64":STANDARD.encode([1;32768])}),
                &f.caller
            )
            .is_err()
    );
    assert!(
        plane
            .execute(
                CHUNK,
                json!({"request_key":"recheck","offset":32768,"base64":"AA=="}),
                &f.caller
            )
            .is_err()
    );
    assert!(
        plane
            .execute(
                SEND,
                json!({"chat_id":77,"text":"conflict","request_key":"recheck"}),
                &f.caller
            )
            .is_err()
    );
    assert_eq!(f.call(&plane, CHUNK, last)["received"], 32771);
    assert!(
        plane
            .execute(
                SEND,
                json!({"chat_id":78,"request_key":"recheck"}),
                &f.caller
            )
            .is_err()
    );
    let queued = f.call(&plane, SEND, commit);
    assert_eq!(queued["state"], "queued");
    assert_eq!(f.call(&plane, UPLOAD, begin), queued);
    assert_eq!(f.retained(), (2, 1, 1));
    f.change("UPDATE telegram_file_chunks SET content='bad'::bytea WHERE position=32768");
    assert_eq!(rt.block_on(plane.telegram().deliver_once()).unwrap(), 0);
    assert_eq!(f.status(&plane, "recheck")["reason"], "content_mismatch");
    assert_eq!(f.retained(), (0, 0, 0));
    f.call(&plane, UPLOAD, info("bad", b"data"));
    f.call(
        &plane,
        CHUNK,
        json!({"request_key":"bad","offset":0,"base64":STANDARD.encode(b"xxxx")}),
    );
    assert_eq!(
        f.call(&plane, SEND, json!({"request_key":"bad","chat_id":77}))["reason"],
        "content_mismatch"
    );
    assert_eq!(f.retained(), (0, 0, 0));
}

#[test]
fn concurrent_private_files_share_the_last_slot_and_resume_with_the_same_key() {
    let rt = runtime();
    let f = Fixture::new(&rt);
    let plane = f.start();
    for key in ["one", "two"] {
        f.call(&plane, UPLOAD, info(key, b"demo"));
        f.call(
            &plane,
            CHUNK,
            json!({"request_key":key,"offset":0,"base64":STANDARD.encode(b"demo")}),
        );
    }
    // Hold each insert briefly after it checks capacity so two independent
    // callers would both see one free slot without admission serialization.
    f.change(&format!(
        "INSERT INTO telegram_outbox(chat_id,text,created_at,attempts,next_attempt_at)
         SELECT 77,'existing','2026-09-03T11:00:00Z',0,'2026-09-03T11:00:00Z'
         FROM generate_series(1,{});
         CREATE FUNCTION pause_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_sleep(0.35); RETURN NEW; END $$;
         CREATE TRIGGER delay_queue BEFORE INSERT ON telegram_outbox FOR EACH ROW EXECUTE FUNCTION pause_insert()",
        crate::telegram::OUTBOX_MAX_ROWS - 1
    ));
    let barrier = std::sync::Barrier::new(2);
    let commit = |key| {
        barrier.wait();
        plane.execute(SEND, json!({"request_key":key,"chat_id":77}), &f.caller)
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| commit("one"));
        let b = commit("two");
        (a.join().unwrap(), b)
    });
    let (sent, retry, key) = if a.is_ok() {
        (a, b, "two")
    } else {
        (b, a, "one")
    };
    assert_eq!(sent.unwrap()["state"], "queued");
    assert_eq!(retry.unwrap_err().code, ErrorCode::Busy);
    assert_eq!(f.status(&plane, key)["state"], "uploading");
    assert_eq!(f.retained(), (2, 2, 1));
    f.change(
        "DROP TRIGGER delay_queue ON telegram_outbox;
        DELETE FROM telegram_outbox WHERE message_id=(SELECT min(message_id) FROM telegram_outbox)",
    );
    assert_eq!(
        f.call(&plane, SEND, json!({"request_key":key,"chat_id":77}))["state"],
        "queued"
    );
    assert_eq!(f.retained(), (2, 2, 2));
}

#[test]
fn recheck_private_owner_before_dispatch_and_resolve_expiry_eviction_and_uncertain_restart() {
    let rt = runtime();
    let f = Fixture::new(&rt);
    let plane = f.start();
    let upload = |key: &str| f.upload(&plane, key, "document", "report.pdf", b"local bytes");
    let deliver = || rt.block_on(plane.telegram().deliver_once()).unwrap();
    for (i, (revoke, restore)) in [
        (
            "UPDATE agent_runtime_settings SET enabled=false",
            "UPDATE agent_runtime_settings SET enabled=true",
        ),
        (
            "UPDATE agent_runtime_settings SET chat_allowlist='[88]'",
            "UPDATE agent_runtime_settings SET chat_allowlist='[]'",
        ),
        (
            "UPDATE users SET administrator=0",
            "UPDATE users SET administrator=1",
        ),
        (
            "UPDATE telegram_chats SET linked_at='2026-02-02T00:00:00Z'",
            "UPDATE telegram_chats SET linked_at='2026-01-01T00:00:00Z'",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("revoked-{i}");
        upload(&key);
        f.change(revoke);
        assert_eq!(deliver(), 0);
        assert_eq!(f.status(&plane, &key)["reason"], "access_changed");
        assert_eq!(f.retained(), (0, 0, 0));
        f.change(restore);
        assert_eq!(deliver(), 0);
    }
    upload("evict");
    f.change("DELETE FROM telegram_outbox");
    assert_eq!(f.status(&plane, "evict")["reason"], "capacity");
    assert_eq!(f.retained(), (0, 0, 0));
    upload("old");
    f.call(&plane, UPLOAD, info("partial", b"demo"));
    f.change("UPDATE telegram_file_transfers SET created_at='2001-01-01T00:00:00Z' WHERE state IN ('queued','uploading')");
    assert_eq!(deliver(), 0);
    for key in ["old", "partial"] {
        assert_eq!(f.status(&plane, key)["reason"], "expired")
    }
    assert_eq!(f.retained(), (0, 0, 0));
    upload("interrupted");
    f.change("UPDATE telegram_file_transfers SET state='sending',send_deadline='2001-01-01T00:00:00Z' WHERE request_key='interrupted'");
    drop(plane);
    let plane = f.start();
    assert_eq!(rt.block_on(plane.telegram().deliver_once()).unwrap(), 0);
    assert_eq!(f.status(&plane, "interrupted")["state"], "unconfirmed");
    assert_eq!(f.retained(), (0, 0, 0));
}
