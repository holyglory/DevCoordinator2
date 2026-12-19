//! Exercise the real Cargo wrapper without accessing a server or running Cargo.
use devcoordinator2_api::{
    ErrorCode, ProtocolError, ResponseEnvelope,
    recovery::{Action, Guidance, RecoveryOption},
};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn refused_begin_exposes_only_verified_storage_guidance_before_cargo() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("builds")).unwrap();
    for (name, body) in [
        ("cargo", "touch cargo-started"),
        (
            "devcoordinator2",
            "cat >/dev/null\necho sensitive >&2\ncat response\nexit 1",
        ),
    ] {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let job = "sj0123456789abcdef01234567";
    let reason = "artifact_revalidation_in_progress";
    for (message, target, operation, expected_job) in [
        (reason, job, "storage.job.status", Some(job)),
        (reason, "sensitive", "storage.job.status", None),
        ("sensitive", job, "sensitive", None),
    ] {
        let mut recovery = Guidance::transient(message, "running");
        recovery.retryable = true;
        recovery.options.push(RecoveryOption {
            id: "inspect-storage-claim".into(),
            action: Action::Wait,
            operation: Some(operation.into()),
            target: Some(target.into()),
            effect: "sensitive".into(),
            cost: None,
            risk: None,
            prerequisites: vec!["sensitive".into()],
            independent_work_safe: true,
            user_action_required: false,
        });
        let envelope = ResponseEnvelope::failure(
            "sensitive",
            ProtocolError::new(ErrorCode::Busy, message)
                .with_detail("sensitive")
                .with_recovery(recovery),
        );
        fs::write(
            root.join("response"),
            serde_json::to_vec(&envelope).unwrap(),
        )
        .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_devcoordinator2-tooling"))
            .current_dir(&root)
            .env_clear()
            .env(
                "PATH",
                std::env::join_paths([root.as_path(), std::path::Path::new("/usr/bin")]).unwrap(),
            )
            .args(["cargo", "--repository-id", "fixture", "--target-dir"])
            .arg(root.join("builds/example"))
            .args(["--", "check"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty() && !root.join("cargo-started").exists());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("sensitive"));
        let response: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
        let error = &response["error"];
        assert_eq!(error["action"], "begin");
        assert_eq!(error["code"], "busy");
        assert_eq!(
            error["reason"].as_str(),
            (message == reason).then_some(reason)
        );
        assert_eq!(error["retryable"], true);
        assert_eq!(error["waitable"], true);
        assert_eq!(error["job_id"].as_str(), expected_job);
        assert_eq!(
            error["operation"].as_str(),
            expected_job.map(|_| "storage.job.status")
        );
    }
}
