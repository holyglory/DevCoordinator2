use super::*;
use devcoordinator2_api::params::{RemoveDeployment, SupersededDeployment};

#[test]
fn guarded_process_retirement_preserves_active_rollback_and_unrelated_owners() {
    let mut world = World::new();
    let mut caller = World::caller();
    caller.uid = rustix::process::getuid().as_raw();
    caller.gid = rustix::process::getgid().as_raw();
    assert_ne!(caller.uid, 0);
    let systemd = Arc::new(MutationSystemd::new());
    world.deployments.systemd = systemd.clone();
    let repository = &world.worktree;
    std::fs::remove_file(repository.join(".git")).unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("/usr/bin/git")
                .current_dir(repository)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", "/nonexistent")
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    std::fs::write(
        repository.join(".devcoordinator.toml"),
        r#"schema=2
[deployment.web]
source="worktree"
components=["owner"]
[deployment.web.component.owner]
type="process"
command=["serve"]
[deployment.next]
source="worktree"
components=["owner"]
[deployment.next.component.owner]
type="process"
command=["serve"]
"#,
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "fixture"]);
    let next = world._temporary.path().join("next");
    git(&[
        "worktree",
        "add",
        "--quiet",
        "--detach",
        next.to_str().unwrap(),
    ]);
    let service = &world.deployments;
    let old = service
        .apply(repository.to_str(), Some("web"), None, &caller)
        .unwrap();
    let current = service
        .apply(next.to_str(), Some("next"), None, &caller)
        .unwrap();
    let request = RemoveDeployment {
        deployment_id: Some(old.deployment_id.clone()),
        retire_superseded: Some(SupersededDeployment {
            expected_generation: 1,
            successor_deployment_id: current.deployment_id.clone(),
            successor_generation: 1,
        }),
        ..Default::default()
    };
    let retire = || service.remove_request(&request, &caller);
    assert_eq!(retire().unwrap_err().code, ErrorCode::ConfigurationConflict);
    let units = |id: &str| {
        service.store.components(id).unwrap()[0]
            .binding_identity
            .clone()
            .unwrap()
    };
    let old_unit = units(&old.deployment_id);
    let serving = units(&current.deployment_id);
    systemd
        .states
        .lock()
        .unwrap()
        .insert(old_unit.clone(), "failed".into());
    let partial = service
        .status(None, None, Some(&old.deployment_id), &caller)
        .unwrap();
    assert_eq!(partial.state, "degraded");
    assert_eq!(retire().unwrap_err().code, ErrorCode::ConfigurationConflict);
    assert!(service.store.get(&old.deployment_id).unwrap().is_some());
    let listed = service
        .list(DeploymentListParams::default(), &caller)
        .unwrap();
    let row = listed
        .deployments
        .iter()
        .find(|r| r.deployment_id == old.deployment_id)
        .unwrap();
    assert_eq!(row.state, "running");
    assert_eq!(
        row.state_basis,
        devcoordinator2_api::results::DeploymentStateBasis::Recorded
    );
    service
        .control("stop", None, None, Some(&old.deployment_id), None, &caller)
        .unwrap();
    let actions = systemd.actions.lock().unwrap().clone();
    let hold = service.acquire_busy(&current.deployment_id).unwrap();
    assert_eq!(retire().unwrap_err().code, ErrorCode::Busy);
    drop(hold);
    systemd
        .states
        .lock()
        .unwrap()
        .insert(serving.clone(), "failed".into());
    assert_eq!(retire().unwrap_err().code, ErrorCode::ConfigurationConflict);
    systemd
        .states
        .lock()
        .unwrap()
        .insert(serving.clone(), "running".into());
    service
        .store
        .set_deployment_runtime(&old.deployment_id, "stopped", Some(1), Some(2))
        .unwrap();
    assert_eq!(retire().unwrap_err().code, ErrorCode::ConfigurationConflict);
    service
        .store
        .set_deployment_runtime(&old.deployment_id, "stopped", Some(1), None)
        .unwrap();
    // A changed file or owner discovered at the last transaction boundary
    // rolls back both private receipts without releasing any deployment row.
    let before = service.store.get(&old.deployment_id).unwrap().unwrap();
    let kept = crate::deployment_state::retained::RetainedFile {
        checkout: repository.clone(),
        relative: "var/private/data".into(),
        review_sha256: "e".repeat(64),
    };
    let failed = service
        .store
        .delete_superseded(
            &before,
            request.retire_superseded.as_ref().unwrap(),
            caller.uid,
            Some(&kept),
            |c| {
                let held = crate::deployment_state::retained::paths(c)?;
                assert!(held.contains(&kept.checkout.join(&kept.relative)));
                Err(ProtocolError::new(
                    ErrorCode::ConfigurationConflict,
                    "fixture changed before commit",
                )
                .into())
            },
        )
        .unwrap_err();
    assert_eq!(failed.message, "fixture changed before commit");
    assert_eq!(service.store.get(&old.deployment_id).unwrap(), Some(before));
    assert!(
        service
            .store
            .retirement_receipt(&old.deployment_id)
            .unwrap()
            .is_none()
    );
    assert!(
        service
            .database
            .read(|c| crate::deployment_state::retained::paths(c))
            .unwrap()
            .is_empty()
    );
    let removed = retire().unwrap();
    assert!(removed.removed && !removed.data_deleted);
    assert!(!retire().unwrap().removed);
    assert_eq!(*systemd.actions.lock().unwrap(), actions);
    assert!(service.store.get(&old.deployment_id).unwrap().is_none());
    assert!(service.store.get(&current.deployment_id).unwrap().is_some());
    assert_eq!(systemd.states.lock().unwrap()[&serving], "running");
    assert!(repository.join(".git").exists() && next.join(".git").exists());
    // Reapplication at the same deterministic ID and generation is a new
    // owner. A delayed replay must never retire that incarnation.
    let replacement = service
        .apply(repository.to_str(), Some("web"), None, &caller)
        .unwrap();
    assert_eq!(replacement.deployment_id, old.deployment_id);
    assert_eq!(retire().unwrap_err().code, ErrorCode::ConfigurationConflict);
    assert_eq!(systemd.states.lock().unwrap()[&old_unit], "running");
}
