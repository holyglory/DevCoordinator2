//! Isolated native fingerprint boundaries. The PostgreSQL lifecycle suite owns
//! prepare/move/commit integration; these fixtures isolate exact digest scope,
//! filesystem types and streaming sizes without daemon or authority state.
use super::*;
use std::fs;

struct Fixture {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    owner: (u32, u32),
}

impl Fixture {
    fn new() -> Self {
        Self::in_temporary(tempfile::tempdir().unwrap())
    }

    fn in_temporary(temporary: tempfile::TempDir) -> Self {
        // The ordinary fixture runs as its non-root test driver. A root
        // acceptance driver must name the existing non-root fixture identity.
        let owner = unsafe { (libc::geteuid(), libc::getegid()) };
        let owner = if owner.0 == 0 {
            let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
                .expect("root fixtures require an explicit non-root UID")
                .parse::<u32>()
                .unwrap();
            let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
                .expect("root fixtures require an explicit non-root GID")
                .parse::<u32>()
                .unwrap();
            assert_ne!(uid, 0);
            std::os::unix::fs::chown(temporary.path(), Some(uid), Some(gid)).unwrap();
            (uid, gid)
        } else {
            owner
        };
        let root = temporary.path().join("root");
        fs::create_dir(&root).unwrap();
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::chown(&root, Some(owner.0), Some(owner.1)).unwrap();
        }
        let fixture = Self {
            _temporary: temporary,
            root,
            owner,
        };
        fixture.git(&fixture.root, &["init", "-q", "-b", "main"]);
        fs::write(fixture.root.join("tracked"), b"committed\n").unwrap();
        fixture.git(&fixture.root, &["add", "tracked"]);
        fixture.git(&fixture.root, &["commit", "-qm", "fixture"]);
        fixture
    }

    fn git(&self, source: &Path, arguments: &[&str]) -> String {
        let mut configured = vec![
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=Fingerprint fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ];
        configured.extend(arguments);
        let output = run_git_arguments(
            source,
            Some(self.owner),
            &configured,
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(output.status.success(), "isolated Git fixture failed");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn linked(&self) -> PathBuf {
        let path = self.root.with_file_name("linked");
        self.git(
            &self.root,
            &["worktree", "add", "-qb", "linked", path.to_str().unwrap()],
        );
        path
    }

    fn native(&self, source: &Path) -> NativeIdentity {
        let git_relative = if source == self.root {
            String::new()
        } else {
            fs::read_to_string(source.join(".git"))
                .unwrap()
                .trim()
                .strip_prefix("gitdir: ")
                .unwrap()
                .strip_prefix(self.root.join(".git").to_str().unwrap())
                .unwrap()
                .trim_start_matches('/')
                .to_owned()
        };
        NativeIdentity {
            repository_root: String::new(),
            common: String::new(),
            worktree_root: String::new(),
            git: String::new(),
            git_relative,
        }
    }

    fn fingerprint(&self, source: &Path, version: u32) -> Result<String, ProtocolError> {
        relocation_fingerprint(
            source,
            &self.root,
            &self.native(source),
            version,
            self.owner,
        )
    }
}

fn wheel_record(relative: &str, bytes: &[u8]) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!(
        "{relative},sha256={},{}\r\n",
        URL_SAFE_NO_PAD.encode(Sha256::digest(bytes)),
        bytes.len()
    )
}

pub(super) fn install_wheel_marker(root: &Path) -> PathBuf {
    let site = root.join(".venv/lib/python3.12/site-packages");
    let relative = "workflow/bridge/sdk-core/.git";
    let marker = site.join(relative);
    let metadata = site.join("workflow-1.0.dist-info");
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::create_dir_all(&metadata).unwrap();
    let bytes = b"gitdir: ../../../.git/modules/sdk-core\n";
    fs::write(&marker, bytes).unwrap();
    fs::write(metadata.join("RECORD"), wheel_record(relative, bytes)).unwrap();
    marker
}

#[test]
fn v3_preserves_the_verified_dangling_git_pointer_distributed_inside_a_wheel() {
    let mut fixture = Fixture::new();
    let relative = "workflow/bridge/sdk-core/.git";
    let marker = install_wheel_marker(&fixture.root);
    let bytes = fs::read(&marker).unwrap();
    let cache_copy = fixture._temporary.path().join("wheel-cache-entry");
    fs::hard_link(&marker, &cache_copy).unwrap();
    let expected = fixture.fingerprint(&fixture.root, 3).unwrap();
    fs::rename(&fixture.root, fixture._temporary.path().join("moved")).unwrap();
    let moved = fixture._temporary.path().join("moved");
    fixture.root = moved.clone();
    assert_eq!(fixture.fingerprint(&moved, 3).unwrap(), expected);
    let site = moved.join(".venv/lib/python3.12/site-packages");
    assert_eq!(
        fs::metadata(&cache_copy).unwrap().ino(),
        fs::metadata(site.join(relative)).unwrap().ino()
    );
    let record = site.join("workflow-1.0.dist-info/RECORD");
    fs::write(&record, b"unrelated,sha256=invalid,0\n").unwrap();
    assert!(fixture.fingerprint(&moved, 3).is_err());
    let entry = wheel_record(relative, &bytes);
    fs::write(&record, entry.repeat(2)).unwrap();
    assert!(fixture.fingerprint(&moved, 3).is_err());
    fs::write(&record, entry).unwrap();
    fs::create_dir_all(site.join(".git/modules/sdk-core")).unwrap();
    assert!(fixture.fingerprint(&moved, 3).is_err());
    fs::remove_dir(site.join(".git/modules/sdk-core")).unwrap();
    std::os::unix::fs::symlink(
        fixture._temporary.path(),
        site.join(".git/modules/sdk-core"),
    )
    .unwrap();
    assert!(fixture.fingerprint(&moved, 3).is_err());
    fs::remove_file(site.join(".git/modules/sdk-core")).unwrap();
    let escaping = b"gitdir: ../../../../../../../../unrelated/.git\n";
    fs::write(site.join(relative), escaping).unwrap();
    fs::write(&record, wheel_record(relative, escaping)).unwrap();
    assert!(fixture.fingerprint(&moved, 3).is_err());
}

#[test]
fn v3_hashes_empty_uv_cache_git_sentinel_without_treating_it_as_a_repository() {
    let fixture = Fixture::new();
    let cache = fixture.root.join(".cache/uv/sdists-v9");
    fs::create_dir_all(&cache).unwrap();
    fs::write(
        cache.parent().unwrap().join("CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(cache.join(".git"), b"").unwrap();
    fs::write(cache.join("package"), b"valuable ignored cache\n").unwrap();
    let before = fixture.fingerprint(&fixture.root, 3).unwrap();
    fs::write(cache.join("package"), b"changed ignored cache\n").unwrap();
    assert_ne!(before, fixture.fingerprint(&fixture.root, 3).unwrap());
    assert!(
        fixture
            .fingerprint(&fixture.root, 2)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::write(cache.join(".git"), b"gitdir: /unrelated/repository\n").unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 3)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
}

#[test]
fn v3_linked_fingerprint_does_not_pin_unrelated_shared_git_activity() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    let before = fixture.fingerprint(&linked, 3).unwrap();
    let legacy = fixture.fingerprint(&linked, 2).unwrap();
    fixture.git(
        &fixture.root,
        &["commit", "--allow-empty", "-qm", "unrelated main commit"],
    );
    fixture.git(
        &fixture.root,
        &["update-ref", "refs/heads/unrelated", "HEAD"],
    );
    fs::write(
        fixture.root.join(".git/hooks/fixture-hook"),
        b"unrelated hook\n",
    )
    .unwrap();
    assert_eq!(before, fixture.fingerprint(&linked, 3).unwrap());
    assert_ne!(legacy, fixture.fingerprint(&linked, 2).unwrap());
}

#[test]
fn v3_linked_fingerprint_pins_resolved_head_and_private_index() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    let original_head = fixture.git(&linked, &["rev-parse", "HEAD"]);
    let before = fixture.fingerprint(&linked, 3).unwrap();
    fixture.git(
        &fixture.root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "different commit, same tree",
        ],
    );
    fixture.git(&fixture.root, &["update-ref", "refs/heads/linked", "HEAD"]);
    assert_ne!(
        before,
        fixture.fingerprint(&linked, 3).unwrap(),
        "a shared ref for this checkout's HEAD is part of its proof"
    );
    fixture.git(
        &fixture.root,
        &["update-ref", "refs/heads/linked", &original_head],
    );
    assert_eq!(before, fixture.fingerprint(&linked, 3).unwrap());
    fixture.git(&linked, &["update-index", "--assume-unchanged", "tracked"]);
    assert_ne!(
        before,
        fixture.fingerprint(&linked, 3).unwrap(),
        "the selected checkout's private index is part of its proof"
    );
}

#[test]
fn v3_linked_fingerprint_survives_only_the_exact_git_pointer_repairs() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    let before = fixture.fingerprint(&linked, 3).unwrap();
    let moved = linked.with_file_name("moved");
    fixture.git(
        &fixture.root,
        &[
            "worktree",
            "move",
            linked.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    assert_eq!(before, fixture.fingerprint(&moved, 3).unwrap());
    let private = fixture
        .root
        .join(".git")
        .join(&fixture.native(&moved).git_relative);
    fs::write(
        private.join("ORIG_HEAD"),
        b"private state must be retained\n",
    )
    .unwrap();
    assert_ne!(before, fixture.fingerprint(&moved, 3).unwrap());
    fs::write(
        private.join("gitdir"),
        fixture.root.join(".git").as_os_str().as_bytes(),
    )
    .unwrap();
    assert!(
        fixture.fingerprint(&moved, 3).is_err(),
        "normalization must not admit an unrelated backpointer"
    );
}

#[test]
fn v3_supports_detached_and_proven_unborn_linked_heads() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    let branch = fixture.fingerprint(&linked, 3).unwrap();
    fixture.git(&linked, &["checkout", "--detach", "-q"]);
    assert_ne!(branch, fixture.fingerprint(&linked, 3).unwrap());
    fixture.git(&linked, &["switch", "--orphan", "unborn", "-q"]);
    let unborn = fixture.fingerprint(&linked, 3).unwrap();
    fs::write(linked.join("first"), b"first commit\n").unwrap();
    fixture.git(&linked, &["add", "first"]);
    fixture.git(&linked, &["commit", "-qm", "first orphan commit"]);
    assert_ne!(unborn, fixture.fingerprint(&linked, 3).unwrap());
}

#[test]
fn v3_requires_a_nonroot_head_observer_and_rejects_unknown_versions() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    let error = relocation_fingerprint(&linked, &fixture.root, &fixture.native(&linked), 3, (0, 0))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(
        fixture
            .fingerprint(&linked, 4)
            .unwrap_err()
            .message
            .contains("version is unsupported")
    );
}

#[test]
fn v3_pins_the_whole_target_tree_and_full_root_git_state() {
    let fixture = Fixture::new();
    let linked = fixture.linked();
    fs::write(linked.join("tracked"), b"dirty work\n").unwrap();
    fs::write(linked.join("untracked"), b"untracked work\n").unwrap();
    fs::write(linked.join(".gitignore"), b"ignored\n").unwrap();
    fs::write(linked.join("ignored"), b"ignored work\n").unwrap();
    for name in ["tracked", "untracked", "ignored"] {
        let before = fixture.fingerprint(&linked, 3).unwrap();
        fs::write(linked.join(name), b"changed data\n").unwrap();
        assert_ne!(
            before,
            fixture.fingerprint(&linked, 3).unwrap(),
            "{name} contents must be hashed"
        );
    }
    let before = fixture.fingerprint(&fixture.root, 3).unwrap();
    fs::write(
        fixture.root.join(".git/hooks/fixture-hook"),
        b"a full-root move retains shared hooks\n",
    )
    .unwrap();
    assert_ne!(before, fixture.fingerprint(&fixture.root, 3).unwrap());
}

#[test]
fn v3_does_not_skip_nested_repositories_or_observed_special_files() {
    use std::os::unix::net::UnixListener;
    let fixture = Fixture::new();
    fs::write(
        fixture.root.join(".devcoordinator"),
        b"ordinary source file\n",
    )
    .unwrap();
    for version in [3, 5] {
        fixture.fingerprint(&fixture.root, version).unwrap();
    }
    assert!(
        super::terminal_ipc::prepare(&fixture.root)
            .unwrap()
            .is_none()
    );
    fs::remove_file(fixture.root.join(".devcoordinator")).unwrap();
    let nested = fixture.root.join("nested");
    fs::create_dir(&nested).unwrap();
    for text in [
        b"gitdir: /unrelated/repository\n".as_slice(),
        b"unknown nonempty marker\n",
    ] {
        fs::write(nested.join(".git"), text).unwrap();
        assert!(
            fixture
                .fingerprint(&fixture.root, 3)
                .unwrap_err()
                .message
                .contains("nested Git")
        );
    }
    fs::remove_file(nested.join(".git")).unwrap();
    fs::create_dir(nested.join(".git")).unwrap();
    fs::write(nested.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 3)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::remove_file(nested.join(".git/HEAD")).unwrap();
    fs::remove_dir(nested.join(".git")).unwrap();
    std::os::unix::fs::symlink(fixture.root.join(".git"), nested.join(".git")).unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 3)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::remove_file(nested.join(".git")).unwrap();
    let scratch = fixture.root.join(".devcoordinator/test/current/scratch");
    fs::create_dir_all(&scratch).unwrap();
    let socket = scratch.join("dotnet-diagnostic-123-456-socket");
    let listener = UnixListener::bind(&socket).unwrap();
    for version in [3, 5] {
        assert!(
            fixture
                .fingerprint(&fixture.root, version)
                .unwrap_err()
                .message
                .contains("special file")
        );
    }
    drop(listener);
    fs::remove_file(socket).unwrap();
    let pipe = std::ffi::CString::new(
        scratch
            .join("clr-debug-pipe-123-456-in")
            .as_os_str()
            .as_bytes(),
    )
    .unwrap();
    // SAFETY: the fixture path is NUL-free and mkfifo only creates this exact
    // disposable entry. The descriptor walker must refuse it without opening.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    for version in [3, 5] {
        assert!(
            fixture
                .fingerprint(&fixture.root, version)
                .unwrap_err()
                .message
                .contains("special file")
        );
    }
    fs::remove_file(scratch.join("clr-debug-pipe-123-456-in")).unwrap();
    fs::remove_dir(&scratch).unwrap();
    fs::create_dir(fixture.root.join("ordinary-scratch")).unwrap();
    std::os::unix::fs::symlink("../../../ordinary-scratch", &scratch).unwrap();
    for version in [3, 5] {
        fixture.fingerprint(&fixture.root, version).unwrap();
    }
    assert!(
        super::terminal_ipc::prepare(&fixture.root)
            .unwrap()
            .is_none()
    );
}

#[test]
fn v3_preserves_directory_only_nested_git_skeletons_and_refuses_content() {
    let fixture = Fixture::new();
    let skeleton = fixture.root.join("hardware/crpa0_antenna/.history/.git");
    for directory in [
        "branches",
        "hooks",
        "info",
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
        "logs/refs/heads",
    ] {
        fs::create_dir_all(skeleton.join(directory)).unwrap();
    }
    fs::create_dir_all(fixture.root.join("empty-parent/.git")).unwrap();
    let before = fixture.fingerprint(&fixture.root, 3).unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 2)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::create_dir(skeleton.join("additional-directory")).unwrap();
    assert_ne!(
        before,
        fixture.fingerprint(&fixture.root, 3).unwrap(),
        "directory-only skeleton entries remain part of the exact proof"
    );
    fs::write(skeleton.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 3)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::remove_file(skeleton.join("HEAD")).unwrap();
    std::os::unix::fs::symlink("../objects", skeleton.join("linked")).unwrap();
    assert!(
        fixture
            .fingerprint(&fixture.root, 3)
            .unwrap_err()
            .message
            .contains("nested Git")
    );
    fs::remove_file(skeleton.join("linked")).unwrap();
    let moved = fixture.root.with_file_name("preserved-root");
    let proof = fixture.fingerprint(&fixture.root, 3).unwrap();
    fs::rename(&fixture.root, &moved).unwrap();
    let native = NativeIdentity {
        repository_root: String::new(),
        common: String::new(),
        worktree_root: String::new(),
        git: String::new(),
        git_relative: String::new(),
    };
    assert_eq!(
        proof,
        relocation_fingerprint(&moved, &moved, &native, 3, fixture.owner).unwrap()
    );
}

#[test]
fn v3_pins_replaced_entries_and_legacy_root_metadata_semantics_stay_distinct() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let v1 = fixture.fingerprint(&fixture.root, 1).unwrap();
    let v2 = fixture.fingerprint(&fixture.root, 2).unwrap();
    let before = fixture.fingerprint(&fixture.root, 3).unwrap();
    let metadata = fs::metadata(&fixture.root).unwrap();
    fs::set_permissions(
        &fixture.root,
        fs::Permissions::from_mode(metadata.mode() ^ 0o010),
    )
    .unwrap();
    assert_eq!(v1, fixture.fingerprint(&fixture.root, 1).unwrap());
    assert_ne!(v2, fixture.fingerprint(&fixture.root, 2).unwrap());
    assert_ne!(before, fixture.fingerprint(&fixture.root, 3).unwrap());
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(metadata.mode())).unwrap();
    fs::rename(
        fixture.root.join("tracked"),
        fixture.root.join("retained-original"),
    )
    .unwrap();
    fs::write(fixture.root.join("tracked"), b"committed\n").unwrap();
    fs::remove_file(fixture.root.join("retained-original")).unwrap();
    assert_ne!(
        before,
        fixture.fingerprint(&fixture.root, 3).unwrap(),
        "same contents do not hide a replaced inode"
    );
}

#[test]
#[ignore = "streams a 4.5-GiB sparse checkout; invoke explicitly with CARGO_TARGET_DIR on bulk storage"]
fn v3_streams_a_real_multigib_checkout_past_the_legacy_review_limits() {
    use std::io::{Seek, SeekFrom, Write};
    let build = std::env::var_os("CARGO_TARGET_DIR")
        .expect("place the large fixture on the declared bulk build root");
    let temporary = tempfile::Builder::new()
        .prefix("relocation-large-")
        .tempdir_in(build)
        .unwrap();
    let mut fixture = Fixture::in_temporary(temporary);
    let cache = fixture.root.join("ignored-cache");
    fs::create_dir(&cache).unwrap();
    let mut file = fs::File::create(cache.join("large-content")).unwrap();
    let length = 4 * 1024 * 1024 * 1024_u64 + 512 * 1024 * 1024;
    file.set_len(length).unwrap();
    let tail = b"tail content beyond the old limit";
    file.seek(SeekFrom::Start(length - tail.len() as u64))
        .unwrap();
    file.write_all(tail).unwrap();
    drop(file);
    let legacy = fixture.fingerprint(&fixture.root, 2).unwrap_err();
    assert!(legacy.message.contains("two-GiB") || legacy.message.contains("deadline"));
    let before = fixture.fingerprint(&fixture.root, 3).unwrap();
    let moved = fixture.root.with_file_name("moved");
    fs::rename(&fixture.root, &moved).unwrap();
    fixture.root = moved;
    assert_eq!(
        before,
        fixture.fingerprint(&fixture.root, 3).unwrap(),
        "all content survives the same-filesystem rename"
    );
}
