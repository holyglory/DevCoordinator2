use std::fs::{self, File, FileTimes};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use devcoordinator2_executor_core::source_digest;
use sha2::{Digest, Sha256};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Repository(PathBuf);

impl Repository {
    fn new() -> Self {
        Self::with_format("sha1")
    }

    fn with_format(format: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dc2-source-content-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        git(&path, &["init", "-q", &format!("--object-format={format}")]);
        fs::write(path.join("source.txt"), b"unchanged fixture\n").unwrap();
        fs::write(path.join("data.bin"), [0, 1, 0, 255]).unwrap();
        git(&path, &["add", "source.txt", "data.bin"]);
        Self(path)
    }

    fn digest(&self) -> String {
        source_digest(&self.0).unwrap()
    }

    fn index_digest(&self) -> Sha256 {
        let index = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&self.0)
            .args(["ls-files", "--stage", "-z"])
            .output()
            .unwrap();
        assert!(index.status.success());
        let mut digest = Sha256::new();
        digest.update(b"devcoordinator2-source-v2\0index\0");
        digest.update(index.stdout);
        digest.update(b"\0");
        digest
    }

    fn clean_digest(&self) -> String {
        digest_hex(self.index_digest())
    }
}

fn digest_hex(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Drop for Repository {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture git failed");
}

fn change_time(path: &Path) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(42)))
        .unwrap();
}

#[test]
fn timestamp_and_index_refresh_do_not_change_source_identity() {
    let repo = Repository::new();
    let before = repo.digest();
    assert_eq!(before, repo.clean_digest());
    // A group execute bit (also used for ACL masks) is not Git's executable bit.
    fs::set_permissions(repo.0.join("source.txt"), fs::Permissions::from_mode(0o670)).unwrap();
    change_time(&repo.0.join("source.txt"));
    change_time(&repo.0.join("data.bin"));
    assert_eq!(
        before,
        repo.digest(),
        "stat-only changes are not source edits"
    );
    git(&repo.0, &["update-index", "--refresh"]);
    assert_eq!(before, repo.digest());
    fs::write(repo.0.join("data.bin"), [255, 0, 1, 0]).unwrap();
    let dirty = repo.digest();
    assert_ne!(before, dirty);
    change_time(&repo.0.join("source.txt"));
    assert_eq!(
        dirty,
        repo.digest(),
        "a real dirty file must not make unrelated timestamps significant"
    );
}

#[test]
fn real_bytes_modes_deletion_staging_and_untracked_files_are_detected() {
    let repo = Repository::new();
    let before = repo.digest();
    fs::write(repo.0.join("source.txt"), b"actual edit\n").unwrap();
    assert_ne!(before, repo.digest());
    git(&repo.0, &["add", "source.txt"]);
    let staged = repo.digest();
    assert_ne!(before, staged);
    change_time(&repo.0.join("source.txt"));
    assert_eq!(staged, repo.digest());
    // Ignoring mode changes in a local status display cannot make them safe to reuse.
    git(&repo.0, &["config", "core.filemode", "false"]);
    fs::set_permissions(repo.0.join("source.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    change_time(&repo.0.join("source.txt"));
    let executable = repo.digest();
    assert_ne!(staged, executable);
    git(&repo.0, &["update-index", "--refresh"]);
    assert_eq!(executable, repo.digest());
    fs::set_permissions(repo.0.join("source.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(staged, repo.digest());
    fs::write(repo.0.join("untracked"), b"included\n").unwrap();
    let extra = repo.digest();
    assert_ne!(staged, extra);
    fs::write(repo.0.join("untracked"), b"changed\n").unwrap();
    assert_ne!(extra, repo.digest());
    fs::remove_file(repo.0.join("untracked")).unwrap();
    fs::remove_file(repo.0.join("source.txt")).unwrap();
    assert_ne!(staged, repo.digest());
}

#[test]
fn dirty_records_keep_v2_path_order_across_large_and_small_blobs() {
    let repo = Repository::new();
    let root = &repo.0;
    let mut large = vec![b'a'; 3 * 1024 * 1024 + 7];
    fs::write(root.join("00"), &large).unwrap();
    for i in 1..80 {
        fs::write(root.join(format!("{i:02}")), b"small").unwrap();
    }
    git(root, &["add", "--all"]);
    assert_eq!(repo.digest(), repo.clean_digest());

    // Keep the length, change a byte past the first block, and mix in
    // clean neighbors, a deletion, an untracked path and a later edit.
    large[2 * 1024 * 1024] = b'b';
    fs::write(root.join("00"), &large).unwrap();
    fs::remove_file(root.join("14")).unwrap();
    fs::write(root.join("15-extra"), b"new").unwrap();
    fs::write(root.join("79"), b"edited").unwrap();
    let mut expected = repo.index_digest();
    for (path, contents) in [
        ("00", Some(large.as_slice())),
        ("14", None),
        ("15-extra", Some(b"new")),
        ("79", Some(b"edited")),
    ] {
        expected.update(path);
        expected.update(b"\0");
        if let Some(bytes) = contents {
            let mode = fs::metadata(root.join(path)).unwrap().permissions().mode();
            expected.update(format!("{:o}\0", mode & 0o7777));
            expected.update(bytes);
        } else {
            expected.update(b"missing\0");
        }
    }
    assert_eq!(repo.digest(), digest_hex(expected));
}

#[test]
fn raw_bytes_are_not_hidden_by_git_line_ending_filters() {
    let repo = Repository::new();
    fs::write(repo.0.join(".gitattributes"), b"*.txt text eol=lf\n").unwrap();
    git(&repo.0, &["add", ".gitattributes", "source.txt"]);
    let before = repo.digest();
    fs::write(repo.0.join("source.txt"), b"unchanged fixture\r\n").unwrap();
    let raw = repo.digest();
    assert_ne!(
        before, raw,
        "raw working bytes matter even if Git normalizes line endings"
    );
    git(&repo.0, &["add", "source.txt"]);
    assert_eq!(
        raw,
        repo.digest(),
        "staging LF did not change the CRLF file"
    );
    fs::write(repo.0.join("source.txt"), b"unchanged fixture\n").unwrap();
    assert_eq!(before, repo.digest());
}

#[test]
fn unchanged_symlink_target_is_stable_and_retargeting_is_detected() {
    let repo = Repository::with_format("sha256");
    symlink("source.txt", repo.0.join("link")).unwrap();
    git(&repo.0, &["add", "link"]);
    let before = repo.digest();
    assert_eq!(before, repo.clean_digest());
    git(&repo.0, &["update-index", "--skip-worktree", "link"]);
    fs::remove_file(repo.0.join("link")).unwrap();
    symlink("source.txt", repo.0.join("link")).unwrap();
    assert_eq!(before, repo.digest());
    fs::remove_file(repo.0.join("link")).unwrap();
    symlink("data.bin", repo.0.join("link")).unwrap();
    assert_ne!(before, repo.digest());
    fs::remove_file(repo.0.join("link")).unwrap();
    assert_ne!(before, repo.digest(), "a missing link is also a change");

    // Replacing an indexed parent must not make outside bytes part of the proof.
    let directory = repo.0.join("nested");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("item"), b"original").unwrap();
    git(&repo.0, &["add", "nested/item"]);
    let original = repo.digest();
    let neighbor = tempfile::tempdir().unwrap();
    fs::rename(&directory, neighbor.path().join("moved")).unwrap();
    symlink(neighbor.path().join("moved"), &directory).unwrap();
    let replaced = repo.digest();
    assert_ne!(original, replaced);
    fs::write(neighbor.path().join("moved/item"), b"outside").unwrap();
    assert_eq!(replaced, repo.digest());
}
