//! Test-only process fixture for executor integration tests.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::os::fd::FromRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

use serde_json::json;

fn argument(index: usize, label: &str) -> Result<String, String> {
    env::args()
        .nth(index)
        .ok_or_else(|| format!("missing {label}"))
}

fn environment(name: &str) -> Result<String, String> {
    env::var(name).map_err(|_| format!("missing {name}"))
}

fn descriptor(name: &str) -> Result<File, String> {
    let raw = environment(name)?
        .parse::<i32>()
        .map_err(|_| format!("invalid {name}"))?;
    // SAFETY: the executor intentionally passes this owned descriptor to the
    // fixture process. Each action opens it once and exits after the write.
    Ok(unsafe { File::from_raw_fd(raw) })
}

fn write_descriptor(name: &str, payload: &[u8]) -> Result<(), String> {
    descriptor(name)?
        .write_all(payload)
        .map_err(|error| format!("cannot write {name}: {error}"))
}

fn sleep_seconds(seconds: u64) {
    thread::sleep(Duration::from_secs(seconds));
}

fn diagnostics_path(name: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(environment("DEVCOORDINATOR_DIAGNOSTICS_DIR")?).join(name))
}

fn write_valid_junit(path: &Path) -> Result<(), String> {
    fs::write(
        path,
        "<testsuite><testcase name=\"rejects\" classname=\"Parser\"><failure file=\"src/parser.rs\" line=\"17\" column=\"3\" expected=\"ready\" actual=\"pending\"/></testcase></testsuite>",
    )
    .map_err(|error| error.to_string())
}

// Capture the state once, before binding the listener. A late database or
// cache cannot make an out-of-order restart appear to have succeeded.
fn dependencies_at_start() -> Option<bool> {
    let database = env::var("DC2_PORT_DB").ok()?;
    let cache = env::var("DC2_PORT_CACHE").ok()?.parse::<u16>().ok()?;
    let ready = Command::new("/usr/bin/pg_isready")
        .args(["-q", "-h", "127.0.0.1", "-p", &database, "-t", "2"])
        .output()
        .is_ok_and(|output| output.status.success());
    let ping = || -> io::Result<bool> {
        let mut connection = std::net::TcpStream::connect(("127.0.0.1", cache))?;
        connection.set_read_timeout(Some(Duration::from_secs(2)))?;
        connection.write_all(b"PING\r\n")?;
        let mut reply = [0; 7];
        connection.read_exact(&mut reply)?;
        Ok(&reply == b"+PONG\r\n")
    };
    Some(ready && ping().unwrap_or(false))
}

fn saved_fixture_row() -> Option<i32> {
    let url = env::var("DATABASE_URL").ok()?;
    let (credentials, endpoint) = url.strip_prefix("postgresql://")?.split_once('@')?;
    let (user, password) = credentials.split_once(':')?;
    let port = env::var("DC2_PORT_DB").ok()?.parse::<u16>().ok()?;
    if user != "app" || endpoint != format!("127.0.0.1:{port}/app") {
        return None;
    }
    let output = Command::new("/usr/bin/psql")
        .env("PGPASSWORD", password)
        .env("PGCONNECT_TIMEOUT", "2")
        .args([
            "-X",
            "-w",
            "-h",
            "127.0.0.1",
            "-p",
            &port.to_string(),
            "-U",
            "app",
            "-d",
            "app",
            "-tA",
            "-c",
            "select x from keep",
        ])
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn serve_http(version: &str) -> Result<i32, String> {
    let dependencies_ready_at_start = dependencies_at_start();
    let mut first_health_response_ns: Option<u64> = None;
    let port = environment("PORT")?
        .parse::<u16>()
        .map_err(|_| "invalid PORT".to_owned())?;
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|error| error.to_string())?;
    for connection in listener.incoming() {
        let mut stream = connection.map_err(|error| error.to_string())?;
        let mut request = [0u8; 4096];
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        // TCP readiness probes close without an HTTP request. A disconnected
        // client must not terminate the server used to test live ownership.
        let Ok(count) = stream.read(&mut request) else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let slow_health = request[..count].starts_with(b"GET /cold-restart-ready ");
        if slow_health {
            thread::sleep(Duration::from_millis(840));
        }
        // Only the test-specific route queries the disposable database.
        // Keep health probes and all other fixtures independent of psql.
        let saved_row = if request[..count].starts_with(b"GET /saved-row ")
            && env::var("FIXTURE_REVIEW_MODE").is_ok_and(|value| value == "v1")
        {
            saved_fixture_row()
        } else {
            None
        };
        let mut response = json!({
            "version": version,
            "generation": env::var("DC2_GENERATION").ok(),
            "has_db": env::var_os("DATABASE_URL").is_some(),
            "dependencies_ready_at_start": dependencies_ready_at_start,
            "saved_row": saved_row,
            "server_pid": std::process::id(),
            "review_enabled": env::var("FIXTURE_REVIEW_MODE").is_ok_and(|value| value == "v1"),
            "cache_port": env::var("DC2_PORT_CACHE").ok(),
            "port": env::var("PORT").ok(),
        });
        if let Some(at) = first_health_response_ns {
            response["first_health_response_ns"] = json!(at);
        }
        let body = serde_json::to_vec(&response).map_err(|error| error.to_string())?;
        // A later GET can queue behind a delayed probe. Record when we
        // answered, so a premature readiness notification fails the check.
        let sent_at = std::time::SystemTime::now();
        let sent = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .and_then(|()| stream.write_all(&body));
        if slow_health && sent.is_ok() && first_health_response_ns.is_none() {
            first_health_response_ns = sent_at
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|elapsed| elapsed.as_nanos().try_into().ok());
        }
    }
    Ok(0)
}

#[cfg(target_os = "linux")]
fn hold_terminal_ipc() -> Result<i32, String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::{fs::OpenOptionsExt, net::UnixListener, net::UnixStream};
    let mode = argument(2, "terminal IPC fixture mode")?;
    let uid = environment("FIXTURE_IPC_UID")?
        .parse::<u32>()
        .map_err(|e| e.to_string())?;
    let gid = environment("FIXTURE_IPC_GID")?
        .parse::<u32>()
        .map_err(|e| e.to_string())?;
    let network = env::var("FIXTURE_IPC_NETWORK").unwrap_or_default();
    let original = File::open("/proc/self/ns/net").map_err(|e| e.to_string())?;
    if !network.is_empty() && unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let mut listener = None;
    let mut pipe = None;
    if mode == "socket" || mode == "socket-unlinked" {
        let endpoint = PathBuf::from(environment("FIXTURE_IPC_ENDPOINT")?);
        listener = Some(UnixListener::bind(&endpoint).map_err(|e| e.to_string())?);
        let name = std::ffi::CString::new(endpoint.as_os_str().as_encoded_bytes())
            .map_err(|e| e.to_string())?;
        if unsafe { libc::chown(name.as_ptr(), uid, gid) } != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        fs::set_permissions(endpoint, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        if mode == "socket-unlinked" {
            fs::remove_file(environment("FIXTURE_IPC_ENDPOINT")?).map_err(|e| e.to_string())?;
        }
    } else if mode == "fifo" || mode == "run-lease" || mode == "mapped" {
        pipe = Some(
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(environment("FIXTURE_IPC_ENDPOINT")?)
                .map_err(|e| e.to_string())?,
        );
        if mode == "run-lease"
            && unsafe {
                libc::flock(
                    pipe.as_ref().unwrap().as_raw_fd(),
                    libc::LOCK_EX | libc::LOCK_NB,
                )
            } != 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
    } else if mode != "producer" && mode != "unbound" {
        return Err("invalid terminal IPC fixture mode".into());
    }
    if network == "detached"
        && unsafe { libc::setns(original.as_raw_fd(), libc::CLONE_NEWNET) } != 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    if unsafe { libc::setgroups(0, std::ptr::null()) } != 0
        || unsafe { libc::setgid(gid) } != 0
        || unsafe { libc::setuid(uid) } != 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    struct Mapping(*mut libc::c_void, usize);
    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: this fixture owns the successful read-only mmap below.
            unsafe {
                libc::munmap(self.0, self.1);
            }
        }
    }
    let _mapping = if mode == "mapped" {
        let file = pipe.take().ok_or("mapping fixture file missing")?;
        let length = usize::try_from(file.metadata().map_err(|e| e.to_string())?.len())
            .map_err(|e| e.to_string())?;
        if length == 0 {
            return Err("mapping fixture file is empty".into());
        }
        // SAFETY: a real owned file is mapped read-only; its FD is deliberately
        // closed so native inspection must recognize the kernel mapping.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(io::Error::last_os_error().to_string());
        }
        drop(file);
        Some(Mapping(mapped, length))
    } else {
        None
    };
    let _unbound = if mode == "unbound" {
        fn socket() -> File {
            let raw =
                unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
            assert!(raw >= 0, "fixture unbound socket unavailable");
            unsafe { File::from_raw_fd(raw) }
        }
        // No bind, connect, port reservation or traffic. A live unrelated
        // socket plus reused descriptor slots must not block the checkout.
        let keep = socket();
        thread::spawn(|| {
            loop {
                let _socket = socket();
                thread::sleep(Duration::from_millis(1));
            }
        });
        Some(keep)
    } else {
        None
    };
    let mut gate =
        UnixStream::connect(environment("FIXTURE_IPC_GATE")?).map_err(|e| e.to_string())?;
    gate.write_all(b"ready").map_err(|e| e.to_string())?;
    let mut release = [0];
    let _ = gate.read(&mut release).map_err(|e| e.to_string())?;
    drop((listener, pipe));
    Ok(0)
}

fn run() -> Result<i32, String> {
    let action = argument(1, "action")?;
    match action.as_str() {
        #[cfg(target_os = "linux")]
        "hold-terminal-ipc" => hold_terminal_ipc(),
        "terminal-dotnet-ipc" => {
            use std::os::unix::{ffi::OsStringExt, net::UnixListener};
            let scratch = PathBuf::from(environment("TMPDIR")?);
            let status = fs::read_to_string("/proc/self/stat").map_err(|e| e.to_string())?;
            let ticks = status
                .rsplit_once(')')
                .and_then(|(_, tail)| tail.split_whitespace().nth(19))
                .ok_or("fixture process start ticks missing")?;
            let mut producer = (
                std::process::id(),
                ticks.parse::<u64>().map_err(|e| e.to_string())?,
            );
            if let Some(gate) = env::args().nth(3) {
                use std::io::BufRead;
                let mut gate =
                    std::os::unix::net::UnixStream::connect(gate).map_err(|e| e.to_string())?;
                gate.write_all(b"ready").map_err(|e| e.to_string())?;
                let mut message = String::new();
                io::BufReader::new(gate)
                    .read_line(&mut message)
                    .map_err(|e| e.to_string())?;
                producer = serde_json::from_str(&message).map_err(|e| e.to_string())?;
            }
            let (pid, ticks) = producer;
            let full = scratch.join(format!("dotnet-diagnostic-{pid}-{ticks}-socket"));
            // Older runtimes used this exact sockaddr_un byte boundary.
            let socket = PathBuf::from(std::ffi::OsString::from_vec(
                full.as_os_str()
                    .as_encoded_bytes()
                    .iter()
                    .copied()
                    .take(107)
                    .collect(),
            ));
            let fifo_only = argument(2, "outcome")?.ends_with("-fifo-only");
            let listener = match UnixListener::bind(&socket) {
                Ok(listener) => {
                    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
                        .map_err(|e| e.to_string())?;
                    Some(listener)
                }
                Err(error)
                    if fifo_only && socket.is_dir() && error.kind() == io::ErrorKind::AddrInUse =>
                {
                    None
                }
                Err(error) => return Err(error.to_string()),
            };
            for direction in ["in", "out"] {
                let pipe = scratch.join(format!("clr-debug-pipe-{pid}-{ticks}-{direction}"));
                let encoded = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes())
                    .map_err(|e| e.to_string())?;
                // SAFETY: this is a new FIFO inside the governed fixture scratch.
                if unsafe { libc::mkfifo(encoded.as_ptr(), 0o700) } != 0 {
                    return Err(io::Error::last_os_error().to_string());
                }
                fs::set_permissions(&pipe, fs::Permissions::from_mode(0o700))
                    .map_err(|e| e.to_string())?;
            }
            fs::write(
                scratch.join("retained-user-output.txt"),
                b"retained runtime output\n",
            )
            .map_err(|e| e.to_string())?;
            if fifo_only && let Some(listener) = listener {
                drop(listener);
                fs::remove_file(&socket).map_err(|e| e.to_string())?;
            }
            println!(
                "created {} real runtime IPC entries; run evidence must survive relocation",
                if fifo_only { 2 } else { 3 }
            );
            Ok(i32::from(argument(2, "outcome")?.starts_with("failed")))
        }
        "exit" => argument(2, "exit code")?
            .parse::<i32>()
            .map_err(|_| "invalid exit code".to_owned()),
        "case-status" => {
            let value = argument(2, "case value")?;
            println!("{value}");
            Ok(i32::from(value == "bad"))
        }
        "manifest" => {
            let kind = argument(2, "manifest kind")?;
            let payload: Option<Vec<u8>> = match kind.as_str() {
                "431-cases" => Some(
                    serde_json::to_vec(&json!({
                        "schema": 2,
                        "cases": (0..431).map(|index| json!({
                            "id": format!("case-{index:04}"),
                            "args": [if index < 6 { "bad" } else { "good" }],
                        })).collect::<Vec<_>>()
                    }))
                    .map_err(|error| error.to_string())?,
                ),
                "oversized" => Some(vec![b'x'; 2 * 1024 * 1024 + 1]),
                "one-noise" => {
                    print!("ordinary discovery noise");
                    io::stdout().flush().map_err(|error| error.to_string())?;
                    Some(br#"{"schema":2,"cases":[{"id":"one","args":[]}]}"#.to_vec())
                }
                "one-discovery" => {
                    print!("discovery");
                    io::stdout().flush().map_err(|error| error.to_string())?;
                    Some(br#"{"schema":2,"cases":[{"id":"one","args":[]}]}"#.to_vec())
                }
                "missing" => None,
                "invalid" => Some(b"not-json".to_vec()),
                "trailing" => Some(br#"{"schema":2,"cases":[]} {"schema":2,"cases":[]}"#.to_vec()),
                _ => return Err(format!("unknown manifest kind: {kind}")),
            };
            if let Some(payload) = payload {
                write_descriptor("DEVCOORDINATOR_CASE_MANIFEST_FD", &payload)?;
            }
            Ok(0)
        }
        "invalid-manifest-with-child" => {
            let mut child = Command::new(env::current_exe().map_err(|error| error.to_string())?)
                .args(["hold-socket", &argument(2, "descendant socket")?])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| format!("cannot spawn child fixture: {error}"))?;
            let mut ready = [0u8];
            child
                .stdout
                .take()
                .ok_or("missing child readiness pipe")?
                .read_exact(&mut ready)
                .map_err(|e| e.to_string())?;
            let scratch = PathBuf::from(environment("DEVCOORDINATOR_CHECK_SCRATCH")?);
            fs::write(scratch.join("child.pid"), child.id().to_string())
                .map_err(|error| error.to_string())?;
            write_descriptor("DEVCOORDINATOR_CASE_MANIFEST_FD", b"not-json")?;
            Ok(0)
        }
        #[cfg(target_os = "linux")]
        "supervised-reader" => {
            use std::os::unix::fs::MetadataExt;
            let file = fs::metadata("/proc/self/fd/0").map_err(|_| "missing input")?;
            let mode = rustix::fs::fcntl_getfl(io::stdin()).map_err(|_| "missing input mode")?;
            if !file.is_file()
                || file.mode() & 0o777 != 0o400
                || mode.intersects(
                    rustix::fs::OFlags::WRONLY
                        | rustix::fs::OFlags::RDWR
                        | rustix::fs::OFlags::PATH,
                )
                || fs::read_dir("/proc/self/fd")
                    .map_err(|_| "descriptors")?
                    .flatten()
                    .filter(|item| item.file_name() != "0")
                    .any(|item| {
                        fs::metadata(item.path())
                            .is_ok_and(|m| m.dev() == file.dev() && m.ino() == file.ino())
                    })
            {
                return Err("supervised input is not a single read-only regular descriptor".into());
            }
            let mut observed = Vec::new();
            io::stdin()
                .take(128)
                .read_to_end(&mut observed)
                .map_err(|_| "read failed")?;
            if observed != b"opaque supervisor fixture bytes\0\xff" {
                return Err("unexpected supervised input".into());
            }
            let mut socket = std::os::unix::net::UnixStream::connect(argument(2, "socket")?)
                .map_err(|_| "fixture handshake")?;
            socket
                .write_all(b"ready")
                .map_err(|_| "fixture handshake")?;
            socket.read_exact(&mut [0]).map_err(|_| "fixture release")?;
            Ok(0)
        }
        "hold-socket" => {
            let mut socket = std::os::unix::net::UnixStream::connect(argument(2, "socket")?)
                .map_err(|e| e.to_string())?;
            socket.write_all(b"ready").map_err(|e| e.to_string())?;
            io::stdout().write_all(b"1").map_err(|e| e.to_string())?;
            io::stdout().flush().map_err(|e| e.to_string())?;
            let mut end = [0];
            socket.read(&mut end).map_err(|e| e.to_string())?;
            Ok(0)
        }
        "sleep" => {
            let seconds = argument(2, "sleep seconds")?
                .parse::<u64>()
                .map_err(|_| "invalid sleep seconds".to_owned())?;
            sleep_seconds(seconds);
            Ok(0)
        }
        "postgres-isolated-case" => {
            fn query(sql: &str) -> Result<std::process::Output, String> {
                Command::new("/usr/bin/psql")
                    .args(["--no-psqlrc", "--set=ON_ERROR_STOP=1", "-tA", "-c", sql])
                    .output()
                    .map_err(|_| "fixture psql is unavailable".into())
            }
            let count = query("SELECT count(*) FROM seeded")?;
            if !count.status.success() || String::from_utf8_lossy(&count.stdout).trim() != "4096" {
                return Err("case did not receive its isolated seed".into());
            }
            if !query("INSERT INTO seeded VALUES (99999)")?.status.success() {
                return Err("case write collided or lacked ownership".into());
            }
            let template =
                query("SELECT datname FROM pg_database WHERE datname LIKE 'dc2_template_%'")?;
            let template =
                String::from_utf8(template.stdout).map_err(|_| "invalid template identifier")?;
            let template = template.trim();
            if !template
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                || template.is_empty()
            {
                return Err("template identity unavailable".into());
            }
            if query(&format!("ALTER DATABASE {template} ALLOW_CONNECTIONS true"))?
                .status
                .success()
            {
                return Err("case can modify its frozen template".into());
            }
            println!("isolated seed and writable clone verified");
            if let Some(socket_path) = std::env::args().nth(2) {
                let mut socket = std::os::unix::net::UnixStream::connect(socket_path)
                    .map_err(|e| e.to_string())?;
                socket.write_all(b"ready").map_err(|e| e.to_string())?;
                let mut release = [0];
                socket.read_exact(&mut release).map_err(|e| e.to_string())?;
            }
            Ok(0)
        }
        "postgres-query-gate" => {
            let query = Command::new("/usr/bin/psql")
                .args([
                    "--no-psqlrc",
                    "--set=ON_ERROR_STOP=1",
                    "-tA",
                    "-c",
                    &argument(2, "SQL")?,
                ])
                .output()
                .map_err(|e| e.to_string())?;
            io::stdout()
                .write_all(&query.stdout)
                .map_err(|e| e.to_string())?;
            io::stderr()
                .write_all(&query.stderr)
                .map_err(|e| e.to_string())?;
            if !query.status.success() {
                return Ok(query.status.code().unwrap_or(1));
            }
            let mut socket = std::os::unix::net::UnixStream::connect(argument(3, "gate")?)
                .map_err(|e| e.to_string())?;
            socket.write_all(b"ready").map_err(|e| e.to_string())?;
            let mut release = [0];
            socket.read_exact(&mut release).map_err(|e| e.to_string())?;
            Ok(0)
        }
        "sleep-ignore-term" => {
            // SAFETY: setting SIGTERM to SIG_IGN is process-local and is the
            // exact behavior this disposable fixture exists to exercise.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            sleep_seconds(30);
            Ok(0)
        }
        "event" => {
            let identity = argument(2, "event identity")?;
            let run_id = environment("DEVCOORDINATOR_RUN_ID")?;
            let actual_check = environment("DEVCOORDINATOR_CHECK_NAME")?;
            let check = if identity == "wrong" {
                "wrong"
            } else {
                actual_check.as_str()
            };
            let mut payload = serde_json::to_vec(&json!({
                "schema": 2,
                "run_id": run_id,
                "check": check,
                "status": "passed",
                "reason": null,
            }))
            .map_err(|error| error.to_string())?;
            payload.push(b'\n');
            write_descriptor("DEVCOORDINATOR_EVENT_FD", &payload)?;
            sleep_seconds(30);
            Ok(0)
        }
        "repeat-stdout" => {
            let count = argument(2, "byte count")?
                .parse::<usize>()
                .map_err(|_| "invalid byte count".to_owned())?;
            let chunk = vec![b'x'; 64 * 1024];
            let mut remaining = count;
            let mut output = io::stdout().lock();
            while remaining > 0 {
                let current = remaining.min(chunk.len());
                output
                    .write_all(&chunk[..current])
                    .map_err(|error| error.to_string())?;
                remaining -= current;
            }
            Ok(0)
        }
        "streams" => {
            println!("{}", argument(2, "stdout text")?);
            eprintln!("{}", argument(3, "stderr text")?);
            Ok(0)
        }
        "stderr-exit" => {
            eprintln!("{}", argument(2, "stderr text")?);
            argument(3, "exit code")?
                .parse::<i32>()
                .map_err(|_| "invalid exit code".to_owned())
        }
        "large-output-sentinel" => {
            let count = argument(2, "byte count")?
                .parse::<usize>()
                .map_err(|_| "invalid byte count".to_owned())?;
            let mut output = io::stdout().lock();
            output
                .write_all(&vec![b'x'; count])
                .and_then(|()| output.write_all(b"\nFINAL-SENTINEL\n"))
                .map_err(|error| error.to_string())?;
            Ok(0)
        }
        "repeat-stdout-sentinel" => {
            let count = argument(2, "byte count")?
                .parse::<usize>()
                .map_err(|_| "invalid byte count".to_owned())?;
            let sentinel = argument(3, "sentinel")?;
            let mut output = io::stdout().lock();
            output
                .write_all(&vec![b'x'; count])
                .and_then(|()| output.write_all(b"\n"))
                .and_then(|()| output.write_all(sentinel.as_bytes()))
                .and_then(|()| output.write_all(b"\n"))
                .map_err(|error| error.to_string())?;
            Ok(0)
        }
        "print-write-sleep" => {
            println!("{}", argument(2, "stdout text")?);
            io::stdout().flush().map_err(|error| error.to_string())?;
            fs::write(argument(3, "relative path")?, argument(4, "content")?)
                .map_err(|error| error.to_string())?;
            sleep_seconds(
                argument(5, "sleep seconds")?
                    .parse::<u64>()
                    .map_err(|_| "invalid sleep seconds".to_owned())?,
            );
            Ok(0)
        }
        "fifo-signal-wait" => {
            let mut started = OpenOptions::new()
                .write(true)
                .open(argument(2, "started FIFO")?)
                .map_err(|error| error.to_string())?;
            started.write_all(b"1").map_err(|error| error.to_string())?;
            drop(started);
            let mut release = OpenOptions::new()
                .read(true)
                .open(argument(3, "release FIFO")?)
                .map_err(|error| error.to_string())?;
            let mut byte = [0u8; 1];
            release
                .read_exact(&mut byte)
                .map_err(|error| error.to_string())?;
            if byte != *b"1" {
                return Err("release FIFO contained the wrong byte".to_owned());
            }
            Ok(0)
        }
        "wait-fifo" => {
            let mut input = OpenOptions::new()
                .read(true)
                .open(argument(2, "FIFO")?)
                .map_err(|error| error.to_string())?;
            let mut byte = [0u8; 1];
            input
                .read_exact(&mut byte)
                .map_err(|error| error.to_string())?;
            Ok(i32::from(byte != *b"1"))
        }
        "case-streams" => {
            let case = argument(2, "case value")?;
            println!("stdout-{case}");
            eprintln!("stderr-{case}");
            Ok(0)
        }
        "exists-exit" => {
            let path = argument(2, "path")?;
            let missing_code = argument(3, "missing exit code")?
                .parse::<i32>()
                .map_err(|_| "invalid missing exit code".to_owned())?;
            Ok(if Path::new(&path).exists() {
                0
            } else {
                missing_code
            })
        }
        "http-server" => serve_http(&argument(2, "version")?),
        "http-server-file" => {
            let version = fs::read_to_string(argument(2, "version file")?)
                .map_err(|error| error.to_string())?;
            serve_http(version.trim())
        }
        "http-server-restart" => {
            let counter = PathBuf::from(argument(2, "counter path")?);
            let attempt = fs::read_to_string(&counter)
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0)
                + 1;
            fs::write(&counter, attempt.to_string()).map_err(|error| error.to_string())?;
            if attempt < 3 {
                Ok(1)
            } else {
                serve_http(&argument(3, "version")?)
            }
        }
        "read-artifact-catalog" => {
            let cli = argument(2, "candidate CLI")?;
            let socket = PathBuf::from(argument(3, "fixture socket")?);
            let run = argument(4, "run ID")?;
            let source = argument(5, "source digest")?;
            let manifest = argument(6, "manifest digest")?;
            let request = json!({
                "path":env::current_dir().map_err(|error| error.to_string())?,
                "run_id":run,"check":"main","artifact":"archive","manifest_sha256":manifest,
            });
            let response = Command::new(cli)
                .env("DEVCOORDINATOR2_SOCKET", &socket)
                .env(
                    "DEVCOORDINATOR2_SANDBOX_BRIDGE_DIR",
                    socket.with_file_name("sandbox-bridge"),
                )
                .args([
                    "call",
                    "test.artifact.catalog",
                    "--params",
                    &request.to_string(),
                ])
                .output()
                .map_err(|error| error.to_string())?;
            let envelope: serde_json::Value = serde_json::from_slice(&response.stdout)
                .map_err(|_| "worker did not receive a catalog response")?;
            let catalog = &envelope["data"];
            if !response.status.success()
                || catalog["run_id"] != run
                || catalog["run_status"] != "passed"
                || catalog["run_complete"] != true
                || catalog["readiness_eligible"] != true
                || catalog["manifest_sha256"] != manifest
                || catalog["source_sha256"] != source
                || catalog["entries"][0]["path"] != "archive.txt"
            {
                return Err("worker did not receive the eligible source-bound archive".into());
            }
            Ok(0)
        }
        "write-managed-archive" => {
            let path = PathBuf::from(environment("DEVCOORDINATOR_OUTPUT_DIR")?);
            let scratch = PathBuf::from(environment("DEVCOORDINATOR_CHECK_SCRATCH")?);
            let id = environment("DEVCOORDINATOR_RUN_ID")?;
            if path != scratch.join(&id).join("archive")
                || fs::read_dir(&path)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
            {
                return Err("managed output must start empty under the exact run".into());
            }
            fs::write(path.join("archive.txt"), id).map_err(|e| e.to_string())?;
            Ok(0)
        }
        "write-relative" => {
            fs::write(argument(2, "relative path")?, argument(3, "content")?)
                .map_err(|error| error.to_string())?;
            Ok(0)
        }
        "counted-build" | "counted-compile" => {
            let input = fs::read(argument(2, "input")?).map_err(|error| error.to_string())?;
            let counter = PathBuf::from(argument(4, "counter")?);
            let count = fs::read_to_string(&counter)
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0)
                + 1;
            fs::write(&counter, count.to_string()).map_err(|error| error.to_string())?;
            if std::env::args().nth(1).as_deref() == Some("counted-compile") {
                let compiled = Command::new(argument(5, "compiler")?)
                    .args([
                        "-O2",
                        "-S",
                        &argument(2, "input")?,
                        "-o",
                        &argument(3, "output")?,
                    ])
                    .status()
                    .map_err(|e| e.to_string())?;
                return Ok(compiled.code().unwrap_or(1));
            }
            fs::write(argument(3, "output")?, input).map_err(|error| error.to_string())?;
            Ok(0)
        }
        "write-scratch" => {
            let path = PathBuf::from(environment("DEVCOORDINATOR_CHECK_SCRATCH")?)
                .join(argument(2, "scratch filename")?);
            fs::write(path, argument(3, "content")?).map_err(|error| error.to_string())?;
            Ok(0)
        }
        "kill-self" => {
            // SAFETY: the test intentionally terminates only this disposable
            // fixture process to exercise signal reporting.
            unsafe {
                libc::kill(libc::getpid(), libc::SIGKILL);
            }
            Ok(2)
        }
        "break-log-storage" => {
            let diagnostics = PathBuf::from(environment("DEVCOORDINATOR_DIAGNOSTICS_DIR")?);
            let leaf = diagnostics
                .parent()
                .ok_or_else(|| "diagnostics directory has no leaf parent".to_owned())?;
            print!("stored-before-failure");
            io::stdout().flush().map_err(|error| error.to_string())?;
            fs::set_permissions(leaf, fs::Permissions::from_mode(0o500))
                .map_err(|error| error.to_string())?;
            // SAFETY: these are this disposable process's standard streams.
            unsafe {
                libc::close(libc::STDOUT_FILENO);
                libc::close(libc::STDERR_FILENO);
            }
            sleep_seconds(30);
            Ok(0)
        }
        "write-evidence" => {
            let root = PathBuf::from(environment("DEVCOORDINATOR_EVIDENCE_DIR")?);
            fs::create_dir_all(&root).map_err(|error| error.to_string())?;
            fs::write(root.join("journey-evidence.json"), "{\"kind\":\"fixture\"}")
                .map_err(|error| error.to_string())?;
            Ok(0)
        }
        "write-artifact-tree" | "write-failed-artifact-tree" => {
            let root = PathBuf::from("browser-evidence");
            fs::create_dir_all(root.join("nested")).map_err(|error| error.to_string())?;
            fs::write(root.join("result.json"), "{\"ok\":true}\n")
                .map_err(|error| error.to_string())?;
            fs::write(root.join("nested/capture.png"), b"png")
                .map_err(|error| error.to_string())?;
            Ok(if action == "write-failed-artifact-tree" {
                7
            } else {
                0
            })
        }
        "print" => {
            println!("{}", argument(2, "text")?);
            Ok(0)
        }
        "diagnostic-event" => {
            let mut payload = serde_json::to_vec(&json!({
                "schema": 2,
                "run_id": environment("DEVCOORDINATOR_RUN_ID")?,
                "check": environment("DEVCOORDINATOR_CHECK_NAME")?,
                "case": null,
                "status": "failed",
                "exit": {"code": 7, "signal": null},
                "termination_reason": null,
                "source": {"file": "src/parser.rs", "line": 81, "column": 9},
                "error_category": "assertion",
                "expected": null,
                "actual": null,
                "log_refs": [],
            }))
            .map_err(|error| error.to_string())?;
            payload.push(b'\n');
            write_descriptor("DEVCOORDINATOR_DIAGNOSTIC_FD", &payload)?;
            Ok(0)
        }
        "coordinator-diagnostic" => {
            let kind = argument(2, "coordinator diagnostic kind")?;
            let failed = i32::from(kind != "clean");
            let diagnostics = if failed == 0 {
                Vec::new()
            } else {
                vec![json!({
                    "class": "solver",
                    "command_phase": "check",
                    "status": "failed",
                    "exit": {"code": 0, "signal": null},
                    "native_execution_started": true,
                    "cleanup_status": "completed",
                    "retryable": false,
                    "next_action": "none",
                    "stdout_bytes": 0,
                    "stderr_bytes": 0,
                    "cleanup_stderr_bytes": 0,
                })]
            };
            let payload = serde_json::to_vec(&json!({
                "schema": 2,
                "run_id": environment("DEVCOORDINATOR_RUN_ID")?,
                "check": environment("DEVCOORDINATOR_CHECK_NAME")?,
                "case": null,
                "phase": "check",
                "failed_diagnostics": failed,
                "diagnostics": diagnostics,
            }))
            .map_err(|error| error.to_string())?;
            fs::write(diagnostics_path("coordinator.json")?, payload)
                .map_err(|error| error.to_string())?;
            Ok(0)
        }
        "junit" => {
            let kind = argument(2, "JUnit kind")?;
            let path = diagnostics_path("junit.xml")?;
            match kind.as_str() {
                "valid" => write_valid_junit(&path)?,
                "valid-then-crash" => {
                    write_valid_junit(&path)?;
                    return Ok(71);
                }
                "unrelated-failure" => {
                    fs::write(&path, "<testsuite><testcase name=\"rejects\" classname=\"Parser\"><failure file=\"src/parser.rs\" line=\"17\" column=\"3\" expected=\"ready\" actual=\"pending\"/></testcase><testcase name=\"infrastructure\"><error file=\"src/server.rs\" line=\"1\"/></testcase></testsuite>").map_err(|e|e.to_string())?;
                }
                "oversized" => {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .and_then(|file| file.set_len(16 * 1024 * 1024 + 1))
                        .map_err(|error| error.to_string())?;
                }
                "symlink" => {
                    fs::write(&path, "<testsuite/>").map_err(|error| error.to_string())?;
                    fs::remove_file(&path).map_err(|error| error.to_string())?;
                    symlink("/etc/passwd", path).map_err(|error| error.to_string())?;
                }
                "fifo" => {
                    let encoded = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                        .map_err(|_| "FIFO path contains NUL".to_owned())?;
                    // SAFETY: the path is a checked local diagnostics path and
                    // the fixture does not open the FIFO.
                    if unsafe { libc::mkfifo(encoded.as_ptr(), 0o600) } != 0 {
                        return Err(io::Error::last_os_error().to_string());
                    }
                }
                "log-case" => {
                    fs::write(
                        path,
                        "<testsuite name=\"parser\">\n  <testcase classname=\"Parser\" name=\"rejects-final-state\" file=\"src/parser.rs\" line=\"37\" column=\"5\">\n    <failure expected=\"ready\" actual=\"pending\">PRIVATE-JUNIT-PROSE</failure>\n    <failure expected=\"ready\" actual=\"pending\">PRIVATE-JUNIT-PROSE</failure>\n  </testcase>\n</testsuite>",
                    )
                    .map_err(|error| error.to_string())?;
                    println!("structured case output");
                }
                _ => return Err(format!("unknown JUnit kind: {kind}")),
            }
            Ok(0)
        }
        _ => Err(format!("unknown fixture action: {action}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(2)),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
