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
