//! Standalone compatible editor for the local-project integration test.
//! It will only save a fresh, explicitly marked synthetic notebook.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const INTERRUPTED: &[u8] = b"dc2 disposable interrupted notebook\n";
const FAILED: &[u8] = b"dc2 disposable invalid reply notebook\n";
const LINGERING: &[u8] = b"dc2 disposable lingering notebook\n";
const VERSIONED: &[u8] = b"dc2 disposable versioned notebook\n";
const SLOW_OPEN: &[u8] = b"dc2 disposable slow cold open\n";
const WORKING_SAVE: &[u8] = b"dc2 disposable working save\n";
const EMPTY_SAVE: &[u8] = b"dc2 disposable empty save\n";
const IGNORE_SAVE: &[u8] = b"dc2 disposable metadata save\n";
const CHANGE_WORKSPACE: &[u8] = b"dc2 disposable change workspace\n";
const REPLACE_REGISTRATION: &[u8] = b"dc2 disposable replace registration\n";
const CHANGE_BRANCH: &[u8] = b"dc2 disposable change branch\n";

fn git(args: &[&str]) -> Vec<u8> {
    git_at(std::path::Path::new("/proc/self/fd/3"), args)
}

fn git_at(root: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("/usr/bin/git")
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    output.stdout
}

fn main() {
    assert_ne!(rustix::process::getuid().as_raw(), 0);
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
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
    let version = request["version"].as_u64().unwrap();
    assert!(matches!(version, 1..=3));
    let phase = request["phase"].as_str().unwrap();
    assert!(matches!(phase, "save" | "open" | "cold_open"));
    let expected = b"fixture project v1\nsquare = 49\n";
    let marker = read();
    if version >= 2 {
        assert!(matches!(
            marker.as_slice(),
            VERSIONED
                | SLOW_OPEN
                | WORKING_SAVE
                | EMPTY_SAVE
                | IGNORE_SAVE
                | CHANGE_WORKSPACE
                | CHANGE_BRANCH
                | REPLACE_REGISTRATION
        ));
    }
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
        } else if version == 1 {
            assert_eq!(marker, b"dc2 disposable blank notebook\n");
        }
        if marker == EMPTY_SAVE {
            git(&["commit", "--allow-empty", "-m", "Unchanged notebook"]);
        } else if marker == IGNORE_SAVE {
            std::fs::write(project.join(".gitignore"), ".local/\n.cache/\n").unwrap();
            git(&["commit", "-m", "Only ignore rules", "--", ".gitignore"]);
        } else {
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
            if version >= 2 && marker != WORKING_SAVE {
                git(&["add", "--", "chapter.txt"]);
                git(&["commit", "-m", "Save synthetic chapter"]);
            }
        }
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
    let mut files = Vec::new();
    if version >= 2 {
        // Read actual committed data independently in each fresh editor.
        if marker == SLOW_OPEN && phase == "cold_open" {
            // Simulate a client that never responds. Only the observer's
            // configured timeout and process cleanup can finish this turn.
            loop {
                std::thread::park();
            }
        }
        if marker != WORKING_SAVE {
            assert_eq!(git(&["show", "HEAD:chapter.txt"]), expected);
        }
        if marker == CHANGE_WORKSPACE && phase == "open" {
            std::fs::write(
                project.join(".git/editor-workspace.json"),
                b"{\"schema\":2}",
            )
            .unwrap();
        }
        if marker == CHANGE_BRANCH && phase == "cold_open" {
            git(&["branch", "-m", "other"]);
        }
        if marker == REPLACE_REGISTRATION && phase == "cold_open" {
            let registration = project.join(".git/editor-workspace.json");
            let temp = project.join(".git/new");
            std::fs::copy(&registration, &temp).unwrap();
            std::fs::rename(temp, registration).unwrap();
        }
        for dir in [".local", ".cache"] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
        }
        std::fs::write(
            project.join(".local/session.log"),
            format!("runtime-session {phase}"),
        )
        .unwrap();
        std::fs::write(
            project.join(".cache/layout.bin"),
            request["challenge"].as_str().unwrap(),
        )
        .unwrap();
    }
    fn inventory(
        root: &std::path::Path,
        files: &mut Vec<std::path::PathBuf>,
        dir: &std::path::Path,
        version: u64,
    ) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap();
            if version >= 2
                && matches!(
                    relative.to_str(),
                    Some(".git" | ".local/session.log" | ".cache/layout.bin" | ".session.py")
                )
            {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                inventory(root, files, &path, version);
            } else {
                assert!(entry.file_type().unwrap().is_file());
                files.push(relative.to_owned());
            }
        }
    }
    inventory(project, &mut files, project, version);
    files.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    for path in files {
        let data = std::fs::read(project.join(&path)).unwrap();
        let name = path.as_os_str().as_encoded_bytes();
        generation.update((name.len() as u32).to_be_bytes());
        generation.update(name);
        generation.update((data.len() as u64).to_be_bytes());
        generation.update(data);
    }
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let design = generation.finalize();
    let mut reply = json!({"version":version,"phase":phase,"pid":std::process::id()});
    let generation = if version == 3 {
        let revision = git(&["rev-parse", "HEAD"]);
        let source = Sha256::new()
            .chain_update(b"devcoordinator2-saved-source-v3\0")
            .chain_update(std::str::from_utf8(&revision).unwrap().trim().as_bytes())
            .finalize();
        let mut linked = Sha256::new().chain_update(b"devcoordinator2-children-v3\0");
        for (index, kind) in request["children"].as_array().unwrap().iter().enumerate() {
            let kind = kind.as_u64().unwrap();
            assert!(matches!(kind, 1 | 2));
            let child = std::path::PathBuf::from(format!("/proc/self/fd/{}", index + 4));
            let value = std::fs::read(child.join("part.txt")).unwrap();
            assert_eq!(value, b"private-material");
            let child_generation = Sha256::new()
                .chain_update(b"devcoordinator2-project-v1\0")
                .chain_update(8u32.to_be_bytes())
                .chain_update(b"part.txt")
                .chain_update((value.len() as u64).to_be_bytes())
                .chain_update(value)
                .finalize();
            linked.update([kind as u8]);
            if kind == 2 {
                let revision = git_at(&child, &["rev-parse", "HEAD"]);
                linked.update(
                    Sha256::new()
                        .chain_update(b"devcoordinator2-project-v2\0")
                        .chain_update(std::str::from_utf8(&revision).unwrap().trim().as_bytes())
                        .chain_update([0])
                        .chain_update(child_generation)
                        .finalize(),
                );
            } else {
                linked.update(child_generation);
            }
        }
        let linked = linked.finalize();
        reply["children_sha256"] = json!(hex(&linked));
        reply["saved_source_sha256"] = json!(hex(&source));
        reply["working_sha256"] = json!(hex(&design));
        hex(&Sha256::new()
            .chain_update(b"devcoordinator2-project-v3\0")
            .chain_update(source)
            .chain_update(design)
            .chain_update(linked)
            .finalize())
    } else if version == 1 {
        hex(&design)
    } else {
        let revision = git(&["rev-parse", "HEAD"]);
        let mut hash = Sha256::new();
        hash.update(b"devcoordinator2-project-v2\0");
        hash.update(std::str::from_utf8(&revision).unwrap().trim().as_bytes());
        hash.update([0]);
        hash.update(design);
        hex(&hash.finalize())
    };
    let challenge = request["challenge"].as_str().unwrap();
    let answer = Sha256::digest(format!(
        "devcoordinator2-open-v{version}\0{phase}\0{challenge}{generation}"
    ));
    reply["generation_sha256"] = json!(generation);
    reply["response_sha256"] = json!(hex(&answer));
    println!("{reply}");
}
