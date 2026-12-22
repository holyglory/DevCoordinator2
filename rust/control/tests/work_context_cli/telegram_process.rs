//! End-to-end private message transport through the normal CLI, daemon,
//! PostgreSQL and a loopback Bot API. Use only a disposable same-user fixture.
use super::*;
use devcoordinator2_persistence::{Error, Persistence, fixture::FixtureDatabase};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

fn private(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

struct Bot {
    address: String,
    sent: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Bot {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let sent = Arc::new(AtomicUsize::new(0));
        let done = stop.clone();
        let count = sent.clone();
        let worker = thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => Self::serve(socket, &count),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => panic!("isolated Bot API listener failed"),
                }
            }
        });
        Self {
            address,
            sent,
            stop,
            worker: Some(worker),
        }
    }
    fn serve(mut socket: TcpStream, sent: &AtomicUsize) {
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let mut data = Vec::new();
        loop {
            let mut chunk = [0; 8192];
            let Ok(n) = socket.read(&mut chunk) else {
                return;
            };
            if n == 0 {
                return;
            }
            data.extend_from_slice(&chunk[..n]);
            assert!(data.len() < 2 * 1024 * 1024);
            let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let size: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            if data.len() >= end + 4 + size {
                break;
            }
        }
        let request = String::from_utf8_lossy(&data);
        let method = request
            .split_whitespace()
            .nth(1)
            .unwrap()
            .strip_prefix("/botfixture/")
            .expect("unexpected test bot");
        let body = match method {
            "getMe" => json!({"ok":true,"result":{"id":12,"username":"fixture_bot","is_bot":true}}),
            "getUpdates" => json!({"ok":true,"result":[]}),
            "sendDocument" | "sendAudio" | "sendVideo" | "sendPhoto" => {
                let i = sent.fetch_add(1, Ordering::AcqRel);
                let (expected, field, name) = [
                    ("sendDocument", "document", "opaque.data"),
                    ("sendAudio", "audio", "clip.mp3"),
                    ("sendVideo", "video", "film.mp4"),
                    ("sendPhoto", "photo", "shot.png"),
                    ("sendDocument", "document", "uncertain.dat"),
                ][i];
                assert_eq!(method, expected);
                assert!(request.contains("name=\"chat_id\"\r\n\r\n77\r\n"));
                assert!(request.contains(&format!("name=\"{field}\"; filename=\"{name}\"")));
                assert!(request.contains("name=\"caption\"\r\n\r\nprivate fixture caption\r\n"));
                assert!(data.windows(64).any(|w| w == [i as u8; 64]));
                if i == 4 {
                    // The client has uploaded the entire file. Do not send an ack.
                    let mut unused = [0u8; 1];
                    let _ = socket.read(&mut unused);
                    return;
                }
                json!({"ok":true,"result":{"message_id":601+i,"chat":{"type":"private","id":77}}})
            }
            _ => panic!("unexpected Bot API method"),
        }
        .to_string();
        let _ = write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let joined = self.worker.take().unwrap().join();
        if !thread::panicking() {
            joined.unwrap()
        }
    }
}

struct Installation<'a> {
    root: &'a Path,
    program: PathBuf,
    bot: Bot,
    daemon: Option<Child>,
}

impl Installation<'_> {
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.env_clear()
            .current_dir(self.root)
            .env("HOME", self.root)
            .env("PATH", "/usr/bin:/bin")
            .env(
                "DEVCOORDINATOR2_INSTANCE_ENV",
                self.root.join("no-instance"),
            )
            .env("DEVCOORDINATOR2_SOCKET", self.root.join("isolated.sock"))
            .env(
                "DEVCOORDINATOR2_SANDBOX_BRIDGE_DIR",
                self.root.join("bridge"),
            )
            .env("DEVCOORDINATOR2_STATE_DIR", self.root.join("state"))
            .env("DEVCOORDINATOR2_BUGS_DIR", self.root.join("bugs"))
            .env(
                "DEVCOORDINATOR2_UNIT_PREFIX",
                format!("devcoordinator2-rustint-{}-file-test", std::process::id()),
            )
            .env(
                "DEVCOORDINATOR2_DATABASE_CONFIG",
                self.root.join("postgres.json"),
            )
            .env(
                "DEVCOORDINATOR2_AGENT_RUNTIME_SOURCES_FILE",
                self.root.join("empty.json"),
            )
            .env(
                "DEVCOORDINATOR2_TELEGRAM_TOKEN_FILE",
                self.root.join("fixture"),
            )
            .env("DEVCOORDINATOR2_TELEGRAM_API", &self.bot.address)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }
    fn start(&mut self) {
        assert!(self.daemon.is_none());
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.root.join("daemon.log"))
            .unwrap();
        let mut child = self
            .command()
            .arg("daemon")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(code) = child.try_wait().unwrap() {
                panic!("isolated daemon exited early: {code}")
            }
            let ping = self.command().args(["call", "ping"]).output().unwrap();
            if ping.status.success() {
                let reply: Value = serde_json::from_slice(&ping.stdout).unwrap();
                assert_eq!(
                    reply["data"]["source_commit"],
                    devcoordinator2_control::SOURCE_COMMIT
                );
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("isolated daemon did not become ready")
            }
            thread::sleep(Duration::from_millis(100));
        }
        self.daemon = Some(child);
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn call(&self, args: &[&str], params: Value) -> Value {
        let mut child = self
            .command()
            .args(["--client", "codex"])
            .args(args)
            .args(["--params-file", "-"])
            .env("CODEX_THREAD_ID", "11111111-2222-7333-8444-555555555555")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(params.to_string().as_bytes())
            .unwrap();
        let response = child.wait_with_output().unwrap();
        assert!(
            response.status.success(),
            "isolated CLI call failed: {:?}",
            args
        );
        let output = String::from_utf8(response.stdout).unwrap();
        assert!(
            !output.contains("private fixture caption")
                && !output.contains(self.root.to_str().unwrap())
        );
        let parsed: Value = serde_json::from_str(&output).unwrap();
        parsed["data"].clone()
    }
    fn status(&self, key: &str) -> Value {
        self.call(
            &["call", "agent.runtime.telegram.status"],
            json!({"request_key":key}),
        )
    }
    fn wait(&self, key: &str, state: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let result = self.status(key);
            if result["state"] == state {
                return result;
            }
            assert!(
                Instant::now() < deadline
                    && matches!(result["state"].as_str(), Some("queued" | "sending")),
                "expected {state} for {key}, saw {}",
                result["state"]
            );
            thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Installation<'_> {
    fn drop(&mut self) {
        self.stop()
    }
}

#[test]
fn private_files_cross_the_normal_cli_and_daemon_and_survive_a_lost_ack_and_restart() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let fixture = FixtureDatabase::for_path(&dir.join("file-bot")).unwrap();
    let db = Persistence::connect(&fixture.config).unwrap();
    db.migrate().unwrap();
    db.transaction::<_,Error,_>(|tx|tx.execute_batch(
        "INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES ('owner','owner@example.test',1,'2026-01-01T00:00:00Z','fixture');
         INSERT INTO telegram_chats(chat_id,email,label,linked_at) VALUES (77,'owner@example.test','Owner','2026-01-01T00:00:00Z')"
    )).unwrap();
    private(&dir.join("postgres.json"),json!({"schema":1,"connection":fixture.config.url,"data_directory":fixture.config.data_directory}).to_string().as_bytes());
    private(&dir.join("empty.json"), br#"{"schema":1,"sources":[]}"#);
    private(&dir.join("fixture"), b"fixture");
    fs::create_dir_all(dir.join("state/deployments")).unwrap();
    let program = std::env::var_os("DEVCOORDINATOR2_TELEGRAM_FIXTURE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_devcoordinator2")));
    assert!(program.is_absolute());
    let mut system = Installation {
        root: dir,
        program,
        bot: Bot::start(),
        daemon: None,
    };
    system.start();
    let items = [
        "opaque.data",
        "clip.mp3",
        "film.mp4",
        "shot.png",
        "uncertain.dat",
    ];
    for (i, key) in items.iter().enumerate() {
        let path = dir.join(key);
        private(&path, &vec![i as u8; if i == 0 { 131_076 } else { 110 }]);
        let request =
            json!({"chat_id":77,"request_key":key,"path":path,"caption":"private fixture caption"});
        let queued = system.call(&["telegram-send-file"], request.clone());
        assert_eq!(queued["state"], "queued");
        if i == 4 {
            let deadline = Instant::now() + Duration::from_secs(20);
            while system.bot.sent.load(Ordering::Acquire) < 5 {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(system.status(key)["state"], "sending");
            system.stop();
            // Only expire the in-flight claim in this owned disposable database.
            db.transaction::<_,Error,_>(|tx|tx.execute_batch("UPDATE telegram_file_transfers SET send_deadline='2001-01-01T00:00:00Z' WHERE state='sending'")).unwrap();
            system.start();
            assert_eq!(
                system.wait(key, "unconfirmed")["reason"],
                "delivery_uncertain"
            );
        } else {
            let accepted = system.wait(key, "accepted");
            assert_eq!(accepted["message_id"], 601 + i);
            assert_eq!(system.call(&["telegram-send-file"], request), accepted);
        }
    }
    for (i, key) in items[..4].iter().enumerate() {
        assert_eq!(system.status(key)["message_id"], 601 + i);
    }
    assert_eq!(system.bot.sent.load(Ordering::Acquire), 5);
    assert_eq!(system.status(items[4])["state"], "unconfirmed");
    system.stop();
    let sent:i64=db.read::<_,Error,_>(|c|c.query_row("SELECT count(*) FROM telegram_visible_history h JOIN telegram_codex_routes USING(history_id)
      WHERE status='sent' AND h.chat_id=77 AND message_id BETWEEN 601 AND 604",[],|r|r.get(0))).unwrap();
    assert_eq!(sent, 4);
    let remaining: i64 = db
        .read::<_, Error, _>(|c| {
            c.query_row("SELECT count(*) FROM telegram_file_chunks", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(remaining, 0);
}
