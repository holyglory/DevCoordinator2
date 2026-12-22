//! An independent private copy keeps an ignored set recoverable after retirement.
//! Use the normal registered working copy, project review, removal and receipt.
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

const COPY: &str = "11112222333344445555666677778888";
const EVIDENCE: &str = ".devcoordinator/agent-validation/independent/run.tap";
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
    assert_eq!(target.ignored_files, 3);
    let public = serde_json::to_value(target).unwrap();
    assert_eq!(public["retained_ignored"]["files"], 3);
    assert_eq!(public["retained_ignored"]["copy_id"], COPY);
    assert!(!public.to_string().contains("saved proof"));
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
    fs::write(copy.join(EVIDENCE), b"ok 2 - saved proof\n").unwrap();
    f.assert_rejected(f.start(&plan, None));
    assert_eq!(
        fs::read(f.checkout.join(EVIDENCE)).unwrap(),
        b"ok 1 - saved proof\n"
    );
    assert_eq!(
        fs::read(copy.join(EVIDENCE)).unwrap(),
        b"ok 2 - saved proof\n"
    );
    let later = f.review(request(), &caller());
    assert!(
        later
            .plan
            .is_some_and(|p| !p.targets[0].blockers.is_empty())
    );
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
    let refuse = || {
        let review = f.review(request(), &caller());
        let target = &review.plan.as_ref().unwrap().targets[0];
        assert!(!target.blockers.is_empty());
        assert!(
            target
                .possible_data_loss
                .iter()
                .any(|v| v == "ignored_files")
        );
        assert!(f.checkout.join("source.txt").is_file());
    };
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
