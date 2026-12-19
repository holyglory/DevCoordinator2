//! Verify the real CLI against a separate implementation of the documented encoding.
#![cfg(target_os = "linux")]

use devcoordinator2_tooling::skill_validation::SKILL_NAMES;
use std::{os::unix::fs::symlink, path::Path, process::Command};

#[test]
fn all_canonical_links_match_an_independent_tree_digest() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let runtime = tempfile::tempdir().unwrap();
    for skill in SKILL_NAMES {
        symlink(repo.join("skills").join(skill), runtime.path().join(skill)).unwrap();
    }
    let result = Command::new("node")
        .arg("rust/tooling/tests/skill_links.mjs")
        .arg(env!("CARGO_BIN_EXE_devcoordinator2-tooling"))
        .arg(runtime.path())
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "link verification failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
