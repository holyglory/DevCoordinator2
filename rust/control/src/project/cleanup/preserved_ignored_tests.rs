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
    ("reports/logs/build.log", b"finished\n"),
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
            let path = root.join(EVIDENCE).with_file_name(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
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

#[track_caller]
fn preserved(f: &CheckoutFixture) -> removal::RemovalPlan {
    let status = f.review(request(), &caller());
    let plan = status.expect_plan("retained ignored files");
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
    let before = preserved(&f).targets[0].retained_ignored.clone().unwrap();
    // Git's ignored-file list omits empty branches, including empty parents.
    let tools = f.checkout.join(EVIDENCE).with_file_name("tools");
    fs::create_dir(&tools).unwrap();
    own_fixture_tree(&tools);
    fs::set_permissions(&tools, fs::Permissions::from_mode(0o2770)).unwrap();
    assert!(
        Command::new("/usr/bin/setfacl")
            .args(["-m", "u:0:r-x,d:u:0:r-x"])
            .arg(&tools)
            .status()
            .unwrap()
            .success()
    );
    for path in ["pending", "tools/scratch/nested", "reports/logs/deferred"] {
        let relative = Path::new(EVIDENCE).with_file_name(path);
        fs::create_dir_all(f.checkout.join(&relative)).unwrap();
        assert!(!copy.join(relative).exists());
    }
    own_fixture_tree(&f.checkout);
    assert_eq!(
        fs::metadata(&tools).unwrap().permissions().mode() & 0o7777,
        0o2770
    );
    let attrs =
        crate::repository::relocation::copy_attributes(&fs::File::open(&tools).unwrap(), None)
            .unwrap();
    for key in ["system.posix_acl_access", "system.posix_acl_default"] {
        assert!(attrs.iter().any(|(name, _)| name == key.as_bytes()));
    }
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
    let after = plan.targets[0].retained_ignored.as_ref().unwrap();
    assert_eq!((after.files, after.bytes), (before.files, before.bytes));
    assert_ne!(after.fingerprint, before.fingerprint);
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

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn preserved_ignored_rechecks_empty_branches_at_the_final_guard() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for change in ["replacement", "file"] {
        let (f, copy) = prepare();
        let dir = f.checkout.join(EVIDENCE).with_file_name("tools/temp");
        fs::create_dir_all(&dir).unwrap();
        own_fixture_tree(&f.checkout);
        let plan = preserved(&f);
        let target = dir.clone();
        let old = f.fixture._temporary.path().join("old");
        CHECKOUT_MUTATION.set(Some((
            "feature-checkout",
            CheckoutStep::FinalCheck,
            Box::new(move || {
                if change == "replacement" {
                    fs::rename(&target, old).unwrap();
                    fs::create_dir(&target).unwrap();
                } else {
                    fs::write(target.join("late.trace"), b"keep").unwrap();
                }
                own_fixture_tree(&target);
            }),
        )));
        let result = f.execute(f.start(&plan, None));
        assert_mutation_reached(change, &result);
        assert!(!result.targets[0].fully_removed && result.targets[0].receipt_id.is_none());
        assert!(result.job.refreshed_plan_ids.is_empty());
        assert_eq!(
            result.job.receipts[0].code.as_deref(),
            Some("checkout_retained_copy_changed")
        );
        assert!(
            dir.is_dir() && f.checkout.join(EVIDENCE).is_file() && copy.join(EVIDENCE).is_file()
        );
        if change == "file" {
            assert_eq!(fs::read(dir.join("late.trace")).unwrap(), b"keep");
            assert_unverified(&f);
        }
    }
}

#[track_caller]
fn assert_unverified(f: &CheckoutFixture) {
    let review = f.review(request(), &caller());
    let public = serde_json::to_string(&review).unwrap();
    let target = &review.expect_plan("unverified copy").targets[0];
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
    let run = f.checkout.join(EVIDENCE).parent().unwrap().to_owned();
    for path in [
        run.with_file_name("other-run"),
        run.join("AUTH.JSON"),
        run.join("messages"),
        run.join("private"),
        run.join(".devcoordinator"),
        run.join("logs/runs/partial"),
        run.join("logs/runs"),
    ] {
        fs::create_dir_all(&path).unwrap();
        own_fixture_tree(&f.checkout);
        assert_unverified(&f);
        fs::remove_dir(&path).unwrap();
    }
    let empty = run.join("scratch");
    fs::create_dir(&empty).unwrap();
    // Let Git enumerate it so the independent ownership guard is exercised.
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o755)).unwrap();
    assert_unverified(&f);
    own_fixture_tree(&empty);
    preserved(&f);
    let extra = copy.join(EVIDENCE).with_file_name("scratch");
    fs::create_dir(&extra).unwrap();
    own_fixture_tree(&extra);
    assert_unverified(&f);
    fs::remove_dir(&extra).unwrap();
    symlink("scratch", run.join("alias")).unwrap();
    own_fixture_tree(&run);
    assert_unverified(&f);
    fs::remove_file(run.join("alias")).unwrap();
    rustix::fs::setxattr(
        &empty,
        "user.data",
        b"keep",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    assert_unverified(&f);
    fs::remove_dir(&empty).unwrap();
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
fn preserved_ignored_refuses_mounted_empty_branches() {
    const CASE: &str = "project::cleanup::tests::preserved_ignored_tests::preserved_ignored_refuses_mounted_empty_branches";
    let ns = fs::read_link("/proc/self/ns/mnt").unwrap();
    let Some(parent) = std::env::var_os("DC2_TEST_EMPTY_BRANCH_MOUNT") else {
        let run = Command::new("/usr/bin/unshare")
            .args(["--mount", "--propagation", "private"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", CASE, "--test-threads=1"])
            .env("DC2_TEST_EMPTY_BRANCH_MOUNT", ns)
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        assert!(String::from_utf8_lossy(&run.stdout).contains("1 passed; 0 failed"));
        return;
    };
    assert_ne!(ns, PathBuf::from(parent));
    assert_ne!(ns, fs::read_link("/proc/1/ns/mnt").unwrap());
    let (f, _) = prepare();
    let dir = f.checkout.join(EVIDENCE).with_file_name("tools/empty");
    fs::create_dir_all(&dir).unwrap();
    own_fixture_tree(&f.checkout);
    preserved(&f);
    assert!(
        Command::new("/usr/bin/mount")
            .arg("--bind")
            .arg(&dir)
            .arg(&dir)
            .status()
            .unwrap()
            .success()
    );
    assert_unverified(&f);
    assert!(
        Command::new("/usr/bin/umount")
            .arg(&dir)
            .status()
            .unwrap()
            .success()
    );
    preserved(&f);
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
    let held = f
        .review(request(), &caller())
        .expect_plan("active use or nested Git");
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

// Interrupt the real maintenance transaction after Git has finished. The
// previous progress must remain visible until the same job saves the step.
fn interrupt_review(f: &CheckoutFixture, phase: &str) {
    f.fixture
        .database
        .call(|c| {
            c.execute_batch(
                "CREATE TABLE unavailable_progress (previous TEXT, phase TEXT);
             CREATE FUNCTION fail_progress() RETURNS trigger LANGUAGE plpgsql AS $$
               BEGIN
                 IF EXISTS (SELECT 1 FROM unavailable_progress
                            WHERE previous=OLD.request_json #>> '{progress,phase}'
                              AND phase=NEW.request_json #>> '{progress,phase}') THEN
                   RAISE EXCEPTION 'fixture contention' USING ERRCODE='55P03';
                 END IF;
                 RETURN NEW;
               END $$;
             CREATE TRIGGER unavailable_progress BEFORE UPDATE OF request_json ON storage_jobs
               FOR EACH ROW EXECUTE FUNCTION fail_progress();",
            )?;
            c.execute(
                "INSERT INTO unavailable_progress VALUES ('git_recheck', $1)",
                [phase],
            )?;
            Ok(())
        })
        .unwrap();
}

fn release_write(f: &CheckoutFixture, next: Option<(&str, &str)>) {
    f.fixture
        .database
        .call(|c| {
            c.execute("DELETE FROM unavailable_progress", [])?;
            if let Some((previous, phase)) = next {
                c.execute(
                    "INSERT INTO unavailable_progress VALUES ($1, $2)",
                    [previous, phase],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
async fn late_review_retry_advances_each_checkout_and_owned_output_once() {
    use tokio::time::{Duration, sleep, timeout};

    let (f, copy) = prepare();
    let second = add_second_checkout(&f);
    let initial = preserved(&f);
    let template = f.storage.stored_plan(&initial.plan_id).unwrap().records[0].clone();
    let output = copy.parent().unwrap().join("owned");
    let owned = checkout_build_record(&f, &template, &output, "owned-build");
    bind_checkout_build(&f, &owned, "feature-checkout", "exclusive");
    let mut plan = request();
    plan.targets.push(removal::Target {
        worktree_id: "second-checkout".into(),
        retained_ignored_copy: None,
        expected_revision: 1,
    });
    let accepted = f
        .service
        .checkout_remove_plan(plan.clone(), &caller())
        .unwrap();
    let reference = removal::JobReference {
        project_id: accepted.project_id,
        job_id: accepted.job.job_id,
    };
    interrupt_review(&f, "preparing");
    let scheduler =
        Arc::new(crate::maintenance::Scheduler::new(f.fixture.database.clone(), 1, 4).unwrap());
    f.storage
        .set_maintenance_scheduler(Arc::downgrade(&scheduler));
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn({
        let service = f.storage.clone();
        async move { service.serve(shutdown).await }
    });
    let mut interrupted = None;
    let result = timeout(Duration::from_secs(60), async {
        loop {
            let status = f
                .service
                .checkout_remove_plan_status(reference.clone(), &caller())
                .unwrap();
            if status.job.completed_at_ms.is_some() {
                break status;
            }
            if interrupted.is_none()
                && status
                    .progress
                    .wait
                    .as_ref()
                    .is_some_and(|w| w.reason == "maintenance_retry")
            {
                assert!(status.plan.is_none());
                assert_eq!(status.progress.phase.as_deref(), Some("git_recheck"));
                assert_eq!(status.progress.targets_done, 0);
                assert!(status.progress.bytes_hashed > 0);
                interrupted = Some(status.progress);
                release_write(&f, None);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap();
    scheduler.shutdown_and_join();
    let status = result.unwrap();
    let prior = interrupted.expect("worker retried the late write");
    assert!(
        matches!(status.job.state, storage_api::JobState::Completed),
        "resumed pair: {}",
        review_status(&status)
    );
    assert_eq!(status.progress.targets_done, 2);
    assert!(status.progress.entries_hashed > prior.entries_hashed);
    assert!(status.progress.bytes_hashed > prior.bytes_hashed);
    let issued = status.expect_plan("resumed pair");
    assert!(issued.ready && !issued.requires_approval);
    assert_eq!(issued.targets.len(), 2);
    let first = &issued.targets[0];
    assert_eq!(first.worktree_id, "feature-checkout");
    assert_eq!(first.retained_ignored, initial.targets[0].retained_ignored);
    assert_eq!(first.artifacts.len(), 1);
    assert_eq!(first.artifacts[0].artifact_id, "owned-build");
    assert_eq!(issued.targets[1].worktree_id, "second-checkout");
    assert!(issued.targets[1].retained_ignored.is_none());
    assert_eq!(
        f.storage
            .stored_plan(&issued.plan_id)
            .unwrap()
            .records
            .len(),
        3
    );
    let replay = f.service.checkout_remove_plan(plan, &caller()).unwrap();
    assert_eq!(replay.job.job_id, reference.job_id);
    assert_eq!(replay.plan.as_ref(), Some(&issued));
    assert!(copy.join(EVIDENCE).is_file() && output.is_dir() && second.is_dir());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn late_review_retry_rechecks_evidence_on_the_original_job() {
    for case in [
        "unchanged",
        "copy",
        "source",
        "index",
        "masked",
        "lease",
        "output",
        "cancel",
    ] {
        let (f, copy) = prepare();
        let initial = preserved(&f);
        let template = f.storage.stored_plan(&initial.plan_id).unwrap().records[0].clone();
        let path = f.checkout.join("source.txt");
        if case == "masked" {
            git(
                &f.checkout,
                &["update-index", "--skip-worktree", "--", "source.txt"],
            );
            fs::write(&path, "invisible source\n").unwrap();
        }
        if case == "output" {
            let owned = checkout_build_record(
                &f,
                &template,
                &copy.parent().unwrap().join("owned"),
                "owned-build",
            );
            bind_checkout_build(&f, &owned, "feature-checkout", "exclusive");
        }
        let accepted = f
            .service
            .checkout_remove_plan(request(), &caller())
            .unwrap();
        let reference = removal::JobReference {
            project_id: accepted.project_id,
            job_id: accepted.job.job_id,
        };
        let id = &reference.job_id;
        f.storage.begin_checkout_review_for_fixture(id).unwrap();
        let last_write = matches!(case, "lease" | "output");
        interrupt_review(
            &f,
            if last_write {
                "finalizing"
            } else {
                "git_recheck"
            },
        );
        // Finish Git in one turn, so the first failed write follows the
        // complete native observation. The worker test uses the real budget.
        let budget = crate::storage::native::CheckoutReviewBudget {
            git_operations: 1024,
            elapsed: std::time::Duration::from_secs(60),
            ..Default::default()
        };
        let mut cursor = None;
        let mut run = || -> Result<(), ProtocolError> {
            for _ in 0..32 {
                if f.storage
                    .execute_checkout_review_step(id, &mut cursor, budget)?
                {
                    return Ok(());
                }
            }
            panic!("review did not settle: {case}");
        };
        assert_eq!(run().unwrap_err().message, "storage_database_unavailable");
        let (job, saved) = f.storage.checkout_review(id).unwrap();
        assert!(job.plan_id.is_none());
        assert_eq!(saved.progress.phase.as_deref(), Some("git_recheck"));
        assert_eq!(saved.progress.targets_done, 0);
        let next = match case {
            "unchanged" => Some(("rechecking_owners", "git_recheck")),
            // The progress write fails at the same time as the safety check.
            "source" => Some(("contents", "contents")),
            _ => None,
        };
        release_write(&f, next);
        match case {
            "unchanged" => {
                assert_eq!(run().unwrap_err().message, "storage_database_unavailable");
                let (_, again) = f.storage.checkout_review(id).unwrap();
                assert_eq!(again.progress.phase.as_deref(), Some("rechecking_owners"));
                assert_eq!(again.progress.entries_hashed, saved.progress.entries_hashed);
                assert!(again.progress.bytes_hashed >= saved.progress.bytes_hashed);
                assert!(again.progress.git_commands >= saved.progress.git_commands);
                release_write(&f, None);
            }
            "copy" => fs::write(copy.join(EVIDENCE), b"different saved proof").unwrap(),
            "source" => fs::write(&path, "pending changes\n").unwrap(),
            "index" => {
                git(
                    &f.checkout,
                    &["update-index", "--skip-worktree", "--", "source.txt"],
                );
            }
            "lease" | "output" => {
                let artifact = if case == "lease" {
                    template.artifact.artifact_id
                } else {
                    "owned-build".into()
                };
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
            }
            "cancel" => {
                f.service
                    .checkout_remove_plan_cancel(reference.clone(), &caller())
                    .unwrap();
            }
            _ => {}
        }
        let result = run();
        let refusal = match case {
            "copy" => Some("checkout_retained_copy_changed"),
            "source" => Some("checkout_contents_changed"),
            "index" => Some("checkout_git_index_changed"),
            _ => None,
        };
        if let Some(expected) = refusal {
            let error = result.unwrap_err();
            assert_eq!(error.message, expected, "{case}");
            f.storage
                .fail_checkout_review_for_fixture(id, error)
                .unwrap();
        } else {
            result.unwrap();
        }
        let status = f
            .service
            .checkout_remove_plan_status(reference, &caller())
            .unwrap();
        assert!(status.job.receipts.is_empty() && status.job.refreshed_plan_ids.is_empty());
        assert!(copy.join(EVIDENCE).is_file() && path.is_file());
        assert_eq!(
            status.progress.entries_hashed,
            saved.progress.entries_hashed
        );
        assert!(status.progress.git_commands >= saved.progress.git_commands);
        assert!(status.progress.bytes_hashed >= saved.progress.bytes_hashed);
        if refusal.is_some() || case == "cancel" {
            assert!(status.plan.is_none());
            assert_eq!(status.progress.targets_done, 0);
            assert!(
                matches!(status.job.state, storage_api::JobState::Cancelled) == (case == "cancel")
            );
            assert_eq!(status.job.error_code.as_deref(), refusal);
            continue;
        }
        assert_eq!(
            status.progress.targets_done,
            1,
            "{case} after retry: {}",
            review_status(&status)
        );
        let plan = status.expect_plan(format_args!("{case} after retry"));
        assert_eq!(plan.ready, case == "unchanged");
        assert_eq!(plan.requires_approval, case == "masked");
        let target = &plan.targets[0];
        assert_eq!(target.retained_ignored, initial.targets[0].retained_ignored);
        match case {
            "masked" => assert!(
                target
                    .possible_data_loss
                    .iter()
                    .any(|r| r == "masked_tracked_files")
            ),
            "lease" => assert!(target.active_uses.iter().any(|r| r == "active_lease")),
            "output" => {
                assert_eq!(target.artifacts.len(), 1);
                assert!(
                    target.artifacts[0]
                        .blockers
                        .iter()
                        .any(|r| r == "active_lease")
                );
            }
            _ => {}
        }
    }
}
