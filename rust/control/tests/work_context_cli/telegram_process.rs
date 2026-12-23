//! End-to-end private message transport through the normal CLI, daemon,
//! PostgreSQL and a loopback Bot API. Use only a disposable same-user fixture.
use super::*;
use devcoordinator2_api::persistent_agent::TELEGRAM_MAX_BYTES;
use devcoordinator2_persistence::{Error, Persistence, fixture::FixtureDatabase};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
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
    fn start(maximum: bool) -> Self {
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
                    Ok((socket, _)) => Self::serve(socket, &count, maximum),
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
    fn serve(mut socket: TcpStream, sent: &AtomicUsize, maximum: bool) {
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
            assert!(data.len() <= TELEGRAM_MAX_BYTES as usize + 16 * 1024);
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
        // Only the envelope is text. Keep the opaque file bytes intact.
        let request = String::from_utf8_lossy(&data[..data.len().min(16 * 1024)]);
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
                let part = request
                    .find(&format!("name=\"{field}\"; filename=\"{name}\""))
                    .expect("file part");
                assert!(request.contains("name=\"caption\"\r\n\r\nprivate fixture caption\r\n"));
                let start = part + request[part..].find("\r\n\r\n").unwrap() + 4;
                let boundary = request
                    .lines()
                    .find_map(|line| line.split_once("boundary="))
                    .unwrap()
                    .1;
                let end = format!("\r\n--{boundary}--\r\n");
                let payload = data[start..]
                    .strip_suffix(end.as_bytes())
                    .expect("complete multipart file");
                assert!(payload == content(i, maximum));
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

// Never print the fixture's stderr. It can contain paths, credentials and
// message data. Read only the tail of this attempt and return a fixed label.
fn startup_failure(log: &fs::File) -> &'static str {
    let mut tail = [0; 16 * 1024];
    let Ok(meta) = log.metadata() else {
        return "diagnostic unavailable";
    };
    let offset = meta.len().saturating_sub(tail.len() as u64);
    let Ok(n) = log.read_at(&mut tail, offset) else {
        return "diagnostic unavailable";
    };
    for line in tail[..n].rsplit(|b| *b == b'\n') {
        match line {
            b"daemon endpoint failed: another daemon owns this endpoint" => return "endpoint lease",
            b"daemon endpoint failed: another listener already uses this endpoint" => {
                return "active listener";
            }
            b"daemon initialization failed: PostgreSQL authority unavailable" => return "database",
            b"daemon initialization failed: initial empty route projection unavailable" => {
                return "route projection";
            }
            b"daemon initialization thread panicked" => return "initializer panic",
            _ if line.starts_with(b"daemon endpoint failed:") => return "endpoint",
            _ if line.starts_with(b"daemon database configuration failed:") => {
                return "database configuration";
            }
            _ if line.starts_with(b"daemon initialization thread failed:") => {
                return "initializer thread";
            }
            _ if line.starts_with(b"daemon initialization failed:") => return "initialization",
            _ => {}
        }
    }
    "no startup diagnostic"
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
    fn start(&mut self, phase: &'static str) {
        assert!(self.daemon.is_none());
        let log = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.root.join(format!("{phase}.log")))
            .unwrap();
        let child = self
            .command()
            .arg("daemon")
            .stdout(Stdio::null())
            .stderr(log.try_clone().unwrap())
            .spawn()
            .unwrap();
        // Keep ownership even when readiness or the exact build check fails.
        self.daemon = Some(child);
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(code) = self.daemon.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "isolated daemon {phase} exited early ({code}), {}",
                    startup_failure(&log)
                )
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
                panic!(
                    "isolated daemon {phase} did not become ready, {}",
                    startup_failure(&log)
                )
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn check_endpoint_conflict(&self) {
        // Verify the real refusal path while our first daemon holds the lease.
        // Never put this process's stderr in the test report.
        let mut log = tempfile::tempfile_in(self.root).unwrap();
        writeln!(log, "private fixture marker").unwrap();
        let mut other = self.command();
        other
            .arg("daemon")
            .stdout(Stdio::null())
            .stderr(log.try_clone().unwrap());
        let mut child = other.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("second daemon did not refuse the held endpoint");
            }
            thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(status.code(), Some(1));
        assert_eq!(startup_failure(&log), "endpoint lease");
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
            // Only the daemon's status for this request establishes delivery.
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            );
        }
    }
}

impl Drop for Installation<'_> {
    fn drop(&mut self) {
        self.stop()
    }
}

fn document(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    for (n, block) in bytes.chunks_mut(32 * 1024).enumerate() {
        block.fill(n as u8);
        block[..4].copy_from_slice(&(n as u32).to_be_bytes());
    }
    bytes
}

fn content(i: usize, maximum: bool) -> Vec<u8> {
    if i == 0 {
        document(if maximum {
            TELEGRAM_MAX_BYTES as usize
        } else {
            131_076
        })
    } else {
        vec![i as u8; 110]
    }
}

#[test]
fn private_files_cross_the_normal_cli_and_daemon_and_survive_a_lost_ack_and_restart() {
    exercise_files(false);
}

#[test]
#[ignore = "release check with a 50 MiB private file and 1,600 real upload chunks"]
fn maximum_private_document_reaches_the_bot_intact_once() {
    exercise_files(true);
}

fn exercise_files(maximum: bool) {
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
        bot: Bot::start(maximum),
        daemon: None,
    };
    system.start("initial");
    if !maximum {
        system.check_endpoint_conflict();
    }
    let items = [
        "opaque.data",
        "clip.mp3",
        "film.mp4",
        "shot.png",
        "uncertain.dat",
    ];
    for (i, key) in items.iter().enumerate() {
        let path = dir.join(key);
        let bytes = content(i, maximum);
        private(&path, &bytes);
        let expected = bytes.len() as u64;
        drop(bytes);
        let request =
            json!({"chat_id":77,"request_key":key,"path":path,"caption":"private fixture caption"});
        let queued = system.call(&["telegram-send-file"], request.clone());
        assert_eq!(queued["state"], "queued");
        assert_eq!(queued["received"], expected);
        if i == 4 {
            let deadline = Instant::now() + Duration::from_secs(20);
            while system.bot.sent.load(Ordering::Acquire) < 5 {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(system.status(key)["state"], "sending");
            system.stop();
            // Restart with the original live deadlines, including the
            // maintenance lease left behind by the killed delivery worker.
            system.start("restart");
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
