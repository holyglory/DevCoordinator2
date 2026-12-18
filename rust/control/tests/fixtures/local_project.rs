//! Standalone compatible editor for the local-project integration test.
//! It will only save a fresh, explicitly marked synthetic notebook.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

fn main() {
    assert_ne!(rustix::process::getuid().as_raw(), 0);
    let request: serde_json::Value = serde_json::from_reader(std::io::stdin().take(512)).unwrap();
    assert_eq!(request["version"], 1);
    let phase = request["phase"].as_str().unwrap();
    assert!(matches!(phase, "save" | "open" | "cold_open"));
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
    let expected = b"fixture project v1\nsquare = 49\n";
    if phase == "save" {
        assert_eq!(read(), b"dc2 disposable blank notebook\n");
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
    for (name, data) in [("chapter.txt", bytes), ("notebook.txt", read())] {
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
