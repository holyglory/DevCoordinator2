//! An independent private copy keeps an ignored set recoverable after retirement.
//! Use the normal registered working copy, project review, removal and receipt.
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

const COPY: &str = "11112222333344445555666677778888";
const EVIDENCE: &str = ".devcoordinator/agent-validation/independent/run.tap";
const SIDECARS: &[(&str, &[u8])] = &[
    ("compiler.identity", b"compiler build 31\n"),
    ("checks.trace", b"\x00\x01\x02"),
    ("observer.cjs", b"module.exports = {};\n"),
    ("scenario.yml", b"steps: []\n"),
    ("report.v47", b"tool-specific output\n"),
    ("summary", b"all tests passed\n"),
    // Outside the executor's log store these names are ordinary reports.
    ("active.lock", b""),
    ("stdout.lines", b"1\n"),
    ("stderr.log", b"diagnostic\n"),
];
const LINK: &str = "tool/bin/ignored.bin";
const BINARY: &str = "tool/library/ignored.bin";

fn prepare() -> (CheckoutFixture, PathBuf) {
    let f = CheckoutFixture::new();
    let copy = checkout_build_root(&f)
        .join("artifacts")
        .join(format!("checkout-recovery-{COPY}"));
    for root in [&f.checkout, &copy] {
        for child in [EVIDENCE, LINK, BINARY] {
            fs::create_dir_all(root.join(child).parent().unwrap()).unwrap();
        }
        fs::write(root.join(EVIDENCE), b"ok 1 - saved proof\n").unwrap();
        for &(name, bytes) in SIDECARS {
            fs::write(root.join(EVIDENCE).with_file_name(name), bytes).unwrap();
        }
        fs::write(root.join(BINARY), b"\x00fixture\n").unwrap();
        fs::set_permissions(root.join(BINARY), fs::Permissions::from_mode(0o750)).unwrap();
        symlink("../library/ignored.bin", root.join(LINK)).unwrap();
    }
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    own_fixture_tree(f.fixture._temporary.path());
    (f, copy)
}

fn request() -> removal::Plan {
    serde_json::from_value(serde_json::json!({
        "project_id":"product", "expected_project_revision":1,
        "idempotency_key":format!("recover-ignored-{}", REVIEW_KEY.fetch_add(1, Ordering::Relaxed)),
        "targets":[{"worktree_id":"feature-checkout","expected_revision":1,"retained_ignored_copy":COPY}]
    })).expect("the local review accepts an exact private copy identifier")
}

fn preserved(f: &CheckoutFixture) -> removal::RemovalPlan {
    let status = f.review(request(), &caller());
    let plan = status
        .plan
        .unwrap_or_else(|| panic!("review failed {:?}", status.job));
    let target = &plan.targets[0];
    assert!(target.blockers.is_empty(), "{:?}", target.blockers);
    assert!(
        target.possible_data_loss.is_empty(),
        "{:?}",
        target.possible_data_loss
    );
    let files = 3 + SIDECARS.len() as u64;
    assert_eq!(target.ignored_files, files);
    let public = serde_json::to_value(target).unwrap();
    assert_eq!(public["retained_ignored"]["files"], files);
    assert_eq!(public["retained_ignored"]["copy_id"], COPY);
    assert!(!public.to_string().contains("saved proof"));
    assert!(!public.to_string().contains("compiler.identity"));
    assert!(!public.to_string().contains("compiler build 31"));
    plan
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_files_survive_review_and_verified_checkout_removal() {
    let (f, copy) = prepare();
    assert!(crate::storage::fs::protected_metadata_name(
        copy.file_name().unwrap()
    ));
    assert!(
        crate::storage::native::validate_configured_root(
            &copy,
            storage_api::Kind::BuildOutput,
            &f.fixture.config,
            &f.fixture.database
        )
        .is_err()
    );
    assert!(
        crate::storage::fs::measure(copy.parent().unwrap())
            .unwrap()
            .protected_metadata
    );
    let ordinary = f.plan();
    let target = &ordinary.targets[0];
    assert!(
        target
            .possible_data_loss
            .iter()
            .any(|v| v == "ignored_files")
    );
    assert!(
        target
            .blockers
            .iter()
            .any(|v| v == "protected_source_or_credentials")
    );
    let plan = preserved(&f);
    let result = f.execute(f.start(&plan, None));
    assert!(
        result.targets[0].fully_removed && result.targets[0].receipt_id.is_some(),
        "{:?}",
        result.job
    );
    assert!(!f.checkout.exists());
    assert_eq!(
        fs::read(copy.join(EVIDENCE)).unwrap(),
        b"ok 1 - saved proof\n"
    );
    for &(name, bytes) in SIDECARS {
        assert_eq!(
            fs::read(copy.join(EVIDENCE).with_file_name(name)).unwrap(),
            bytes
        );
    }
    assert_eq!(fs::read(copy.join(LINK)).unwrap(), b"\x00fixture\n");
    assert_eq!(
        fs::metadata(copy.join(BINARY))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o750
    );
    assert!(f.fixture.repository.join("source.txt").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_changed_copy_never_authorizes_loss_or_regeneration() {
    let (f, copy) = prepare();
    let plan = preserved(&f);
    let trace = Path::new(EVIDENCE).with_file_name("checks.trace");
    fs::write(copy.join(&trace), b"\x00\x01\x03").unwrap();
    let result = f.execute(f.start(&plan, None));
    assert!(!result.targets[0].fully_removed && result.targets[0].receipt_id.is_none());
    assert!(result.job.refreshed_plan_ids.is_empty());
    assert_eq!(
        result.job.receipts[0].code.as_deref(),
        Some("checkout_retained_copy_changed")
    );
    safe_recovery_tests::check_status_advice(
        &f,
        &result.job,
        "checkout_retained_copy_changed",
        "project.checkout.get",
    );
    assert_eq!(fs::read(f.checkout.join(&trace)).unwrap(), b"\x00\x01\x02");
    assert_eq!(fs::read(copy.join(&trace)).unwrap(), b"\x00\x01\x03");
    assert_unverified(&f);
}

fn assert_unverified(f: &CheckoutFixture) {
    let review = f.review(request(), &caller());
    let target = &review.plan.as_ref().unwrap().targets[0];
    assert!(target.retained_ignored.is_none());
    assert!(
        target
            .blockers
            .iter()
            .any(|v| v == "checkout_retained_copy_unverified"),
        "{:?}",
        target.blockers
    );
    assert!(
        target
            .possible_data_loss
            .iter()
            .any(|v| v == "ignored_files")
    );
    assert!(f.checkout.join("source.txt").is_file());
    let public = serde_json::to_string(&review).unwrap();
    assert!(!public.contains("compiler.identity"));
    assert!(!public.contains("compiler build 31"));
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_rejects_untrusted_access_links_and_protected_names() {
    let (f, copy) = prepare();
    assert!(
        f.service
            .checkout_remove_plan(request(), &administrator())
            .is_err()
    );
    let mut invalid = request();
    let mut json = serde_json::to_value(&invalid).unwrap();
    json["targets"][0]["retained_ignored_copy"] = "../elsewhere".into();
    invalid = serde_json::from_value(json).unwrap();
    assert!(f.service.checkout_remove_plan(invalid, &caller()).is_err());
    let refuse = || assert_unverified(&f);
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
    refuse();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(copy.join("unexpected"), b"keep separately").unwrap();
    refuse();
    fs::remove_file(copy.join("unexpected")).unwrap();
    fs::set_permissions(copy.join(BINARY), fs::Permissions::from_mode(0o700)).unwrap();
    refuse();
    fs::set_permissions(copy.join(BINARY), fs::Permissions::from_mode(0o750)).unwrap();
    fs::rename(copy.join("tool"), copy.join("original")).unwrap();
    symlink(f.checkout.join("tool"), copy.join("tool")).unwrap();
    refuse();
    fs::remove_file(copy.join("tool")).unwrap();
    fs::rename(copy.join("original"), copy.join("tool")).unwrap();
    fs::remove_file(copy.join(BINARY)).unwrap();
    fs::hard_link(f.checkout.join(BINARY), copy.join(BINARY)).unwrap();
    refuse();
    fs::remove_file(copy.join(BINARY)).unwrap();
    fs::copy(f.checkout.join(BINARY), copy.join(BINARY)).unwrap();
    // The test runs as root. The replacement's ownership alone holds the pair.
    refuse();
    own_fixture_tree(f.fixture._temporary.path());
    preserved(&f);
    let new_file = f.checkout.join(EVIDENCE).with_file_name("new.trace");
    fs::write(&new_file, b"later").unwrap();
    own_fixture_tree(&new_file);
    refuse();
    fs::remove_file(new_file).unwrap();
    fs::remove_file(copy.join(EVIDENCE)).unwrap();
    refuse();
    fs::copy(f.checkout.join(EVIDENCE), copy.join(EVIDENCE)).unwrap();
    own_fixture_tree(f.fixture._temporary.path());
    // The following tests need a complete, otherwise valid pair.
    preserved(&f);
    for root in [&copy, &f.checkout] {
        fs::remove_file(root.join(LINK)).unwrap();
        symlink("../../../unrelated", root.join(LINK)).unwrap();
    }
    own_fixture_tree(f.fixture._temporary.path());
    refuse();
    for root in [&copy, &f.checkout] {
        fs::remove_file(root.join(LINK)).unwrap();
        symlink("../library/ignored.bin", root.join(LINK)).unwrap();
        fs::write(root.join(".env"), b"disposable fixture").unwrap();
    }
    own_fixture_tree(f.fixture._temporary.path());
    refuse();
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_validation_reports_cannot_exempt_protected_inputs() {
    let (f, copy) = prepare();
    let report = Path::new(EVIDENCE).with_file_name("observer.cjs");
    let roots = [&copy, &f.checkout];
    for root in roots {
        fs::set_permissions(root.join(&report), fs::Permissions::from_mode(0o750)).unwrap();
    }
    assert_unverified(&f);
    for root in roots {
        fs::set_permissions(root.join(&report), fs::Permissions::from_mode(0o640)).unwrap();
        symlink("observer.cjs", root.join(&report).with_file_name("alias")).unwrap();
    }
    own_fixture_tree(f.fixture._temporary.path());
    assert_unverified(&f);
    for root in roots {
        fs::remove_file(root.join(&report).with_file_name("alias")).unwrap();
    }
    preserved(&f);
    // Both trees still match. Only the name or location has changed.
    let inside = |name: &str| report.with_file_name(name);
    for path in [
        inside(".env.local"),
        inside("AUTH.JSON"),
        inside("client.Key"),
        inside("server.pem"),
        inside("private"),
        inside("id_ed25519"),
        inside("messages"),
        inside("chat-history"),
        inside(".devcoordinator"),
        inside("invalid\nname"),
        PathBuf::from(".devcoordinator/agent-validation/no-run.trace"),
    ] {
        for root in roots {
            fs::rename(root.join(&report), root.join(&path)).unwrap();
        }
        assert_unverified(&f);
        for root in roots {
            fs::rename(root.join(&path), root.join(&report)).unwrap();
        }
    }
    preserved(&f);
    for root in roots {
        let run = root.join(".devcoordinator/test/logs/runs/isolated");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join("active.lock"), b"").unwrap();
        fs::write(run.join("run.json"), b"{}").unwrap();
    }
    own_fixture_tree(f.fixture._temporary.path());
    assert_unverified(&f);
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_does_not_transfer_executor_log_custody() {
    // Even a partial log tree or an unlocked lease file stays protected.
    for file in [
        "checks/compile/check/stderr.log",
        "checks/compile/check/stdout.lines",
        "checks/compile/check/stderr.lines",
        "active.lock",
    ] {
        let (f, copy) = prepare();
        let run = Path::new(EVIDENCE)
            .parent()
            .unwrap()
            .join("logs/runs/isolated");
        for root in [&copy, &f.checkout] {
            let path = root.join(&run).join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        }
        own_fixture_tree(f.fixture._temporary.path());
        assert_unverified(&f);
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_proof_does_not_override_active_use_or_nested_git() {
    let (f, copy) = prepare();
    let plan = preserved(&f);
    let artifact = f.storage.stored_plan(&plan.plan_id).unwrap().records[0]
        .artifact
        .artifact_id
        .clone();
    f.storage
        .lease(
            storage_api::LeaseSet {
                lease_id: None,
                artifact_ids: vec![artifact],
                duration_seconds: 600,
            },
            &caller(),
        )
        .unwrap();
    f.assert_rejected(f.start(&plan, None));
    let held = f.review(request(), &caller()).plan.unwrap();
    assert!(
        held.targets[0]
            .active_uses
            .iter()
            .any(|v| v == "active_lease")
    );
    assert!(f.checkout.join(EVIDENCE).is_file() && copy.join(EVIDENCE).is_file());

    let (nested, _) = prepare();
    preserved(&nested);
    let path = nested.checkout.join("nested");
    fs::create_dir(&path).unwrap();
    git(&path, &["init", "-q"]);
    // The protected .git entry stops the source walk before it descends.
    assert_unverified(&nested);
    assert!(path.join(".git").is_dir());
}
