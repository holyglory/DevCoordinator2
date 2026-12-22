//! Exercise the real resident process and its stdio transport. The helper is
//! another invocation of this test binary, so no shell or test host is needed.
use base64::{Engine, engine::general_purpose::STANDARD};
use devcoordinator2_worker::{Demand, Job, Reply, Request, archive, digest_file};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::{TempDir, tempdir};

#[path = "resident/ticket.rs"]
mod ticket;

const BIN: &str = env!("CARGO_BIN_EXE_devcoordinator2-worker");
const DEADLINE: Duration = Duration::from_secs(20);

#[test]
#[ignore = "launched by the worker inside a disposable test directory"]
fn job_binary() {
    let (root, mode): (PathBuf, String) =
        serde_json::from_slice(&fs::read("tracked.json").unwrap()).unwrap();
    let mut counter = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("starts"))
        .unwrap();
    writeln!(counter, "started").unwrap();
    let native = matches!(mode.as_str(), "native" | "native-temp");
    assert_eq!(std::env::var_os("WORKER_NATIVE_FIXTURE").is_some(), native);
    let work = std::env::current_dir().unwrap();
    let job_dir = work.parent().unwrap();
    let home = if native {
        root.clone()
    } else {
        job_dir.join("home")
    };
    let temp = if mode == "native" {
        root.clone()
    } else {
        job_dir.join("tmp")
    };
    for (name, expected) in [
        ("HOME", &home),
        ("TMPDIR", &temp),
        ("TEMP", &temp),
        ("TMP", &temp),
    ] {
        let actual = PathBuf::from(std::env::var_os(name).unwrap());
        assert_eq!(
            actual.canonicalize().unwrap(),
            expected.canonicalize().unwrap(),
            "{name}"
        );
    }
    if mode == "native-temp" {
        fs::write(std::env::temp_dir().join("scratch"), b"job data").unwrap();
    }
    if mode == "slow" {
        let start = Instant::now();
        while !root.join("ready").exists() {
            assert!(start.elapsed() < DEADLINE);
            sleep(Duration::from_millis(20));
        }
    }
    println!("retained standard output");
    eprintln!("retained standard error");
    fs::create_dir("artifact").unwrap();
    let mut data = vec![0; if mode == "slow" { (1 << 20) + 32 } else { 42 }];
    getrandom::fill(&mut data).unwrap();
    fs::write("artifact/output", &data).unwrap();
    fs::write(root.join("expected"), data).unwrap();
    if mode == "native" {
        fs::write("summary", b"safe").unwrap();
        fs::write("unrequested", b"private").unwrap();
        fs::hard_link("unrequested", "linked-result").unwrap();
        for dir in ["artifact/picture.png", "standalone.png"] {
            fs::create_dir(dir).unwrap();
            fs::write(Path::new(dir).join("child"), b"nested").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("tracked.json"), "artifact/link").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, "redirect").unwrap();
    }
    if mode == "nonzero" {
        std::process::exit(7);
    }
}

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

struct Session {
    child: Child,
    replies: BufReader<ChildStdout>,
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        self.child.wait().unwrap();
    }
}

impl Session {
    fn open(root: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args(["rpc", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let replies = BufReader::new(child.stdout.take().unwrap());
        Self { child, replies }
    }

    fn send(&mut self, request: Request) -> Reply {
        let input = self.child.stdin.as_mut().unwrap();
        serde_json::to_writer(&mut *input, &request).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
        let mut line = Vec::new();
        assert_ne!(self.replies.read_until(b'\n', &mut line).unwrap(), 0);
        serde_json::from_slice(&line).unwrap()
    }

    fn call(&mut self, request: Request) -> Reply {
        let response = self.send(request);
        assert_eq!(response.error, None);
        response
    }

    fn await_phase(&mut self, job: &Job, phase: &str) -> Reply {
        let start = Instant::now();
        loop {
            let status = self.call(Request::Status { id: job.id.clone() });
            if status.phase == phase {
                return status;
            }
            assert!(
                start.elapsed() < DEADLINE,
                "expected {phase}, saw {}",
                status.phase
            );
            sleep(Duration::from_millis(40));
        }
    }

    fn submit(&mut self, job: &Job, bytes: &[u8]) {
        self.call(Request::Begin { job: job.clone() });
        self.call(write_chunk(job, 0, bytes));
        self.call(Request::Submit { id: job.id.clone() });
    }

    fn read(&mut self, job: &Job, offset: u64) -> Vec<u8> {
        let reply = self.call(Request::Read {
            id: job.id.clone(),
            offset,
        });
        let data = STANDARD.decode(reply.data).unwrap();
        assert_eq!(reply.offset, offset + data.len() as u64);
        data
    }
}

fn write_chunk(job: &Job, offset: u64, bytes: &[u8]) -> Request {
    Request::Write {
        id: job.id.clone(),
        offset,
        data: STANDARD.encode(bytes),
    }
}

fn start(root: &Path) -> (Service, Session) {
    let mut service = Service(
        Command::new(BIN)
            .args(["serve", "--root"])
            .arg(root)
            .env("WORKER_NATIVE_FIXTURE", "private-test-value")
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("TEMP", root)
            .env("TMP", root)
            .spawn()
            .unwrap(),
    );
    let mut session = Session::open(root);
    let at = Instant::now();
    loop {
        assert!(
            service.0.try_wait().unwrap().is_none(),
            "worker exited during startup"
        );
        if session.send(Request::Health).health.is_some() {
            return (service, session);
        }
        assert!(at.elapsed() < DEADLINE, "worker did not start");
        sleep(Duration::from_millis(25));
        session = Session::open(root);
    }
}

#[test]
fn restart_survives_an_offline_probe_holding_the_service_lock() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let (server, session) = start(root);
    drop(session);
    drop(server);
    // An RPC probing the stopped service can briefly own this lock. The
    // scheduler must wait for that probe without admitting two residents.
    let probe = fs::File::options()
        .read(true)
        .write(true)
        .open(root.join("worker-data/serve.lock"))
        .unwrap();
    probe.try_lock_shared().unwrap();
    let mut offline = Session::open(root);
    assert_eq!(
        offline.send(Request::Health).error.as_deref(),
        Some("worker_offline")
    );
    drop(offline);
    let release = std::thread::spawn(move || {
        sleep(Duration::from_millis(200));
        drop(probe);
    });
    let (_server, mut session) = start(root);
    release.join().unwrap();
    assert!(session.call(Request::Health).health.is_some());
}

fn fixture(mode: &str) -> (TempDir, Job, Vec<u8>) {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let archive = root.join("source");
    fs::write(
        root.join("tracked.json"),
        serde_json::to_vec(&(root, mode)).unwrap(),
    )
    .unwrap();
    archive::pack(root, &["tracked.json".into()], &archive).unwrap();
    let bytes = fs::read(&archive).unwrap();
    let job = Job {
        id: "job-1".into(),
        origin: "remote-origin".into(),
        project: "fixture".into(),
        title: "Test command".into(),
        command: vec![
            std::env::current_exe().unwrap().to_str().unwrap().into(),
            "--ignored".into(),
            "--exact".into(),
            "job_binary".into(),
            "--nocapture".into(),
        ],
        native: false,
        demand: Demand::default(),
        outputs: vec!["artifact".into()],
        output_files: vec![],
        hold_for_review: false,
        source_sha256: digest_file(&archive).unwrap(),
        source_bytes: bytes.len() as u64,
        reservation_seconds: 0,
    };
    (temp, job, bytes)
}

fn verify(root: &Path, status: &Reply, bytes: &[u8]) -> serde_json::Value {
    let path = root.join("received");
    assert_eq!(status.result_bytes, bytes.len() as u64);
    fs::write(&path, bytes).unwrap();
    assert_eq!(digest_file(&path).unwrap(), status.result_sha256);
    let output = root.join("unpacked");
    archive::unpack(&path, &output).unwrap();
    if status.phase == "complete" {
        assert!(
            fs::read_to_string(output.join("stdout.log"))
                .unwrap()
                .contains("retained standard output")
        );
        assert!(
            fs::read_to_string(output.join("stderr.log"))
                .unwrap()
                .contains("retained standard error")
        );
        assert!(
            fs::read(output.join("outputs/artifact/output")).unwrap()
                == fs::read(root.join("expected")).unwrap()
        );
    }
    serde_json::from_slice(&fs::read(output.join("result.json")).unwrap()).unwrap()
}

#[test]
fn disconnected_transfers_worker_restart_and_verified_cleanup() {
    let (temp, mut job, bytes) = fixture("slow");
    job.output_files.push("artifact/output".into());
    let root = temp.path();
    let (server, mut session) = start(root);
    let identity = session.call(Request::Health).health.unwrap().worker_id;
    assert!(
        !Command::new(BIN)
            .args(["serve", "--root"])
            .arg(root)
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    session.call(Request::Pause { paused: true });
    session.call(Request::Begin { job: job.clone() });
    let mut changed = job.clone();
    changed.title.push('!');
    assert_eq!(
        session
            .send(Request::Begin { job: changed })
            .error
            .as_deref(),
        Some("different_job")
    );
    let mut corrupt = bytes.clone();
    corrupt[0] ^= 1;
    session.call(write_chunk(&job, 0, &corrupt));
    assert_eq!(
        session
            .send(Request::Submit { id: job.id.clone() })
            .error
            .as_deref(),
        Some("wrong_source_digest")
    );
    let prefix = bytes.len() / 2;
    session.call(write_chunk(&job, 0, &bytes[..prefix]));
    drop(session);
    let mut stale = Session::open(root);
    assert_eq!(
        stale.call(Request::Begin { job: job.clone() }).offset,
        prefix as u64
    );
    drop(server);
    let (server, mut session) = start(root);
    assert_eq!(
        stale
            .send(Request::Submit { id: job.id.clone() })
            .error
            .as_deref(),
        Some("worker_restarted")
    );
    let health = session.call(Request::Health).health.unwrap();
    assert_eq!(health.worker_id, identity);
    assert!(health.exact_output_files);
    assert!(!health.accepting);
    assert_eq!(
        session
            .send(write_chunk(&job, 0, &corrupt))
            .error
            .as_deref(),
        Some("different_chunk")
    );
    session.call(write_chunk(&job, prefix as u64, &bytes[prefix..]));
    assert_eq!(
        session.call(write_chunk(&job, 0, &bytes)).offset,
        bytes.len() as u64
    );
    let submit = Request::Submit { id: job.id.clone() };
    session.call(submit.clone());
    session.call(submit.clone());
    assert_eq!(
        session.call(Request::Health).health.unwrap().queue[0].reason,
        "paused"
    );
    session.call(Request::Pause { paused: false });
    let at = Instant::now();
    while !root.join("starts").exists() {
        assert!(at.elapsed() < DEADLINE);
        sleep(Duration::from_millis(25));
    }
    drop(session);
    drop(server); // the process continues while the scheduler is gone
    let (server, mut session) = start(root);
    assert_eq!(session.call(submit.clone()).phase, "running");
    session.call(Request::Pause { paused: true });
    drop(session);
    fs::write(root.join("ready"), b"").unwrap();
    let mut caller = Session::open(root);
    let status = caller.await_phase(&job, "complete");
    assert_eq!(status.exit_code, Some(0));
    assert!(status.result_bytes > 1 << 20);
    assert_eq!(
        caller
            .send(Request::Ack {
                id: job.id.clone(),
                sha256: "wrong".into()
            })
            .error
            .as_deref(),
        Some("wrong_result_digest")
    );
    let mut received = caller.read(&job, 0);
    assert_eq!(received.len(), 1 << 20);
    drop(caller);
    drop(server);
    let (server, mut resumed) = start(root);
    assert!(resumed.read(&job, 0) == received);
    received.extend(resumed.read(&job, received.len() as u64));
    let report = verify(root, &status, &received);
    assert_eq!(report["exit_code"], 0);
    assert!(
        archive::outputs_complete(
            fs::File::open(root.join("received")).unwrap(),
            &job.outputs,
            &job.output_files
        )
        .unwrap()
    );
    let ack = Request::Ack {
        id: job.id.clone(),
        sha256: status.result_sha256,
    };
    assert_eq!(resumed.call(ack.clone()).phase, "released");
    assert_eq!(
        fs::read_dir(root.join("worker-data/jobs")).unwrap().count(),
        0
    );
    drop(server);
    let (_server, mut retry) = start(root);
    assert_eq!(retry.call(ack).phase, "released");
    assert_eq!(retry.call(submit).phase, "released");
    assert_eq!(retry.call(Request::Begin { job }).phase, "released");
    assert_eq!(
        fs::read_to_string(root.join("starts")).unwrap(),
        "started\n"
    );
    assert!(root.join("tracked.json").exists());
}

#[test]
fn transport_custody_and_direct_jobs_share_the_same_destination_lock() {
    let (temp, mut job, bytes) = fixture("nonzero");
    let root = temp.path();
    let (server, mut session) = start(root);
    let health = session
        .call(Request::Pause { paused: true })
        .health
        .unwrap();
    assert!(health.transport_claims);
    let claim = devcoordinator2_worker::TransportClaim {
        id: format!("transport-{}", "a".repeat(32)),
        origin: "origin-test".into(),
        project: "fixture".into(),
        title: "Wrapper".into(),
        demand: Demand {
            exclusive: vec!["gpu".into()],
            ..Default::default()
        },
    };
    let request = Request::Transport {
        claim: claim.clone(),
    };
    let activate = Request::ActivateTransport {
        id: claim.id.clone(),
        origin: claim.origin.clone(),
    };
    let release = Request::ReleaseTransport {
        id: claim.id.clone(),
        origin: claim.origin.clone(),
    };
    assert_eq!(session.call(request.clone()).phase, "waiting");
    assert!(session.send(activate.clone()).error.is_some());
    session.call(Request::Pause { paused: false });
    assert_eq!(session.call(request.clone()).phase, "reserved");
    assert_eq!(session.call(activate.clone()).phase, "running");
    assert_eq!(session.call(activate).phase, "running");
    let mut other = claim.clone();
    other.demand.quiet = true;
    assert!(
        session
            .send(Request::Transport { claim: other })
            .error
            .is_some()
    );
    job.demand.exclusive.push("gpu".into());
    session.submit(&job, &bytes);
    let check = |session: &mut Session| {
        let queue = session.call(Request::Health).health.unwrap().queue;
        assert_eq!(
            queue.iter().find(|row| row.id == claim.id).unwrap().phase,
            "running"
        );
        assert_eq!(
            queue.iter().find(|row| row.id == job.id).unwrap().reason,
            "resource"
        );
        assert!(!root.join("starts").exists());
    };
    check(&mut session);
    drop(session);
    drop(server);
    let (_server, mut session) = start(root);
    check(&mut session);
    assert!(
        session
            .send(Request::ReleaseTransport {
                id: claim.id.clone(),
                origin: "wrong-origin".into()
            })
            .error
            .is_some()
    );
    assert_eq!(session.call(request).phase, "running");
    assert_eq!(session.call(release.clone()).phase, "released");
    assert_eq!(session.call(release).phase, "released");
    let result = session.await_phase(&job, "complete");
    verify(root, &result, &session.read(&job, 0));
    session.call(Request::Ack {
        id: job.id,
        sha256: result.result_sha256,
    });
    assert!(
        session
            .call(Request::Health)
            .health
            .unwrap()
            .queue
            .is_empty()
    );
}

#[test]
fn device_reservation_local_priority_and_nonzero_process_evidence() {
    let (temp, mut job, bytes) = fixture("nonzero");
    let root = temp.path();
    let (_server, mut session) = start(root);
    let health = session
        .call(Request::Pause { paused: true })
        .health
        .unwrap();
    job.origin = health.worker_id;
    job.demand.exclusive.push("device:phone".into());
    job.reservation_seconds = 30;
    session.submit(&job, &bytes);
    let health = session.call(Request::Health).health.unwrap();
    assert_eq!(health.queue[0].reason, "device_unavailable");
    fs::write(
        root.join("worker-data/devices.json"),
        r#"["phone","phone"]"#,
    )
    .unwrap();
    session.await_phase(&job, "reserved");
    let health = session.call(Request::Health).health.unwrap();
    assert_eq!(health.devices, vec!["phone"]);
    assert!(!root.join("starts").exists());
    let commit = Request::Commit { id: job.id.clone() };
    session.call(commit.clone());
    session.call(commit);
    let status = session.await_phase(&job, "complete");
    let report = verify(root, &status, &session.read(&job, 0));
    assert_eq!(report["exit_code"], 7);
    assert_eq!(status.exit_code, Some(7));
    assert_eq!(
        fs::read_to_string(root.join("starts")).unwrap(),
        "started\n"
    );
    session.call(Request::Ack {
        id: job.id.clone(),
        sha256: status.result_sha256,
    });
    job.id = "job-2".into();
    job.reservation_seconds = 1;
    job.output_files.push("artifact/output".into());
    session.submit(&job, &bytes);
    let health = session.call(Request::Health).health.unwrap();
    assert!(health.queue[0].demand.disk_mb > 0);
    let expired = session.await_phase(&job, "failed");
    assert_eq!(
        session
            .send(Request::Commit { id: job.id.clone() })
            .error
            .as_deref(),
        Some("reservation_expired")
    );
    let other = tempdir().unwrap();
    let report = verify(other.path(), &expired, &session.read(&job, 0));
    assert_eq!(report["failure"], "reservation_expired");
    assert_eq!(
        report["incomplete_outputs"],
        serde_json::json!(["artifact/output"])
    );
    assert!(
        !archive::outputs_complete(
            fs::File::open(other.path().join("received")).unwrap(),
            &job.outputs,
            &job.output_files
        )
        .unwrap()
    );
    assert_eq!(
        fs::read_to_string(root.join("starts")).unwrap(),
        "started\n"
    );
}

fn crafted(path: &str, kind: tar::EntryType) -> Vec<u8> {
    crafted_members(&[(path, kind, b"")])
}

fn crafted_members(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for &(path, kind, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        header.set_entry_type(kind);
        header.set_cksum();
        tar.append(&header, bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn unsafe_sources_cannot_launch_or_write_outside_the_snapshot() {
    use tar::EntryType;
    for name in [
        "../escape",
        "/absolute",
        "C:/file",
        r"..\escape",
        r"\\server\share",
        "nested/../escape",
        "nul.log",
        "AUX",
        "path:stream",
        "path.",
        "nested/./leaf",
        "a//b",
        "trailing ",
        "COM1.ext",
    ] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        let input = root.join("input");
        fs::write(&input, crafted(name, EntryType::Regular)).unwrap();
        assert!(
            archive::unpack(&input, &root.join("work")).is_err(),
            "{name}"
        );
        assert!(!root.join("escape").exists());
    }
    for kind in [
        EntryType::Symlink,
        EntryType::Link,
        EntryType::Fifo,
        EntryType::Directory,
    ] {
        let temp = tempdir().unwrap();
        let input = temp.path().join("input");
        fs::write(&input, crafted("file", kind)).unwrap();
        assert!(archive::unpack(&input, &temp.path().join("work")).is_err());
    }
    let (temp, mut job, _) = fixture("never");
    let root = temp.path();
    let (_server, mut session) = start(root);
    let bytes = crafted("link", EntryType::Symlink);
    fs::write(root.join("source"), &bytes).unwrap();
    job.source_sha256 = digest_file(&root.join("source")).unwrap();
    job.source_bytes = bytes.len() as u64;
    session.submit(&job, &bytes);
    let status = session.await_phase(&job, "failed");
    assert_eq!(
        verify(root, &status, &session.read(&job, 0))["failure"],
        "invalid_source"
    );
    assert!(!root.join("starts").exists());
    session.call(Request::Ack {
        id: job.id,
        sha256: status.result_sha256,
    });
}

#[test]
fn malformed_native_temp_settings_never_fall_back_to_host_storage() {
    let (temp, mut job, bytes) = fixture("native-temp");
    job.native = true;
    let root = temp.path();
    let (_server, mut session) = start(root);
    let marker = root.join("worker-data/job-temp");
    let mut rejected = |id: &str| {
        job.id = id.into();
        session.submit(&job, &bytes);
        let status = session.await_phase(&job, "failed");
        assert_eq!(status.exit_code, None, "{id}");
        assert!(!root.join("starts").exists(), "{id}");
    };
    fs::write(&marker, b"per-job\nextra").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    }
    rejected("trailing-data");
    fs::write(&marker, b"per-job\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
        rejected("wrong-mode");
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let target = root.join("unrelated");
    fs::hard_link(&marker, &target).unwrap();
    rejected("hard-link");
    fs::remove_file(&marker).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        rejected("symlink");
        fs::remove_file(&marker).unwrap();
    }
    fs::create_dir(&marker).unwrap();
    rejected("directory");
    assert_eq!(fs::read(target).unwrap(), b"per-job\n");
}

#[test]
fn native_temp_follows_worker_storage_until_verified_cleanup() {
    let (temp, mut job, bytes) = fixture("native-temp");
    job.native = true;
    let root = temp.path();
    let (_server, mut session) = start(root);
    let data = root.join("worker-data");
    let marker = data.join("job-temp");
    fs::write(&marker, b"per-job\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    }
    session.submit(&job, &bytes);
    let status = session.await_phase(&job, "complete");
    let report = verify(root, &status, &session.read(&job, 0));
    assert_eq!(report["exit_code"], 0);
    let dir = fs::read_dir(data.join("jobs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read(dir.join("tmp/scratch")).unwrap(), b"job data");
    assert!(!root.join("scratch").exists());
    session.call(Request::Ack {
        id: job.id,
        sha256: status.result_sha256,
    });
    assert!(!dir.exists());
    assert!(marker.is_file());
}

#[test]
fn native_profile_and_rejected_outputs_keep_both_logs() {
    let (temp, mut job, bytes) = fixture("native");
    let root = temp.path();
    let (_server, mut session) = start(root);
    job.native = true;
    for files in [
        vec!["../unsafe"],
        vec!["a", "a"],
        vec!["artifact"],
        vec!["a", "a/child"],
        vec!["a/child", "a"],
    ] {
        let mut invalid = job.clone();
        invalid.output_files = files.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            session
                .send(Request::Begin { job: invalid })
                .error
                .as_deref(),
            Some("invalid_job"),
            "{files:?}"
        );
    }
    let mut invalid = job.clone();
    invalid.output_files.push("a".into());
    invalid.outputs.push("a/nested/child".into());
    assert_eq!(
        session
            .send(Request::Begin { job: invalid })
            .error
            .as_deref(),
        Some("invalid_job")
    );
    job.outputs.push("missing".into());
    job.output_files = vec![
        "artifact/output".into(),
        "artifact/picture.png".into(),
        "summary".into(),
        "absent.txt".into(),
        "linked-result".into(),
        "standalone.png".into(),
        #[cfg(unix)]
        "artifact/link".into(),
        #[cfg(unix)]
        "redirect/tracked.json".into(),
    ];
    session.submit(&job, &bytes);
    let status = session.await_phase(&job, "failed");
    assert_eq!(status.exit_code, Some(0));
    let report = verify(root, &status, &session.read(&job, 0));
    assert_eq!(report["failure"], "output_collection_failed");
    let unpacked = root.join("unpacked");
    assert!(!unpacked.join("outputs/artifact/link").exists());
    assert!(!unpacked.join("outputs/redirect").exists());
    assert!(unpacked.join("outputs/artifact/output").is_file());
    assert_eq!(fs::read(unpacked.join("outputs/summary")).unwrap(), b"safe");
    // The recursive request may still collect descendants, but an exact
    // declaration by itself must never enumerate an unexpected directory.
    assert_eq!(
        fs::read(unpacked.join("outputs/artifact/picture.png/child")).unwrap(),
        b"nested"
    );
    assert!(!unpacked.join("outputs/standalone.png").exists());
    assert!(!unpacked.join("outputs/linked-result").exists());
    assert!(!unpacked.join("outputs/missing").exists());
    let incomplete = report["incomplete_outputs"].as_array().unwrap();
    for name in [
        "missing",
        "absent.txt",
        "linked-result",
        "artifact/picture.png",
        "standalone.png",
        #[cfg(unix)]
        "artifact/link",
        #[cfg(unix)]
        "redirect/tracked.json",
    ] {
        assert!(incomplete.contains(&serde_json::json!(name)), "{name}");
    }
    for name in ["summary", "artifact/output"] {
        assert!(!incomplete.contains(&serde_json::json!(name)));
    }
    assert!(
        !archive::outputs_complete(
            fs::File::open(root.join("received")).unwrap(),
            &job.outputs,
            &job.output_files
        )
        .unwrap()
    );
    assert!(
        fs::read_to_string(unpacked.join("stdout.log"))
            .unwrap()
            .contains("retained standard output")
    );
    assert!(
        fs::read_to_string(unpacked.join("stderr.log"))
            .unwrap()
            .contains("retained standard error")
    );
}

#[test]
fn exact_result_requires_an_unambiguous_regular_member_even_if_report_says_success() {
    use tar::EntryType::{Directory, Regular, Symlink};
    let temp = tempdir().unwrap();
    let path = temp.path().join("result.tar.gz");
    let outputs = ["images".to_owned()];
    let files = ["images/picture.png".to_owned()];
    let check = |members: &[(&str, tar::EntryType)], report: &[u8], exact: &[String]| {
        let mut entries = vec![
            ("stdout.log", Regular, &b""[..]),
            ("stderr.log", Regular, &b""[..]),
            ("result.json", Regular, report),
        ];
        entries.extend(members.iter().map(|&(name, kind)| (name, kind, &b""[..])));
        fs::write(&path, crafted_members(&entries)).unwrap();
        archive::outputs_complete(fs::File::open(&path).unwrap(), &outputs, exact)
    };
    let ok = br#"{"started_at":1,"exit_code":0,"failure":null}"#;
    let file = ("outputs/images/picture.png", Regular);
    let sibling = ("outputs/images/picture.png.bak", Regular);
    let child = ("outputs/images/picture.png/child", Regular);
    let parent = ("outputs/images", Regular);
    assert!(check(&[file, sibling], ok, &files).unwrap());
    assert!(check(&[child], ok, &[]).unwrap());
    for members in [
        vec![child],
        vec![sibling],
        vec![file, sibling, file],
        vec![file, child],
        vec![child, file],
        vec![parent, file],
        vec![file, parent],
    ] {
        assert!(!check(&members, ok, &files).unwrap(), "{members:?}");
    }
    for invalid in [
        (file.0, Directory),
        (file.0, Symlink),
        ("outputs/images/../picture.png", Regular),
    ] {
        assert!(check(&[invalid], ok, &files).is_err());
    }
    let not_started = br#"{"started_at":null,"failure":"spawn_failed"}"#;
    assert!(check(&[], not_started, &[]).unwrap());
    assert!(!check(&[], not_started, &files).unwrap());
    // A staged file cannot be evidence of a command that never launched.
    assert!(!check(&[file], not_started, &files).unwrap());
}

#[test]
fn bounded_archive_metadata_and_declared_expansion_allow_normal_long_names() {
    use flate2::{Compression, write::GzEncoder};
    let temp = tempdir().unwrap();
    let root = temp.path();
    let long = format!("file-{}", "x".repeat(110));
    fs::write(root.join(&long), b"ok").unwrap();
    archive::pack(root, std::slice::from_ref(&long), &root.join("valid")).unwrap();
    archive::unpack_source(&root.join("valid"), &root.join("work"), 0).unwrap();
    assert_eq!(fs::read(root.join("work").join(long)).unwrap(), b"ok");
    for (index, kind) in [tar::EntryType::Regular, tar::EntryType::GNULongName]
        .into_iter()
        .enumerate()
    {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_path("oversize").unwrap();
        header.set_entry_type(kind);
        header.set_size(1 << 30);
        header.set_cksum();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes()).unwrap();
        let data = encoder.finish().unwrap();
        let input = root.join("large");
        let target = root.join(index.to_string());
        fs::write(&input, data).unwrap();
        let failure = archive::unpack_source(&input, &target, 0).unwrap_err();
        assert_eq!(
            failure.kind(),
            if index == 0 {
                std::io::ErrorKind::FileTooLarge
            } else {
                std::io::ErrorKind::InvalidData
            }
        );
        assert!(!target.join("oversize").exists());
    }
}

// A deterministic clock keeps the full three-minute policy observable without
// driving the test host to saturation or waiting three real minutes.
#[test]
fn continuous_pressure_backfill_and_measurement_window() {
    use devcoordinator2_worker::{Metrics, QueueItem, Scheduler};
    let mut policy = Scheduler::default();
    let mut sample = Metrics {
        cores: 8,
        cpu_percent: 25.,
        memory_mb: 4096,
        available_mb: 1024,
        free_mb: 4096,
        ..Default::default()
    };
    let job = |cores, local| QueueItem {
        id: format!("job-{cores}"),
        origin: "A".into(),
        project: "test".into(),
        title: "test".into(),
        phase: "waiting".into(),
        local,
        reason: String::new(),
        since: 0,
        demand: Demand {
            cores,
            memory_mb: 128,
            ..Default::default()
        },
    };
    let mut rows = [job(4, false), job(7, true), job(2, true), job(2, false)];
    rows[3].phase = "running".into();
    rows[3].demand.cores = 4;
    assert_eq!(policy.choose(5, &sample, &mut rows, true), Some(2));
    rows[2].demand.memory_mb = 1100;
    assert_eq!(policy.choose(7, &sample, &mut rows, true), None);
    assert_eq!(policy.choose(16, &sample, &mut rows, true), Some(0));
    assert_eq!(policy.choose(17, &sample, &mut rows, false), None);
    sample.cpu_percent = 100.;
    for t in (20..200).step_by(5) {
        assert_eq!(policy.choose(t, &sample, &mut rows, true), Some(0));
    }
    assert_eq!(policy.choose(200, &sample, &mut rows, true), None);
    assert_eq!(rows[0].reason, "sustained_cpu");
    // A missing interval invalidates the last observed load. The larger
    // local job can now use the full estimated capacity.
    assert_eq!(policy.choose(230, &sample, &mut rows, true), Some(1));
    sample.cpu_percent = 1.;
    let mut rows = [job(1, false), job(1, true)];
    rows[1].demand.quiet = true;
    for t in [231, 244, 260] {
        assert_eq!(policy.choose(t, &sample, &mut rows, true), None);
        assert_eq!(rows[0].reason, "quiet_period");
    }
    assert_eq!(policy.choose(261, &sample, &mut rows, true), Some(1));
    rows[1].phase = "reserved".into();
    assert_eq!(policy.choose(262, &sample, &mut rows, true), None);
    assert_eq!(rows[0].reason, "exclusive_measurement");
}
