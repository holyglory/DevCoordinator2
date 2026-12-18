//! Standalone compatible editor for the local-project integration test.
//! It will only save a fresh, explicitly marked synthetic notebook.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const INTERRUPTED: &[u8] = b"dc2 disposable interrupted notebook\n";
const FAILED: &[u8] = b"dc2 disposable invalid reply notebook\n";
const LINGERING: &[u8] = b"dc2 disposable lingering notebook\n";

fn main() {
    assert_ne!(rustix::process::getuid().as_raw(), 0);
    let project = std::path::Path::new("/proc/self/fd/3");
    let path = project.join("notebook.txt");
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC;
    let read = || {
        let handle = rustix::fs::open(
            &path,
            flags | rustix::fs::OFlags::RDONLY,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let mut bytes = vec![];
        std::fs::File::from(handle)
            .take(100)
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    };
    if std::env::args().nth(1).as_deref() == Some("hold-notebook") {
        let marker = read();
        assert!(matches!(
            marker.as_slice(),
            INTERRUPTED | FAILED | LINGERING
        ));
        let handle = rustix::fs::open(
            &path,
            flags | rustix::fs::OFlags::RDONLY,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        rustix::fs::flock(
            &handle,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        )
        .unwrap();
        std::fs::File::create_new(project.join("ready")).unwrap();
        if marker == FAILED {
            std::io::stdout().write_all(&[b'x'; 1025]).unwrap();
            std::io::stdout().flush().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while !project.join("finish").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    let request: serde_json::Value = serde_json::from_reader(std::io::stdin().take(512)).unwrap();
    assert_eq!(request["version"], 1);
    let phase = request["phase"].as_str().unwrap();
    assert!(matches!(phase, "save" | "open" | "cold_open"));
    let expected = b"fixture project v1\nsquare = 49\n";
    let marker = read();
    if phase == "save" {
        if matches!(marker.as_slice(), INTERRUPTED | FAILED | LINGERING) {
            let mut helper = std::process::Command::new("/proc/self/exe");
            helper.arg("hold-notebook");
            if marker != LINGERING {
                let _ = helper.status().unwrap();
                std::process::exit(7);
            }
            // Return a valid save reply while a helper still owns the file.
            let holder = std::thread::spawn(move || {
                helper.stdout(std::process::Stdio::null()).status().unwrap()
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !project.join("ready").exists() {
                assert!(!holder.is_finished() && Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        } else {
            assert_eq!(marker, b"dc2 disposable blank notebook\n");
        }
        let output = rustix::fs::open(
            project.join("chapter.txt"),
            flags
                | rustix::fs::OFlags::WRONLY
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::EXCL,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .unwrap();
        let mut output = std::fs::File::from(output);
        output.write_all(expected).unwrap();
        output.sync_all().unwrap();
    } else if marker == LINGERING {
        std::fs::File::create_new(project.join("unexpected-reopen")).unwrap();
        std::process::exit(7);
    }
    let bytes = std::fs::read(project.join("chapter.txt")).unwrap();
    assert_eq!(bytes, expected);
    let text = std::str::from_utf8(&bytes).unwrap();
    let result: i32 = text
        .lines()
        .nth(1)
        .unwrap()
        .strip_prefix("square = ")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(result, 7 * 7);
    let mut generation = Sha256::new();
    generation.update(b"devcoordinator2-project-v1\0");
    let mut files = vec![("chapter.txt", bytes), ("notebook.txt", read())];
    if marker == LINGERING {
        files.push(("ready", Vec::new()));
    }
    for (name, data) in files {
        generation.update((name.len() as u32).to_be_bytes());
        generation.update(name.as_bytes());
        generation.update((data.len() as u64).to_be_bytes());
        generation.update(data);
    }
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let generation = hex(&generation.finalize());
    let challenge = request["challenge"].as_str().unwrap();
    let answer = Sha256::digest(format!(
        "devcoordinator2-open-v1\0{phase}\0{challenge}{generation}"
    ));
    println!(
        "{}",
        json!({
            "version":1,"phase":phase,"pid":std::process::id(),
            "generation_sha256":generation, "response_sha256":hex(&answer)
        })
    );
}
