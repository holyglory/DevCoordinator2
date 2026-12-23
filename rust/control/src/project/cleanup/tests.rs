//! Boundary regressions extend the existing disposable PostgreSQL fixture and
//! exercise ProjectService -> StorageService -> real Git/filesystem effects.
//! The root acceptance suite covers storage already; these project-specific
//! consent and exact-revision paths cannot be expressed through that old API.
use super::*;
use crate::automation_test_support::{Fixture, FixtureClock};
use crate::{capacity::CapacityBroker, events::EventService, platform::Clock};
use devcoordinator2_api::{ClientKind, storage as storage_api};
use std::{
    cell::RefCell,
    fs,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const FIXTURE_EDGE_UID: u32 = 31_415;
static REVIEW_KEY: AtomicU64 = AtomicU64::new(0);

// Report only bounded identifiers from the review protocol. A complete job may
// contain private paths, operator details, and recovery instructions.
fn review_status(review: &removal::ReviewJob) -> String {
    fn code(value: Option<&str>) -> &str {
        match value {
            None => "none",
            Some(s)
                if !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') =>
            {
                s
            }
            Some(_) => "redacted",
        }
    }

    let progress = &review.progress;
    format!(
        "state={:?} phase={} targets={}/{} error_code={}",
        review.job.state,
        code(progress.phase.as_deref()),
        progress.targets_done,
        progress.targets_total,
        code(review.job.error_code.as_deref()),
    )
}

trait FixtureReview {
    #[track_caller]
    fn expect_plan(self, stage: impl std::fmt::Display) -> removal::RemovalPlan;
}

impl FixtureReview for removal::ReviewJob {
    fn expect_plan(self, stage: impl std::fmt::Display) -> removal::RemovalPlan {
        let Some(plan) = self.plan else {
            panic!("missing checkout plan ({stage}): {}", review_status(&self));
        };
        plan
    }
}

#[test]
fn missing_checkout_plan_reports_only_bounded_review_fields() {
    let mut review = removal::ReviewJob {
        project_id: "private-project".into(),
        job: serde_json::from_value(serde_json::json!({
            "job_id":"private-id", "actor":"private-actor", "kind":"checkout_review",
            "created_at_ms":42, "state":"failed", "error_code":"checkout_snapshot_already_complete",
            "receipts":[], "reclaimed_bytes":0
        }))
        .unwrap(),
        progress: removal::ReviewProgress {
            phase: Some("git_recheck".into()),
            targets_done: 1,
            targets_total: 2,
            current_worktree_id: Some("private-checkout".into()),
            ..Default::default()
        },
        plan: None,
    };
    let failed = std::panic::catch_unwind(|| review.clone().expect_plan("lease before binding"))
        .expect_err("a failed review must never supply a plan");
    assert_eq!(
        failed.downcast_ref::<String>().unwrap(),
        "missing checkout plan (lease before binding): state=Failed phase=git_recheck targets=1/2 error_code=checkout_snapshot_already_complete"
    );
    for unsafe_value in ["", "/private/path", "first\nsecond", &"x".repeat(65)] {
        review.progress.phase = Some(unsafe_value.into());
        review.job.error_code = Some(unsafe_value.into());
        assert_eq!(
            review_status(&review),
            "state=Failed phase=redacted targets=1/2 error_code=redacted"
        );
    }
    review.progress.phase = None;
    review.job.error_code = None;
    assert_eq!(
        review_status(&review),
        "state=Failed phase=none targets=1/2 error_code=none"
    );
}

thread_local! {
    static FIXTURE_OWNERS:RefCell<Vec<PathBuf>>=const{RefCell::new(Vec::new())};
}

struct FixtureOwnership(PathBuf);
impl FixtureOwnership {
    fn record(temporary: &tempfile::TempDir) -> Self {
        let path = temporary.path().to_path_buf();
        FIXTURE_OWNERS.with(|owners| owners.borrow_mut().push(path.clone()));
        Self(path)
    }
}
impl Drop for FixtureOwnership {
    fn drop(&mut self) {
        FIXTURE_OWNERS.with(|owners| owners.borrow_mut().retain(|path| path != &self.0));
    }
}

struct MutableClock(Arc<AtomicU64>);
impl Clock for MutableClock {
    fn now_utc(&self) -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp_nanos(
            i128::from(self.0.load(Ordering::SeqCst)) * 1_000_000,
        )
        .unwrap()
    }
}

struct NoHostDocker;
impl crate::docker::DockerControl for NoHostDocker {
    fn invoke(
        &self,
        input: crate::docker::DockerInvocation,
    ) -> Result<crate::docker::DockerOutput, crate::docker::DockerError> {
        if input.args().first().and_then(|value| value.to_str()) != Some("ps") {
            return Err(crate::docker::DockerError::CliUnavailable);
        }
        Ok(crate::docker::DockerOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
    fn spawn_follow_logs(
        &self,
        _: &crate::docker::ExactContainerId,
    ) -> Result<crate::docker::LogFollower, crate::docker::DockerError> {
        panic!("checkout fixture has no host containers")
    }
}

fn work_root() -> PathBuf {
    assert_eq!(
        unsafe { libc::geteuid() },
        0,
        "native process inventory requires the root-daemon boundary"
    );
    let root = PathBuf::from(
        std::env::var_os("DEVCOORDINATOR2_CHECKOUT_TEST_ROOT")
            .expect("explicit new external work root is required"),
    );
    assert!(root.is_absolute());
    assert_eq!(root.canonicalize().unwrap(), root);
    assert_eq!(
        fs::read_to_string(root.join("checkout-lifecycle-fixture.marker")).unwrap(),
        "project-checkout-lifecycle-v1\n"
    );
    root
}

fn own_fixture_tree(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let caller = caller();
    let metadata = path.symlink_metadata().unwrap();
    if (metadata.uid(), metadata.gid()) != (caller.uid, caller.gid) {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::lchown(name.as_ptr(), caller.uid, caller.gid) },
            0
        );
    }
    if metadata.file_type().is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            own_fixture_tree(&entry.unwrap().path());
        }
    }
}

struct CheckoutFixture {
    fixture: Fixture,
    storage: StorageService,
    service: ProjectService,
    checkout: PathBuf,
    now: Arc<AtomicU64>,
    _ownership: FixtureOwnership,
}

// A hold before the selected step is a different failure from a bad
// response to the simulated edit. Report only fixture labels and codes.
#[track_caller]
fn assert_mutation_reached(case: &str, result: &removal::RemovalJob) {
    if let Some((target, step, _)) = crate::storage::native::CHECKOUT_MUTATION.take() {
        let items: Vec<_> = result
            .job
            .receipts
            .iter()
            .map(|r| (r.status.as_str(), r.code.as_deref()))
            .collect();
        panic!(
            "{case}: missed {target} {step:?}, job {:?}, error {:?}, items {items:?}",
            result.job.state, result.job.error_code,
        );
    }
}

fn git(path: &Path, args: &[&str]) -> String {
    let owner = if unsafe { libc::geteuid() } == 0 {
        let owners = FIXTURE_OWNERS.with(|owners| {
            owners
                .borrow()
                .iter()
                .filter(|owner| path.starts_with(owner))
                .cloned()
                .collect::<Vec<_>>()
        });
        assert_eq!(
            owners.len(),
            1,
            "Git must have exactly one explicitly recorded TempDir owner"
        );
        Some(owners[0].clone())
    } else {
        None
    };
    if let Some(owner) = &owner {
        own_fixture_tree(owner);
    }
    let mut command = if unsafe { libc::geteuid() } == 0 {
        let caller = caller();
        assert_ne!(
            caller.uid, 0,
            "fixture Git requires a real nonroot execution identity"
        );
        let mut command = Command::new("/usr/bin/setpriv");
        command.args([
            format!("--reuid={}", caller.uid),
            format!("--regid={}", caller.gid),
            "--init-groups".into(),
            "--reset-env".into(),
            "--".into(),
            "/usr/bin/git".into(),
        ]);
        command
    } else {
        Command::new("/usr/bin/git")
    };
    let output = command
        .arg("-C")
        .arg(path)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "safe.directory=*",
            "-c",
            "user.name=Checkout fixture",
            "-c",
            "user.email=checkout@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    if let Some(owner) = owner {
        own_fixture_tree(&owner);
    }
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn caller() -> Caller {
    Caller {
        via_edge: false,
        pid: std::process::id(),
        uid: std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|uid| *uid != 0)
            .unwrap_or_else(|| unsafe { libc::geteuid() }),
        gid: std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or_else(|| unsafe { libc::getegid() }),
        client_kind: ClientKind::Codex,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    }
}

fn administrator() -> Caller {
    Caller {
        uid: FIXTURE_EDGE_UID,
        via_edge: true,
        client_kind: ClientKind::Edge,
        identity: Some("owner@example.invalid".into()),
        ..caller()
    }
}

impl CheckoutFixture {
    fn new() -> Self {
        Self::with_docker(Arc::new(NoHostDocker))
    }

    fn with_docker(docker: Arc<dyn crate::docker::DockerControl>) -> Self {
        let confined = work_root();
        let mut fixture = Fixture::new();
        fixture.config.edge_uid = Some(FIXTURE_EDGE_UID);
        assert!(fixture._temporary.path().starts_with(&confined));
        assert!(
            fixture
                .database
                .data_directory()
                .unwrap()
                .starts_with(&confined)
        );
        assert_ne!(
            caller().uid,
            0,
            "Git execution identity must remain non-root"
        );
        let ownership = FixtureOwnership::record(&fixture._temporary);
        let root = &fixture.repository;
        git(root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("source.txt"), "preserved source\n").unwrap();
        fs::write(
            root.join(".gitignore"),
            "ignored.bin\n.env\n.devcoordinator/\n",
        )
        .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "baseline"]);
        let remote = fixture._temporary.path().join("remote.git");
        git(root, &["init", "--bare", "-q", remote.to_str().unwrap()]);
        git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(root, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(root, &["push", "-q", "-u", "origin", "main"]);
        let checkout = fixture._temporary.path().join("linked-feature");
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                checkout.to_str().unwrap(),
            ],
        );
        git(&checkout, &["push", "-q", "-u", "origin", "feature"]);
        let uid = caller().uid;
        fixture.database.transaction(|connection| {
            connection.execute("UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",[uid])?;
            connection.execute_batch("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('owner','owner@example.invalid',1,'t','fixture');
                INSERT INTO projects(project_id,name,slug,revision,created_at,updated_at,updated_by) VALUES('product','Product','product',1,'t','t','fixture');
                INSERT INTO project_sources(project_id,repository_id,name,primary_checkout_id) VALUES('product','project-alpha','Source','primary');
                INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES('product','project-alpha','project-alpha');")?;
            connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('product','root','source','Source',$1)",[fixture._temporary.path().to_string_lossy().into_owned()])?;
            connection.execute("INSERT INTO project_checkouts(project_id,repository_id,physical_repository_id,worktree_id,absolute_path,role,protected_role,branch_name,head,dirty,exists_on_disk,lifecycle,revision,record_json,updated_at,updated_by) VALUES('product','project-alpha','project-alpha','primary',$1,'primary','primary','main',$2,false,true,'active',1,'{}','t','fixture')",params![root.to_string_lossy().into_owned(),git(root,&["rev-parse","HEAD"])])?;
            connection.execute("INSERT INTO project_checkouts(project_id,repository_id,physical_repository_id,worktree_id,absolute_path,role,branch_name,head,dirty,exists_on_disk,lifecycle,task_id,revision,record_json,updated_at,updated_by) VALUES('product','project-alpha','project-alpha','feature-checkout',$1,'worktree','feature',$2,false,true,'paused','spec',1,'{}','t','fixture')",params![checkout.to_string_lossy().into_owned(),git(&checkout,&["rev-parse","HEAD"])])?;
            Ok(())
        }).unwrap();
        let now = Arc::new(AtomicU64::new(
            (FixtureClock.now_utc().unix_timestamp_nanos() / 1_000_000) as u64,
        ));
        let storage = StorageService::with_backend(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(MutableClock(now.clone())),
            CapacityBroker::new(fixture.database.clone(), fixture.config.socket_path.clone())
                .unwrap(),
            EventService::new(fixture.database.clone()).unwrap(),
            Arc::new(crate::storage::native::HostBackend::with_docker(
                fixture.config.clone(),
                fixture.database.clone(),
                docker,
            )),
        );
        let publisher: Arc<dyn crate::access::RoutePublisher> =
            Arc::new(|_: &crate::access::RouteAccessSection| Ok(()));
        let access = Access::new(&fixture.config, fixture.database.clone(), publisher).unwrap();
        let service = ProjectService::new(
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
        )
        .with_storage(storage.clone())
        .with_access(access);
        Self {
            fixture,
            storage,
            service,
            checkout,
            now,
            _ownership: ownership,
        }
    }

    fn review(&self, request: removal::Plan, actor: &Caller) -> removal::ReviewJob {
        let queued = self.service.checkout_remove_plan(request, actor).unwrap();
        assert!(queued.plan.is_none());
        self.storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        self.service
            .checkout_remove_plan_status(
                removal::JobReference {
                    project_id: queued.project_id,
                    job_id: queued.job.job_id,
                },
                actor,
            )
            .unwrap()
    }
    fn reviewed_checkout(&self) -> removal::ReviewJob {
        own_fixture_tree(self.fixture._temporary.path());
        self.review_checkout_with_current_owners()
    }

    fn review_checkout_with_current_owners(&self) -> removal::ReviewJob {
        self.review(
            removal::Plan {
                atomic: None,
                project_id: "product".into(),
                idempotency_key: format!(
                    "fixture-review-{}",
                    REVIEW_KEY.fetch_add(1, Ordering::Relaxed)
                ),
                expected_project_revision: 1,
                targets: vec![removal::Target {
                    retained_ignored_copy: None,
                    worktree_id: "feature-checkout".into(),
                    expected_revision: 1,
                }],
                include_absolute_paths: false,
            },
            &caller(),
        )
    }
    #[track_caller]
    fn plan(&self) -> removal::RemovalPlan {
        self.reviewed_checkout().expect_plan("single checkout")
    }
    fn assert_rejected(&self, start: removal::Start) {
        if let Ok(queued) = self.service.checkout_remove_start(start, &caller()) {
            self.storage
                .execute_queued_job_for_fixture(&queued.job.job_id)
                .unwrap();
            let result = self
                .service
                .checkout_remove_job(
                    removal::JobReference {
                        project_id: "product".into(),
                        job_id: queued.job.job_id,
                    },
                    &caller(),
                )
                .unwrap();
            assert!(
                !result.targets.iter().any(|target| target.fully_removed),
                "{:?}",
                result.job
            );
            assert!(
                matches!(
                    result.job.state,
                    storage_api::JobState::Failed | storage_api::JobState::Cancelled
                ),
                "{:?}",
                result.job
            );
        }
    }
    fn start(&self, plan: &removal::RemovalPlan, approval: Option<String>) -> removal::Start {
        removal::Start {
            project_id: "product".into(),
            plan_id: plan.plan_id.clone(),
            fingerprint: plan.fingerprint.clone(),
            idempotency_key: format!("start-{}", plan.plan_id),
            approval_receipt_id: approval,
        }
    }
    fn approve(&self, plan: &removal::RemovalPlan) -> removal::ApprovalReceipt {
        self.service
            .checkout_remove_approve(
                removal::Approve {
                    project_id: "product".into(),
                    plan_id: plan.plan_id.clone(),
                    fingerprint: plan.fingerprint.clone(),
                    idempotency_key: format!("approve-{}", plan.plan_id),
                    consent_decision_id: None,
                },
                &administrator(),
            )
            .unwrap()
    }
    fn execute(&self, start: removal::Start) -> removal::RemovalJob {
        let project_id = start.project_id.clone();
        let job = self
            .service
            .checkout_remove_start(start, &caller())
            .unwrap();
        self.storage
            .execute_queued_job_for_fixture(&job.job.job_id)
            .unwrap();
        self.service
            .checkout_remove_job(
                removal::JobReference {
                    project_id,
                    job_id: job.job.job_id,
                },
                &caller(),
            )
            .unwrap()
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn safe_checkout_removal_keeps_tasks_history_refs_and_canonical_source() {
    let fixture = CheckoutFixture::new();
    // Exercise the real source catalog family. Its public auth namespace must
    // remain removable without weakening the actual auth.json credential guard.
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../console/locales");
    let destination = fixture.checkout.join("public-translations");
    copy_translation_fixture(&source, &destination);
    original_auth_catalogs(&fixture.checkout.join("console/locales"));
    // Both published copies have the same reviewed contents. Their roots,
    // names and depth are unrelated and neither can fill gaps in the other.
    original_auth_catalogs(&fixture.checkout.join("packages/lantern/strings"));
    // Real catalogs are larger than the generic 64 KiB Git command budget.
    let full_catalog = serde_json::json!({"app.title": "Circuits".repeat(32 * 1024)}).to_string();
    for (path, contents) in [
        (
            "locales/messages/en.json",
            r#"{"app.title":"Circuit viewer"}"#,
        ),
        ("locales/messages/fr-CA.json", full_catalog.as_str()),
        (
            "locales/messages/sr-Cyrl.json",
            r#"{"app.title":"Pregled"}"#,
        ),
        (
            ".npmrc",
            "\nauto-install-peers=true\n\nstrict-peer-dependencies=false\n\n",
        ),
        (
            "frontend/src/app/messages/page.tsx",
            "export default function Page() { return <main>Messages</main>; }",
        ),
        (
            "frontend/src/app/messages/[id]/page.tsx",
            "export default function Page() { return <main>Message</main>; }",
        ),
        (
            "frontend/src/app/messages/messages.css",
            "main { display: block; }",
        ),
        (
            "retirement/previous/frontend/messages/en/home.json",
            r#"{"title":"Home"}"#,
        ),
        (
            "retirement/previous/frontend/messages/fr/home.json",
            r#"{"title":"Accueil"}"#,
        ),
        (
            "retirement/2026-09-06-implementation/frontend/messages/en/admin.json",
            r#"{"title":"Administration"}"#,
        ),
        (
            "retirement/2026-09-06-implementation/frontend/app/[lang]/(public)/account/messages/page.tsx",
            "export default function Page() { return <main>Account messages</main>; }",
        ),
        (
            "packages/lantern/app/messages/page.tsx",
            "export default function Page() { return <main>Library</main>; }",
        ),
        (
            "packages/lantern/messages/fr-CA/library.json",
            r#"{"title":"Collections"}"#,
        ),
        (
            "packages/widget/messages/en-GB/menu.json",
            r#"{"title":"Library","body":"Choose a book"}"#,
        ),
        (
            "packages/widget/messages/fr-CA/menu.json",
            r#"{"body":"Choisir un livre","title":"Bibliothèque"}"#,
        ),
    ] {
        let path = fixture.checkout.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    git(
        &fixture.checkout,
        &[
            "add",
            "--",
            "public-translations",
            "console/locales",
            "packages",
            "locales",
            "frontend",
            "retirement",
            ".npmrc",
        ],
    );
    git(
        &fixture.checkout,
        &["commit", "-qm", "public translation source"],
    );
    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
    git(
        &fixture.fixture.repository,
        &["switch", "-q", "-c", "other-active-work"],
    );
    fs::write(
        fixture.fixture.repository.join("other-work.txt"),
        "first private version\n",
    )
    .unwrap();
    git(&fixture.fixture.repository, &["add", "other-work.txt"]);
    git(
        &fixture.fixture.repository,
        &["commit", "-qm", "private history"],
    );
    let shared_history = git(&fixture.fixture.repository, &["rev-parse", "HEAD"]);
    fs::write(
        fixture.fixture.repository.join("other-work.txt"),
        "second private version\n",
    )
    .unwrap();
    git(&fixture.fixture.repository, &["add", "other-work.txt"]);
    git(
        &fixture.fixture.repository,
        &["commit", "--amend", "--no-edit", "-q"],
    );
    git(&fixture.fixture.repository, &["switch", "-q", "main"]);
    let initial = fixture.plan();
    let mut relocated = fixture
        .storage
        .stored_plan(&initial.plan_id)
        .unwrap()
        .records[0]
        .clone();
    let original_id = relocated.artifact.artifact_id.clone();
    let relocated_id = "zz-relocated-checkout";
    relocated.artifact.artifact_id = relocated_id.into();
    if let crate::storage::model::Locator::Directory { root, .. } = &mut relocated.locator {
        // The persisted scan root can change without changing the directory.
        *root = fixture.fixture._temporary.path().to_owned();
    }
    fixture.fixture.database.transaction(|connection| {
        connection.execute("DELETE FROM storage_artifacts WHERE artifact_id=$1", [&original_id])?;
        connection.execute(
            "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
             VALUES($1,'project-alpha','worktree',$2,$3,1)",
            params![relocated_id, relocated.artifact.revision, json(&relocated)?],
        )?;
        // Preserve the full unrelated inventory while keeping fixture setup within the
        // same per-statement budget as production queries.
        let record = json(&relocated)?;
        for first in (1..=16_740).step_by(1000) {
            connection.execute(
                "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
                 SELECT 'other-moved-'||n,'other-repo','evidence',1,
                     $1::jsonb || jsonb_build_object(
                         'artifact', ($1::jsonb->'artifact') || jsonb_build_object(
                             'artifact_id','other-moved-'||n,'repository_id','other-repo','kind','evidence'),
                         'locator',jsonb_build_object(
                             'type','evidence','worktree','/other-project/checkout',
                             'run_id','run-'||n,'leaf','run'),
                         'resource_key','other-moved-'||n,'ancestor_keys','[]'::jsonb,
                         'private_aliases','[]'::jsonb,
                         'blockers',jsonb_build_array('source_relocated_revalidation_required')),
                     1 FROM generate_series($2::integer,$3::integer) AS n",
                params![record, first, (first + 999).min(16_740)],
            )?;
        }
        connection.execute(
            "INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json)
             SELECT artifact_id,'source_paths_relocated','fixture',1,'{}' FROM storage_artifacts",
            [],
        )?;
        Ok(())
    }).unwrap();
    for (id, repo, dependencies) in [
        ("selected-due", "project-alpha", vec![]),
        ("excluded-due", "other-repo", vec![]),
        ("mixed-due", "project-alpha", vec!["excluded-due".into()]),
    ] {
        let output = fixture.fixture._temporary.path().join(id);
        let mut record = checkout_build_record(&fixture, &relocated, &output, id);
        record.artifact.repository_id = Some(repo.into());
        record.artifact.observed_since_ms = 1;
        record.artifact.last_used_at_ms = Some(1);
        record.artifact.dependencies = dependencies;
        record.discovered_effect = storage_api::Effect::Rebuildable;
        fixture
            .fixture
            .database
            .transaction(|connection| {
                connection.execute(
                    "UPDATE storage_artifacts SET record_json=$1 WHERE artifact_id=$2",
                    params![json(&record)?, id],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            fixture.storage.artifact(id).unwrap().automatic_eligible,
            "{id}"
        );
    }
    let scan = fixture
        .storage
        .scan(
            storage_api::Scan {
                root: None,
                repository_id: Some("project-alpha".into()),
                idempotency_key: "scan-after-large-relocation".into(),
            },
            &caller(),
        )
        .unwrap();
    let scan_result = fixture.storage.execute_queued_job_for_fixture(&scan.job_id);
    let scan = fixture.storage.job(&scan.job_id).unwrap();
    let review = fixture.review(
        removal::Plan {
            atomic: None,
            project_id: "product".into(),
            idempotency_key: "review-after-large-relocation".into(),
            expected_project_revision: 1,
            targets: vec![removal::Target {
                retained_ignored_copy: None,
                worktree_id: "feature-checkout".into(),
                expected_revision: 1,
            }],
            include_absolute_paths: false,
        },
        &caller(),
    );
    assert!(
        scan_result.is_ok()
            && matches!(scan.state, storage_api::JobState::Completed)
            && matches!(review.job.state, storage_api::JobState::Completed),
        "scoped scan: {scan_result:?}, {scan:?}; checkout review: {}",
        review_status(&review)
    );
    let other_rows = fixture
        .fixture
        .database
        .read(|connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM storage_artifacts
             WHERE repository_id='other-repo' AND revision=1 AND removed_at_ms IS NULL",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(DatabaseError::from)
        })
        .unwrap();
    assert_eq!(other_rows, 16_740);
    let queued_items = fixture
        .fixture
        .database
        .read(|connection| {
            let mut query = connection.prepare(
                "SELECT item->>'artifact_id' FROM storage_jobs j JOIN storage_plans p ON p.plan_id=j.job_json->>'plan_id'
             CROSS JOIN LATERAL jsonb_array_elements(p.plan_json#>'{public,items}') item
             WHERE j.kind='cleanup' ORDER BY 1",
        )?;
            Ok(query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(queued_items, ["selected-due"]);
    let plan = review.expect_plan("after scoped scan");
    let stored = fixture.storage.stored_plan(&plan.plan_id).unwrap();
    assert_eq!(stored.records[0].artifact.artifact_id, relocated_id);
    assert!(plan.targets[0].unpreserved_git_history.is_empty());
    assert!(plan.ready, "{:?}", plan.targets);
    assert!(!plan.requires_approval);
    assert!(!plan.targets[0].path_is_absolute);
    assert!(!Path::new(&plan.targets[0].path).is_absolute());
    assert!(plan.targets[0].task_stays_open);
    let bypass = fixture
        .storage
        .start(
            storage_api::Start {
                plan_id: plan.plan_id.clone(),
                idempotency_key: "generic-start".into(),
            },
            &caller(),
        )
        .unwrap_err();
    assert_eq!(bypass.message, "checkout_plan_requires_project_start");
    let start = fixture.start(&plan, None);
    let result = fixture.execute(start.clone());
    assert!(
        matches!(result.job.state, storage_api::JobState::Completed),
        "{:?}",
        result.job
    );
    assert!(result.targets[0].fully_removed);
    assert!(!fixture.checkout.exists());
    assert!(
        !git(
            &fixture.fixture.repository,
            &["worktree", "list", "--porcelain"]
        )
        .contains(fixture.checkout.to_str().unwrap())
    );
    assert!(
        !git(
            &fixture.fixture.repository,
            &["rev-parse", "refs/heads/feature"]
        )
        .is_empty()
    );
    assert_eq!(
        fs::read_to_string(fixture.fixture.repository.join("source.txt")).unwrap(),
        "preserved source\n"
    );
    let (task,exists,events)=fixture.fixture.database.read(|connection|Ok((connection.query_row("SELECT status FROM tasks WHERE task_id='spec'",[],|row|row.get::<_,String>(0))?,connection.query_row("SELECT exists_on_disk FROM project_checkouts WHERE worktree_id='feature-checkout'",[],|row|row.get::<_,bool>(0))?,connection.query_row("SELECT count(*) FROM project_events WHERE kind='checkout_removed'",[],|row|row.get::<_,i64>(0))?))).unwrap();
    assert_eq!(task, "in_progress");
    assert!(!exists);
    assert_eq!(events, 1);
    let retry = fixture
        .service
        .checkout_remove_start(start, &caller())
        .unwrap();
    assert_eq!(retry.job.job_id, result.job.job_id);
    let verified = fixture
        .service
        .verified_checkout_removal("product", &result.job.job_id, "feature-checkout")
        .unwrap();
    assert_eq!(verified.branch_name(), "feature");
    assert!(!verified.receipt_id().is_empty());
    git(
        &fixture.fixture.repository,
        &["cat-file", "-e", &format!("{shared_history}^{{commit}}")],
    );
}

fn original_auth_catalogs(directory: &Path) {
    for (relative, bytes) in crate::automation_test_support::public_sign_in_v1() {
        let path = directory.join(relative.strip_prefix("console/locales").unwrap());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

fn copy_translation_fixture(source: &Path, destination: &Path) {
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_translation_fixture(&entry.path(), &target);
        } else {
            assert!(
                kind.is_file(),
                "catalog fixtures must contain regular source files"
            );
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn checkout_review_counts_root_owned_log_metadata_without_waiving_protection() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = CheckoutFixture::new();
    own_fixture_tree(fixture.fixture._temporary.path());
    let root = &fixture.checkout;
    let logs = root.join(".devcoordinator/test/logs");
    let runs = logs.join("runs");
    let run = runs.join("t20261028T054104Z-0195fd");
    fs::create_dir_all(logs.parent().unwrap()).unwrap();
    own_fixture_tree(&root.join(".devcoordinator"));
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("active.lock"), []).unwrap();
    fs::write(run.join("run.json"), br#"{"schema":2,"run_id":"t20261028T054104Z-0195fd","test":"scope","started_at_epoch_ms":1000,"finished_at_epoch_ms":2000,"status":"passed","complete":true}"#).unwrap();
    own_fixture_tree(&run);
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    for leaf in [run.join("run.json"), run.join("active.lock")] {
        fs::set_permissions(leaf, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(logs.join("maintenance.lock"), []).unwrap();
    fs::set_permissions(
        logs.join("maintenance.lock"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    for directory in [&logs, &runs] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o711)).unwrap();
    }
    let ordinary = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", caller().uid),
            format!("--regid={}", caller().gid),
            "--clear-groups".into(),
            "--".into(),
            "/usr/bin/git".into(),
        ])
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .unwrap();
    assert!(ordinary.status.success());
    assert!(String::from_utf8_lossy(&ordinary.stderr).contains(".devcoordinator/test/logs/"));
    let result = fixture.review_checkout_with_current_owners();
    let plan = result.expect_plan("root-owned log metadata");
    let visible_files = ordinary
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .count();
    assert_eq!(plan.targets[0].ignored_files, visible_files as u64 + 3);
    assert!(
        plan.targets[0]
            .protections
            .iter()
            .any(|r| r == "protected_source_or_credentials")
    );
    assert!(!plan.ready && logs.join("maintenance.lock").exists());
    let assert_unverified = || {
        assert_eq!(
            fixture
                .review_checkout_with_current_owners()
                .job
                .error_code
                .as_deref(),
            Some("ignored_files_unverified")
        );
    };
    let unknown = logs.join("undocumented");
    fs::write(&unknown, b"unaccounted").unwrap();
    assert_unverified();
    fs::remove_file(unknown).unwrap();
    let unrelated = root.join(".devcoordinator/unrecognized");
    fs::create_dir(&unrelated).unwrap();
    fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o711)).unwrap();
    assert_unverified();
    fs::remove_dir(unrelated).unwrap();
    let metadata = run.join("run.json");
    let original = fs::read(&metadata).unwrap();
    let mut different_id: serde_json::Value = serde_json::from_slice(&original).unwrap();
    different_id["run_id"] = "t20261028T054104Z-0195fe".into();
    fs::write(&metadata, serde_json::to_vec(&different_id).unwrap()).unwrap();
    assert_unverified();
    let mut active: serde_json::Value = serde_json::from_slice(&original).unwrap();
    active["status"] = "running".into();
    active["complete"] = false.into();
    active["finished_at_epoch_ms"] = serde_json::Value::Null;
    fs::write(&metadata, serde_json::to_vec(&active).unwrap()).unwrap();
    assert_unverified();
    fs::write(&metadata, &original).unwrap();
    let moved = fixture.fixture._temporary.path().join("outside-run.json");
    fs::rename(&metadata, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &metadata).unwrap();
    assert_unverified();
    assert_eq!(fs::read(&moved).unwrap(), original);
    fs::remove_file(&metadata).unwrap();
    fs::rename(moved, metadata).unwrap();
    // Model the completed retention effect; the normal native container cleanup
    // must release the empty control tree before the checkout can be removed.
    fs::remove_dir_all(&run).unwrap();
    devcoordinator2_executor_core::log_query::prune_empty_retention_containers(root).unwrap();
    assert!(!logs.exists());
    let fresh = fixture
        .review_checkout_with_current_owners()
        .expect_plan("after log pruning");
    assert!(fresh.blockers.is_empty());
    let result = fixture.execute(fixture.start(&fresh, None));
    assert!(result.targets[0].fully_removed && !root.exists());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn exact_console_approval_allows_known_loss_but_stale_content_requires_a_new_plan() {
    // Committed source can be clean when planned and still acquire
    // private working bytes without changing its masked index or status.
    for relative in [
        "frontend/src/app/messages/page.tsx",
        "resources/account/strings/en/auth.json",
        "resources/account/strings/manifest.json",
    ] {
        let masked = CheckoutFixture::new();
        let route = masked.checkout.join(relative);
        if relative.ends_with(".tsx") {
            fs::create_dir_all(route.parent().unwrap()).unwrap();
            fs::write(&route, "export default function Page() { return null; }\n").unwrap();
            git(&masked.checkout, &["add", "--", relative]);
        } else {
            original_auth_catalogs(&masked.checkout.join("resources/account/strings"));
            git(&masked.checkout, &["add", "--", "resources"]);
        }
        git(
            &masked.checkout,
            &["commit", "-qm", "public source before review"],
        );
        git(&masked.checkout, &["push", "-q", "origin", "feature"]);
        git(
            &masked.checkout,
            &["update-index", "--skip-worktree", "--", relative],
        );
        let plan = masked.plan();
        assert!(plan.ready && !plan.requires_approval, "{:?}", plan.targets);
        let status = git(
            &masked.checkout,
            &["--no-optional-locks", "status", "--porcelain=v1"],
        );
        assert!(status.is_empty());
        let index = PathBuf::from(git(
            &masked.checkout,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        ));
        let index_before = crate::storage::fs::checkout_index_fingerprint(&index).unwrap();
        let private = "fixture private working data after the clean plan\n";
        fs::write(&route, private).unwrap();
        assert_eq!(
            git(
                &masked.checkout,
                &["--no-optional-locks", "status", "--porcelain=v1"]
            ),
            status
        );
        assert_eq!(
            crate::storage::fs::checkout_index_fingerprint(&index).unwrap(),
            index_before
        );
        masked.assert_rejected(masked.start(&plan, None));
        assert_eq!(fs::read_to_string(&route).unwrap(), private);
        let fresh = masked.plan();
        assert!(
            fresh.targets[0]
                .protections
                .iter()
                .any(|reason| reason == "protected_source_or_credentials")
        );
    }
    for (count, minimum) in [(64, 64 * 1024), (1024, 1024 * 1024)] {
        let large = CheckoutFixture::new();
        let (retained, bytes) = ignored_listing_fixture(&large, count);
        assert!(bytes > minimum);
        assert!(bytes < crate::repository::GIT_AUDIT_OUTPUT_LIMIT);
        let plan = large.plan();
        assert!(plan.blockers.is_empty(), "{plan:?}");
        assert!(!plan.targets[0].dirty);
        assert_eq!(plan.targets[0].untracked_files, 0);
        assert_eq!(plan.targets[0].ignored_files, count as u64);
        assert!(plan.requires_approval && !plan.ready);
        assert_eq!(
            large
                .service
                .checkout_remove_start(large.start(&plan, None), &caller())
                .unwrap_err()
                .message,
            "exact_data_loss_approval_required"
        );
        assert!(retained.is_file());
        let approval = large.approve(&plan);
        fs::write(&retained, "ignored bytes changed after approval\n").unwrap();
        large.assert_rejected(large.start(&plan, Some(approval.receipt_id)));
        assert!(retained.is_file());
        let fresh = large.plan();
        let approval = large.approve(&fresh);
        assert!(
            large
                .execute(large.start(&fresh, Some(approval.receipt_id)))
                .targets[0]
                .fully_removed
        );
        assert!(!large.checkout.exists());
        assert!(large.fixture.repository.join("source.txt").is_file());
    }
    let fixture = CheckoutFixture::new();
    fs::write(
        fixture.checkout.join("source.txt"),
        "changed local source\n",
    )
    .unwrap();
    fs::write(fixture.checkout.join("untracked.txt"), "local draft\n").unwrap();
    fs::write(
        fixture.checkout.join("ignored.bin"),
        "local ignored output\n",
    )
    .unwrap();
    let current = fixture.checkout.join(".devcoordinator/test/current");
    fs::create_dir_all(&current).unwrap();
    fs::write(current.join("check-report.json"), "{\"fixture\":true}").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        fixture.checkout.join(".devcoordinator"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let inaccessible = fixture.review(
        removal::Plan {
            atomic: None,
            project_id: "product".into(),
            idempotency_key: format!(
                "fixture-review-{}",
                REVIEW_KEY.fetch_add(1, Ordering::Relaxed)
            ),
            expected_project_revision: 1,
            targets: vec![removal::Target {
                retained_ignored_copy: None,
                worktree_id: "feature-checkout".into(),
                expected_revision: 1,
            }],
            include_absolute_paths: false,
        },
        &caller(),
    );
    assert!(matches!(
        inaccessible.job.state,
        storage_api::JobState::Failed
    ));
    assert!(inaccessible.plan.is_none());
    assert!(
        matches!(
            inaccessible.job.error_code.as_deref().unwrap_or(""),
            "ignored_files_unverified" | "checkout_status_unverified"
        ),
        "{inaccessible:?}"
    );
    assert!(current.join("check-report.json").exists());
    let plan = fixture.plan();
    assert!(plan.requires_approval);
    assert!(!plan.ready);
    assert!(plan.blockers.is_empty(), "{:?}", plan);
    assert_eq!(plan.targets[0].untracked_files, 1);
    assert_eq!(plan.targets[0].ignored_files, 2);
    assert_eq!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &caller())
            .unwrap_err()
            .message,
        "exact_data_loss_approval_required"
    );
    let request = removal::Approve {
        project_id: "product".into(),
        plan_id: plan.plan_id.clone(),
        fingerprint: plan.fingerprint.clone(),
        idempotency_key: "agent-is-not-human-consent".into(),
        consent_decision_id: None,
    };
    assert_eq!(
        fixture
            .service
            .checkout_remove_approve(request, &caller())
            .unwrap_err()
            .message,
        "recorded_human_consent_required"
    );
    let spoofed = Caller {
        uid: caller().uid,
        ..administrator()
    };
    let error = fixture
        .service
        .checkout_remove_approve(
            removal::Approve {
                project_id: "product".into(),
                plan_id: plan.plan_id.clone(),
                fingerprint: plan.fingerprint.clone(),
                idempotency_key: "untrusted-edge-claim".into(),
                consent_decision_id: None,
            },
            &spoofed,
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    let approval = fixture.approve(&plan);
    assert_eq!(fixture.approve(&plan).receipt_id, approval.receipt_id);
    fs::write(fixture.checkout.join("untracked.txt"), "other draft\n").unwrap();
    fixture.assert_rejected(fixture.start(&plan, Some(approval.receipt_id)));
    assert!(fixture.checkout.exists());
    let fresh = fixture.plan();
    let approval = fixture.approve(&fresh);
    let result = fixture.execute(fixture.start(&fresh, Some(approval.receipt_id)));
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn replacement_active_leases_and_expiry_cannot_be_approved_away() {
    // A completed keep-data retirement can become durable after this review
    // and before the next Explorer refresh. It overrides even an exact, live
    // human loss approval. Neither that approval nor a queued start expires
    // or changes in this fixture, so only the receipt can explain the hold.
    {
        let kept = CheckoutFixture::new();
        let path = kept.checkout.join("ignored.bin");
        fs::write(&path, "retained data").unwrap();
        let plan = kept.plan();
        assert!(plan.requires_approval && plan.blockers.is_empty());
        let approval = kept.approve(&plan);
        let mut start = kept.start(&plan, Some(approval.receipt_id));
        let queued = kept
            .service
            .checkout_remove_start(start.clone(), &caller())
            .unwrap();
        let digest = "f".repeat(64);
        let receipt = serde_json::json!({
            "repository_id":"project-alpha","worktree_id":"feature-checkout",
            "retained_file":{"checkout":kept.checkout,"relative":"ignored.bin","review_sha256":digest}
        });
        kept.fixture
            .database
            .transaction(|db| {
                db.execute(
                    "INSERT INTO meta(key,value) VALUES($1,$2)",
                    params![
                        format!("retired_process_data:d1111111111111111:{digest}"),
                        receipt.to_string()
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        start.idempotency_key.push_str("-after");
        assert_eq!(
            kept.service
                .checkout_remove_start(start, &caller())
                .unwrap_err()
                .message,
            "retained_process_data"
        );
        assert_eq!(
            kept.service
                .checkout_remove_approve(
                    removal::Approve {
                        project_id: "product".into(),
                        plan_id: plan.plan_id.clone(),
                        fingerprint: plan.fingerprint.clone(),
                        idempotency_key: "after-retirement".into(),
                        consent_decision_id: None,
                    },
                    &administrator()
                )
                .unwrap_err()
                .message,
            "retained_process_data"
        );
        kept.storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let (finished, _) = kept
            .storage
            .checkout_job("product", &queued.job.job_id)
            .unwrap();
        assert!(
            matches!(finished.state, storage_api::JobState::Failed),
            "{finished:?}"
        );
        assert!(finished.refreshed_plan_ids.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "retained data");
        // Even a clean plan cannot remove an absent file's reserved location.
        fs::remove_file(path).unwrap();
        let after = kept.plan();
        assert!(!after.ready && !after.blockers.is_empty());
    }

    let replacement = CheckoutFixture::new();
    let plan = replacement.plan();
    fs::rename(
        &replacement.checkout,
        replacement.checkout.with_extension("preserved"),
    )
    .unwrap();
    fs::create_dir(&replacement.checkout).unwrap();
    fs::write(
        replacement.checkout.join("precious.txt"),
        "replacement data",
    )
    .unwrap();
    replacement.assert_rejected(replacement.start(&plan, None));
    assert_eq!(
        fs::read_to_string(replacement.checkout.join("precious.txt")).unwrap(),
        "replacement data"
    );

    let leased = CheckoutFixture::new();
    let plan = leased.plan();
    let artifact = leased.storage.stored_plan(&plan.plan_id).unwrap().records[0]
        .artifact
        .artifact_id
        .clone();
    leased
        .storage
        .lease(
            storage_api::LeaseSet {
                lease_id: None,
                artifact_ids: vec![artifact],
                duration_seconds: 600,
            },
            &caller(),
        )
        .unwrap();
    leased.assert_rejected(leased.start(&plan, None));
    assert!(leased.checkout.exists());

    let expired = CheckoutFixture::new();
    fs::write(expired.checkout.join("draft"), "unfinished").unwrap();
    let plan = expired.plan();
    let approval = expired.approve(&plan);
    expired.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
    assert!(
        expired
            .service
            .checkout_remove_start(expired.start(&plan, Some(approval.receipt_id)), &caller())
            .is_err()
    );
    assert!(expired.checkout.exists());

    // A real approval expiring inside the final check cannot take the
    // local operator's safe-plan revalidation path, even on the first item.
    {
        use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
        let fixture = CheckoutFixture::new();
        let draft = fixture.checkout.join("draft");
        fs::write(&draft, "unfinished").unwrap();
        let plan = fixture.plan();
        let approval = fixture.approve(&plan);
        let clock = fixture.now.clone();
        let deadline = approval.expires_at_ms;
        CHECKOUT_MUTATION.set(Some((
            "feature-checkout",
            CheckoutStep::BeforeIntent,
            Box::new(move || clock.store(deadline, Ordering::SeqCst)),
        )));
        let result = fixture.execute(fixture.start(&plan, Some(approval.receipt_id)));
        assert_mutation_reached("expired approval", &result);
        assert_eq!(deadline, plan.expires_at_ms);
        assert!(result.job.refreshed_plan_ids.is_empty());
        assert_eq!(result.job.receipts[0].code.as_deref(), Some("plan_expired"));
        assert!(!result.targets[0].fully_removed && result.targets[0].receipt_id.is_none());
        assert_eq!(fs::read_to_string(draft).unwrap(), "unfinished");
    }

    // Queue admission does not freeze the expiry. The last instant of validity
    // also cannot authorize deletion after the native probes consume it.
    // The third case reproduces a measured delay after successful admission.
    let freshness = crate::storage::SAFETY_FRESH_MS;
    for (admission_delay_ms, queue_delay_ms) in
        [(0, freshness + 1), (0, freshness), (46_658, 1_672_930)]
    {
        let queued = CheckoutFixture::new();
        fs::write(queued.checkout.join("draft"), "unfinished").unwrap();
        let plan = queued.plan();
        let approval = queued.approve(&plan);
        let admitted_at = plan.created_at_ms + admission_delay_ms;
        queued.now.store(admitted_at, Ordering::SeqCst);
        let job = queued
            .service
            .checkout_remove_start(queued.start(&plan, Some(approval.receipt_id)), &caller())
            .unwrap();
        assert_eq!(job.job.created_at_ms, admitted_at);
        assert!(job.job.started_at_ms.is_none());
        let executed_at = admitted_at + queue_delay_ms;
        queued.now.fetch_add(queue_delay_ms, Ordering::SeqCst);
        queued
            .storage
            .execute_queued_job_for_fixture(&job.job.job_id)
            .unwrap();
        let (completed, original) = queued
            .storage
            .checkout_job("product", &job.job.job_id)
            .unwrap();
        assert_eq!(completed.job_id, job.job.job_id);
        assert_eq!(completed.plan_id.as_ref(), Some(&plan.plan_id));
        assert!(completed.refreshed_plan_ids.is_empty());
        assert_eq!(original.public.created_at_ms, plan.created_at_ms);
        assert_eq!(original.public.expires_at_ms, plan.expires_at_ms);
        assert_eq!(completed.created_at_ms, admitted_at);
        assert_eq!(completed.started_at_ms, Some(executed_at));
        assert_eq!(completed.completed_at_ms, Some(executed_at));
        assert_eq!(completed.reclaimed_bytes, 0);
        assert_eq!(completed.receipts.len(), 1);
        assert!(matches!(completed.state, storage_api::JobState::Failed));
        assert_eq!(completed.receipts[0].status, "blocked");
        assert!(completed.receipts[0].space_change.is_none());
        assert!(completed.receipts[0].removed_at_ms.is_none());
        assert_eq!(completed.receipts[0].code.as_deref(), Some("plan_expired"));
        let result = queued
            .service
            .checkout_remove_job(
                removal::JobReference {
                    project_id: "product".into(),
                    job_id: completed.job_id.clone(),
                },
                &caller(),
            )
            .unwrap();
        safe_recovery_tests::check_status_advice(
            &queued,
            &result.job,
            "plan_expired",
            "project.checkout.remove.plan",
        );
        assert!(!result.targets[0].fully_removed);
        assert_eq!(
            fs::read_to_string(queued.checkout.join("draft")).unwrap(),
            "unfinished"
        );
        assert!(
            git(
                &queued.fixture.repository,
                &["worktree", "list", "--porcelain"]
            )
            .contains(queued.checkout.to_str().unwrap())
        );
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn protected_credentials_nested_sources_and_primary_copies_remain_blocked() {
    for scope in [
        "tracked-message-envelope",
        "tracked-unproved-conventional",
        "tracked-region-duplicate",
        "tracked-same-translation",
        "tracked-catalog-key-mismatch",
        "tracked-catalog-module-mismatch",
        "tracked-catalog-package-mismatch",
        "tracked-non-catalog",
        "tracked-catalog-credentials",
        "tracked-catalog-inbox",
        "tracked-catalog-nested",
        "tracked-catalog-duplicate",
        "tracked-catalog-private",
        "tracked-catalog-private-root",
        "tracked-catalog-protected-root",
        "tracked-catalog-secret-segment",
        "tracked-catalog-inbox-segment",
        "tracked-catalog-hidden-root",
        "tracked-catalog-credential-case",
        "tracked-catalog-messages-case",
        "tracked-forged-catalog",
        "tracked-false-locale",
        "tracked-false-route",
        "tracked-comment-route",
        "tracked-text-route",
        "tracked-comment-style",
        "tracked-unrelated-package",
        "tracked-unrelated-style",
        "tracked-nested-messages",
        "auth-private-ancestor",
        "auth-protected-ancestor",
        "auth-mixed-bundles",
        "auth-extra-catalog",
        "auth-head-extra",
        "auth-staged-change",
        "auth-wrong-mode",
        "credentials",
        "auth-credentials",
        "tracked-auth-credentials",
        "auth-catalog-replaced-value",
        "auth-catalog-unpublished",
        "auth-catalog-masked",
        "auth-catalog-missing",
        "auth-manifest-invalid",
        "auth-manifest-masked",
        "auth-manifest-symlink",
        "tracked-private-messages",
        "tracked-credential-in-locale-file",
        "tracked-nested-locale-file",
        "tracked-non-locale-file",
        "oversized-locale-catalog",
        "masked-locale-catalog",
        "untracked-file-in-message-route",
        "masked-message-route-change",
        "masked-message-route-missing",
        "unpublished-route",
        "credential-in-npm-config",
        "extra-npm-configuration",
        "masked-npm-config",
        "nested-npm-config",
        "comment-in-npm-config",
        "interpolated-npm-config",
        "duplicate-npm-config",
        "nested",
        "primary",
        "locked",
        "retained-evidence",
    ] {
        let fixture = CheckoutFixture::new();
        match scope {
            "credentials" => fs::write(
                fixture.checkout.join(".env"),
                "fixture-secret-never-returned",
            )
            .unwrap(),
            "auth-credentials" | "tracked-auth-credentials" => {
                fs::write(
                    fixture.checkout.join("auth.json"),
                    "fixture-secret-never-returned",
                )
                .unwrap();
                if scope == "tracked-auth-credentials" {
                    git(&fixture.checkout, &["add", "auth.json"]);
                    git(
                        &fixture.checkout,
                        &["commit", "-qm", "tracked credential fixture"],
                    );
                    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
                }
            }
            "auth-private-ancestor"
            | "auth-protected-ancestor"
            | "auth-mixed-bundles"
            | "auth-extra-catalog"
            | "auth-head-extra"
            | "auth-staged-change"
            | "auth-wrong-mode" => {
                let root = &fixture.checkout;
                let relative = match scope {
                    "auth-private-ancestor" => "packages/private/strings",
                    "auth-protected-ancestor" => "packages/messages/strings",
                    _ => "packages/lantern/strings",
                };
                let bundle = root.join(relative);
                original_auth_catalogs(&bundle);
                let target = bundle.join("en/auth.json");
                if matches!(scope, "auth-extra-catalog" | "auth-head-extra") {
                    fs::create_dir(bundle.join("xx")).unwrap();
                    fs::copy(&target, bundle.join("xx/auth.json")).unwrap();
                } else if scope == "auth-wrong-mode" {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
                } else if scope == "auth-mixed-bundles" {
                    original_auth_catalogs(&root.join("packages/other/strings"));
                    fs::remove_file(&target).unwrap();
                }
                let public = fs::read(&target).ok();
                if scope == "auth-staged-change" {
                    fs::write(&target, "fixture-secret-never-returned").unwrap();
                }
                git(root, &["add", "--", "packages"]);
                git(root, &["commit", "-qm", "bundle integrity control"]);
                git(root, &["push", "-q", "origin", "feature"]);
                if scope == "auth-staged-change" {
                    fs::write(&target, public.unwrap()).unwrap();
                    git(root, &["add", "--", "packages"]);
                } else if scope == "auth-head-extra" {
                    git(root, &["rm", "--", "packages/lantern/strings/xx/auth.json"]);
                }
            }
            "auth-catalog-replaced-value"
            | "auth-catalog-unpublished"
            | "auth-catalog-masked"
            | "auth-catalog-missing"
            | "auth-manifest-invalid"
            | "auth-manifest-masked"
            | "auth-manifest-symlink" => {
                let root = &fixture.checkout;
                original_auth_catalogs(&root.join("console/locales"));
                let catalog = "console/locales/en/auth.json";
                let manifest = "console/locales/manifest.json";
                if scope == "auth-catalog-replaced-value" {
                    let mut messages: serde_json::Value =
                        serde_json::from_slice(&fs::read(root.join(catalog)).unwrap()).unwrap();
                    messages["signIn"] = "fixture-secret-never-returned".into();
                    fs::write(root.join(catalog), messages.to_string()).unwrap();
                } else if scope == "auth-manifest-invalid" {
                    fs::write(root.join(manifest), br#"{"version":2}"#).unwrap();
                }
                git(root, &["add", "--", "console/locales"]);
                git(root, &["commit", "-qm", "authentication resource control"]);
                if scope != "auth-catalog-unpublished" {
                    git(root, &["push", "-q", "origin", "feature"]);
                }
                if matches!(
                    scope,
                    "auth-catalog-masked"
                        | "auth-catalog-missing"
                        | "auth-manifest-masked"
                        | "auth-manifest-symlink"
                ) {
                    let relative = if scope.starts_with("auth-manifest") {
                        manifest
                    } else {
                        catalog
                    };
                    git(root, &["update-index", "--skip-worktree", "--", relative]);
                    let file = root.join(relative);
                    fs::remove_file(&file).unwrap();
                    match scope {
                        "auth-catalog-missing" => {}
                        "auth-manifest-symlink" => {
                            std::os::unix::fs::symlink("en/auth.json", file).unwrap()
                        }
                        _ => fs::write(file, "fixture-secret-never-returned").unwrap(),
                    }
                }
            }
            "credential-in-npm-config"
            | "extra-npm-configuration"
            | "masked-npm-config"
            | "nested-npm-config"
            | "comment-in-npm-config"
            | "interpolated-npm-config"
            | "duplicate-npm-config" => {
                let public = "auto-install-peers=true\nstrict-peer-dependencies=false\n";
                let credential =
                    "//registry.example.invalid/:_authToken=fixture-secret-never-returned\n";
                let extra = match scope {
                    "credential-in-npm-config" => credential,
                    "extra-npm-configuration" => "other-setting=true\n",
                    "comment-in-npm-config" => "# fixture-secret-never-returned\n",
                    "duplicate-npm-config" => "auto-install-peers=true\n",
                    _ => "",
                };
                let relative = if scope == "nested-npm-config" {
                    "frontend/.npmrc"
                } else {
                    ".npmrc"
                };
                let path = fixture.checkout.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let contents = if scope == "interpolated-npm-config" {
                    public.replace("auto-install-peers=true", "auto-install-peers=${TOKEN}")
                } else {
                    format!("{public}{extra}")
                };
                fs::write(&path, contents).unwrap();
                git(&fixture.checkout, &["add", "--", relative]);
                git(
                    &fixture.checkout,
                    &["commit", "-qm", "package manager setting fixture"],
                );
                git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
                if scope == "masked-npm-config" {
                    git(
                        &fixture.checkout,
                        &["update-index", "--skip-worktree", "--", ".npmrc"],
                    );
                    fs::write(path, format!("{public}{credential}")).unwrap();
                }
            }
            "tracked-unproved-conventional"
            | "tracked-region-duplicate"
            | "tracked-same-translation"
            | "tracked-catalog-key-mismatch"
            | "tracked-catalog-module-mismatch"
            | "tracked-catalog-package-mismatch" => {
                let root = &fixture.checkout;
                let first = "frontend/messages/en/home.json";
                let second = match scope {
                    "tracked-region-duplicate" => "frontend/messages/en-GB/home.json",
                    "tracked-catalog-module-mismatch" => "frontend/messages/fr/other.json",
                    "tracked-catalog-package-mismatch" => "other/messages/fr/home.json",
                    _ => "frontend/messages/fr/home.json",
                };
                let translated = match scope {
                    "tracked-same-translation" => r#"{ "title" : "Home" }"#,
                    "tracked-catalog-key-mismatch" => r#"{"heading":"Accueil"}"#,
                    _ => r#"{"title":"Accueil"}"#,
                };
                for (relative, contents) in [(first, r#"{"title":"Home"}"#), (second, translated)] {
                    if relative == second && scope == "tracked-unproved-conventional" {
                        continue;
                    }
                    let file = root.join(relative);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, contents).unwrap();
                    git(root, &["add", "--", relative]);
                }
                git(root, &["commit", "-qm", "incomplete locale evidence"]);
                git(root, &["push", "-q", "origin", "feature"]);
            }
            "tracked-message-envelope"
            | "tracked-non-catalog"
            | "tracked-catalog-credentials"
            | "tracked-catalog-inbox"
            | "tracked-catalog-nested"
            | "tracked-catalog-duplicate"
            | "tracked-catalog-private"
            | "tracked-catalog-private-root"
            | "tracked-catalog-protected-root"
            | "tracked-catalog-secret-segment"
            | "tracked-catalog-inbox-segment"
            | "tracked-catalog-hidden-root"
            | "tracked-catalog-credential-case"
            | "tracked-catalog-messages-case"
            | "tracked-forged-catalog"
            | "tracked-false-locale"
            | "tracked-false-route"
            | "tracked-comment-route"
            | "tracked-text-route"
            | "tracked-comment-style"
            | "tracked-unrelated-package"
            | "tracked-unrelated-style"
            | "tracked-nested-messages"
            | "tracked-credential-in-locale-file"
            | "tracked-nested-locale-file"
            | "tracked-non-locale-file"
            | "oversized-locale-catalog"
            | "masked-locale-catalog" => {
                let (relative, contents) = match scope {
                    "tracked-message-envelope" => (
                        "frontend/messages/en/home.json",
                        r#"{"sender":"Alice","body":"fixture-secret-never-returned"}"#,
                    ),
                    "tracked-non-catalog" => (
                        "frontend/messages/en/home.json",
                        "fixture-secret-never-returned",
                    ),
                    "tracked-catalog-credentials" => (
                        "frontend/messages/en/home.json",
                        r#"{"token":"fixture-secret-never-returned"}"#,
                    ),
                    "tracked-catalog-inbox" => {
                        ("frontend/messages/en/inbox.json", r#"{"title":"Private"}"#)
                    }
                    "tracked-catalog-nested" => (
                        "frontend/messages/en/home.json",
                        r#"{"title":{"body":"Private"}}"#,
                    ),
                    "tracked-catalog-duplicate" => (
                        "frontend/messages/en/home.json",
                        r#"{"title":"Private","title":"Home"}"#,
                    ),
                    "tracked-catalog-private" => (
                        "private/frontend/messages/en/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-catalog-private-root" => (
                        "A/Private-State/frontend/messages/en/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-catalog-protected-root" => (
                        "A/Sessions/frontend/messages/en/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-catalog-secret-segment" => (
                        "frontend/messages/en/home.json",
                        r#"{"app.access-ToKen":"fixture-secret-never-returned"}"#,
                    ),
                    "tracked-catalog-inbox-segment" => (
                        "frontend/messages/en/accounts-InBox.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-catalog-hidden-root" => (
                        "A/.ENV.production/frontend/messages/en/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-catalog-credential-case" => {
                        ("frontend/messages/en/AUTH.json", r#"{"title":"Private"}"#)
                    }
                    "tracked-catalog-messages-case" => (
                        "A/MESSAGES/frontend/messages/en/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-comment-route" => (
                        "office/app/messages/page.tsx",
                        "/*\nexport default function Page() { return null; }\n*/\n",
                    ),
                    "tracked-text-route" => (
                        "office/app/messages/page.tsx",
                        "const text = `\nexport default function Page() { return null; }\n`;\n",
                    ),
                    "tracked-comment-style" => {
                        ("office/app/messages/page.css", "/* main { color: red; } */")
                    }
                    "tracked-unrelated-package" => {
                        ("vault/messages/en/home.json", r#"{"title":"Private"}"#)
                    }
                    "tracked-unrelated-style" => (
                        "office/app/other/messages/records.css",
                        "main { display: block; }",
                    ),
                    "tracked-forged-catalog" => {
                        ("unrelated/messages/en/home.json", r#"{"title":"Private"}"#)
                    }
                    "tracked-false-locale" => (
                        "frontend/messages/inbox/home.json",
                        r#"{"title":"Private"}"#,
                    ),
                    "tracked-false-route" => (
                        "frontend/src/app/messages/page.tsx",
                        "fixture-secret-never-returned",
                    ),
                    "tracked-nested-messages" => (
                        "frontend/app/messages/messages/page.tsx",
                        "export default function Page() { return null; }",
                    ),
                    "tracked-credential-in-locale-file" => {
                        ("locales/messages/en.json", r#"{"token":"fixture-only"}"#)
                    }
                    "tracked-nested-locale-file" => (
                        "locales/messages/en.json",
                        r#"{"app.title":{"nested":"x"}}"#,
                    ),
                    "tracked-non-locale-file" => {
                        ("locales/messages/inbox.json", r#"{"app.title":"Private"}"#)
                    }
                    _ => (
                        "locales/messages/en.json",
                        r#"{"app.title":"Circuit viewer"}"#,
                    ),
                };
                let file = fixture.checkout.join(relative);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                if relative.starts_with("frontend/messages/") {
                    // Isolate the invalid catalog from missing route evidence.
                    let route = fixture.checkout.join("frontend/app/messages/page.tsx");
                    fs::create_dir_all(route.parent().unwrap()).unwrap();
                    fs::write(route, "export default function Page() { return null; }").unwrap();
                    git(&fixture.checkout, &["add", "--", "frontend/app"]);
                }
                if matches!(
                    scope,
                    "tracked-comment-style"
                        | "tracked-unrelated-package"
                        | "tracked-unrelated-style"
                ) {
                    let route = fixture.checkout.join("office/app/messages/page.tsx");
                    fs::create_dir_all(route.parent().unwrap()).unwrap();
                    fs::write(route, "export default function Page() { return null; }").unwrap();
                    git(&fixture.checkout, &["add", "--", "office"]);
                }
                if scope == "oversized-locale-catalog" {
                    let oversized = serde_json::json!({"app.title": "x".repeat(1024 * 1024)});
                    fs::write(&file, oversized.to_string()).unwrap();
                } else {
                    fs::write(&file, contents).unwrap();
                }
                git(&fixture.checkout, &["add", "--", relative]);
                git(
                    &fixture.checkout,
                    &["commit", "-qm", "catalog control fixture"],
                );
                git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
                if scope == "masked-locale-catalog" {
                    git(
                        &fixture.checkout,
                        &["update-index", "--skip-worktree", "--", relative],
                    );
                    fs::write(file, "private working bytes").unwrap();
                }
            }
            "tracked-private-messages"
            | "untracked-file-in-message-route"
            | "masked-message-route-missing"
            | "unpublished-route"
            | "masked-message-route-change" => {
                let path = if scope == "tracked-private-messages" {
                    "private/messages/inbox.json"
                } else {
                    "frontend/src/app/messages/page.tsx"
                };
                let file = fixture.checkout.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                let contents = if scope == "tracked-private-messages" {
                    "tracked fixture"
                } else {
                    "export default function Page() { return null; }"
                };
                fs::write(&file, contents).unwrap();
                git(&fixture.checkout, &["add", "--", path]);
                if scope == "masked-message-route-missing" {
                    let catalog = fixture.checkout.join("frontend/messages/en/home.json");
                    fs::create_dir_all(catalog.parent().unwrap()).unwrap();
                    fs::write(catalog, r#"{"title":"Home"}"#).unwrap();
                    git(&fixture.checkout, &["add", "--", "frontend/messages"]);
                }
                git(
                    &fixture.checkout,
                    &["commit", "-qm", "tracked messages fixture"],
                );
                if scope != "unpublished-route" {
                    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
                }
                if scope == "untracked-file-in-message-route" {
                    fs::write(
                        file.with_file_name("inbox.json"),
                        "fixture-secret-never-returned",
                    )
                    .unwrap();
                }
                if matches!(
                    scope,
                    "masked-message-route-change" | "masked-message-route-missing"
                ) {
                    git(
                        &fixture.checkout,
                        &["update-index", "--skip-worktree", "--", path],
                    );
                    if scope == "masked-message-route-missing" {
                        fs::remove_file(file).unwrap();
                    } else {
                        fs::write(file, "fixture-secret-never-returned").unwrap();
                    }
                }
            }
            "nested" => {
                let nested = fixture.checkout.join("nested");
                fs::create_dir(&nested).unwrap();
                git(&nested, &["init", "-q"]);
            }
            "locked" => {
                git(
                    &fixture.fixture.repository,
                    &["worktree", "lock", fixture.checkout.to_str().unwrap()],
                );
            }
            "retained-evidence" => {
                let logs = fixture
                    .checkout
                    .join(".devcoordinator/test/logs/runs/retained");
                fs::create_dir_all(&logs).unwrap();
                fs::write(logs.join("stdout.log"), "retained fixture evidence").unwrap();
            }
            _ => {
                fixture.fixture.database.call(|connection|{connection.execute("UPDATE project_checkouts SET protected_role='primary' WHERE worktree_id='feature-checkout'",[])?;Ok(())}).unwrap();
            }
        }
        let plan = fixture.plan();
        assert!(!plan.blockers.is_empty(), "{scope}");
        let approval = fixture.service.checkout_remove_approve(
            removal::Approve {
                project_id: "product".into(),
                plan_id: plan.plan_id.clone(),
                fingerprint: plan.fingerprint.clone(),
                idempotency_key: "cannot-waive-protection".into(),
                consent_decision_id: None,
            },
            &administrator(),
        );
        assert_eq!(
            approval.unwrap_err().message,
            "plan_has_blockers",
            "{scope}"
        );
        assert!(fixture.checkout.exists());
        let encoded = serde_json::to_string(&plan).unwrap();
        assert!(!encoded.contains("fixture-secret-never-returned"));
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn cancelled_cleanup_and_recreated_directory_never_issue_verified_removal() {
    let fixture = CheckoutFixture::new();
    let plan = fixture.plan();
    let queued = fixture
        .service
        .checkout_remove_start(fixture.start(&plan, None), &caller())
        .unwrap();
    // A caller missing the start reply can identify this cleanup before
    // any item receipt exists. The review job has the same plan ID.
    let history = fixture
        .storage
        .history(storage_api::HistoryRequest::default())
        .unwrap();
    let matches = history
        .jobs
        .iter()
        .filter(|job| {
            job.kind == "cleanup"
                && job.actor == caller().actor()
                && job.plan_id.as_ref() == Some(&plan.plan_id)
        })
        .collect::<Vec<_>>();
    assert_eq!(matches.len(), 1);
    assert!(matches[0].receipts.is_empty());
    assert_eq!(matches[0].job_id, queued.job.job_id);
    let reference = removal::JobReference {
        project_id: plan.project_id.clone(),
        job_id: matches[0].job_id.clone(),
    };
    let found = fixture
        .service
        .checkout_remove_job(reference.clone(), &caller())
        .unwrap();
    assert_eq!(found.job.job_id, queued.job.job_id);
    assert!(matches!(found.job.state, storage_api::JobState::Queued));
    let cancelled = fixture
        .service
        .checkout_remove_cancel(reference, &caller())
        .unwrap();
    assert_eq!(cancelled.job.job_id, queued.job.job_id);
    assert!(!cancelled.targets[0].fully_removed);
    fixture
        .storage
        .execute_queued_job_for_fixture(&queued.job.job_id)
        .unwrap();
    let result = fixture
        .service
        .checkout_remove_job(
            removal::JobReference {
                project_id: "product".into(),
                job_id: queued.job.job_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert!(!result.targets[0].fully_removed);
    assert!(fixture.checkout.exists());
    assert!(
        fixture
            .service
            .verified_checkout_removal("product", &queued.job.job_id, "feature-checkout")
            .is_err()
    );

    let completed = CheckoutFixture::new();
    let plan = completed.plan();
    let result = completed.execute(completed.start(&plan, None));
    // A detached registration still owns this exact path. A check for branch
    // users alone cannot establish that the reviewed checkout is absent.
    let path = completed.checkout.to_str().unwrap();
    let root = &completed.fixture.repository;
    // Keep the new registration beyond the generic process output limit.
    // Run each Git command as the registered non-root fixture owner.
    let staging = completed.fixture._temporary.path().join("alpha");
    let long = (0..19).fold(staging, |dir, _| dir.join("w".repeat(180)));
    fs::create_dir_all(&long).unwrap();
    for index in 0..20 {
        let sibling = long.join(format!("checkout-{index}"));
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                "--no-checkout",
                sibling.to_str().unwrap(),
            ],
        );
    }
    git(root, &["worktree", "add", "-q", "--detach", path]);
    fs::remove_dir_all(&completed.checkout).unwrap();
    let roster = git(root, &["worktree", "list", "--porcelain", "-z"]);
    assert!(
        roster.find(&format!("worktree {path}\0")).unwrap() > crate::repository::PROCESS_OUTPUT_CAP
    );
    assert!(
        completed
            .service
            .verified_checkout_removal("product", &result.job.job_id, "feature-checkout")
            .is_err(),
        "a recreated Git registration must withhold branch retirement proof"
    );
    git(root, &["worktree", "remove", "--", path]);
    assert!(
        completed
            .service
            .verified_checkout_removal("product", &result.job.job_id, "feature-checkout")
            .is_ok()
    );
    fs::create_dir(&completed.checkout).unwrap();
    fs::write(completed.checkout.join("replacement"), "new work").unwrap();
    assert!(
        completed
            .service
            .verified_checkout_removal("product", &result.job.job_id, "feature-checkout")
            .is_err()
    );
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn independent_clone_review_includes_every_local_ref_and_every_stash_entry() {
    let fixture = CheckoutFixture::new();
    let clone = fixture.fixture._temporary.path().join("independent-clone");
    let remote = fixture.fixture._temporary.path().join("remote.git");
    git(
        &fixture.fixture.repository,
        &[
            "clone",
            "-q",
            "--no-hardlinks",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["switch", "-q", "feature"]);
    git(&clone, &["switch", "-q", "-c", "hidden-local"]);
    fs::write(clone.join("unpublished.txt"), "unique committed work\n").unwrap();
    git(&clone, &["add", "unpublished.txt"]);
    git(&clone, &["commit", "-qm", "unpublished extra ref"]);
    git(&clone, &["switch", "-q", "feature"]);
    for value in ["first stash\n", "second stash\n"] {
        fs::write(clone.join("source.txt"), value).unwrap();
        git(&clone, &["stash", "push", "-q"]);
    }
    // Published, unrelated roots exercise multiple bounded ancestry probes. The
    // remote-only tip is advertised but its object is absent from this clone.
    let tree = git(&clone, &["rev-parse", "HEAD^{tree}"]);
    for number in 0..36 {
        let name = format!("ancestry-{number:02}");
        let commit = git(&clone, &["commit-tree", &tree, "-m", &name]);
        git(&clone, &["tag", &name, &commit]);
    }
    let parent = git(&clone, &["commit-tree", &tree, "-m", "local parent"]);
    let descendant = git(
        &clone,
        &["commit-tree", &tree, "-p", &parent, "-m", "published child"],
    );
    git(&clone, &["tag", "local-parent", &parent]);
    git(&clone, &["tag", "ancestry-child", &descendant]);
    git(
        &clone,
        &[
            "push",
            "-q",
            "origin",
            "refs/tags/ancestry-*:refs/tags/ancestry-*",
        ],
    );
    for number in 0..64 {
        let name = format!("refs/tags/zzz-remote-only-{number:02}");
        let missing = git(&remote, &["commit-tree", &tree, "-m", &name]);
        git(&remote, &["update-ref", &name, &missing]);
    }
    let blob = git(&clone, &["rev-parse", "HEAD:source.txt"]);
    git(&clone, &["tag", "local-blob", &blob]);
    fixture.fixture.database.transaction(|connection| {
        connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('clone',$1,'Clone','t',$2,'t')",params![clone.to_string_lossy().into_owned(),caller().uid])?;
        connection.execute_batch("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES('product','project-alpha','clone');")?;
        connection.execute("UPDATE project_checkouts SET physical_repository_id='clone',absolute_path=$1,role='clone' WHERE worktree_id='feature-checkout'",[clone.to_string_lossy().into_owned()])?;
        Ok(())
    }).unwrap();
    let review = queued_review(&fixture, "batched-ancestry");
    let job = &review.job.job_id;
    fixture
        .storage
        .begin_checkout_review_for_fixture(job)
        .unwrap();
    let mut cursor = None;
    let mut steps = 0;
    let mut history_steps = 0;
    let mut last_commands = 0;
    loop {
        let budget = crate::storage::native::CheckoutReviewBudget {
            bytes: 256 * 1024,
            git_operations: 1,
            entries: 512,
            elapsed: std::time::Duration::from_millis(100),
        };
        steps += 1;
        assert!(
            steps <= 400,
            "pairwise ancestry exhausted the maintenance budget"
        );
        if fixture
            .storage
            .execute_checkout_review_step(job, &mut cursor, budget)
            .unwrap()
        {
            break;
        }
        let progress = fixture.storage.checkout_review(job).unwrap().1.progress;
        assert!(progress.git_commands >= last_commands);
        if progress.phase.as_deref() == Some("git_history")
            && progress.git_commands > last_commands
            && progress.entries_hashed == 0
        {
            history_steps += 1;
        }
        last_commands = progress.git_commands;
    }
    assert!(
        history_steps > 1,
        "Git checks must report progress before walking checkout contents"
    );
    eprintln!("Completed the multi-root checkout review in {steps} maintenance steps");
    let plan = fixture
        .service
        .checkout_remove_plan_status(
            removal::JobReference {
                project_id: "product".into(),
                job_id: job.clone(),
            },
            &caller(),
        )
        .unwrap()
        .expect_plan("multi-root review");
    let target = &plan.targets[0];
    assert!(
        target
            .unpublished_refs
            .contains(&"refs/tags/local-blob".into())
    );
    assert!(
        !target
            .unpublished_refs
            .contains(&"refs/tags/local-parent".into())
    );
    assert!(
        !target
            .unpublished_refs
            .iter()
            .any(|name| name.starts_with("refs/tags/ancestry-"))
    );
    assert!(target.independent_clone);
    assert_eq!(target.stash_entries, 2);
    assert_eq!(
        target.local_refs,
        git(&clone, &["for-each-ref", "--format=%(refname)", "refs/"])
            .lines()
            .count() as u64
    );
    assert!(!target.remote_recoverable);
    assert!(
        target
            .unpublished_refs
            .iter()
            .any(|name| name == "refs/heads/hidden-local")
    );
    assert!(
        target
            .unpublished_refs
            .iter()
            .any(|name| name == "stash@{0}")
    );
    assert!(
        target
            .unpublished_refs
            .iter()
            .any(|name| name == "stash@{1}")
    );
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &caller())
            .is_err()
    );
    let approval = fixture.approve(&plan);
    let result = fixture.execute(fixture.start(&plan, Some(approval.receipt_id)));
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
    assert!(!clone.exists());
    assert!(fixture.checkout.exists());
    assert!(fixture.fixture.repository.exists());
    let clean = CheckoutFixture::new();
    let clean_clone = independent_history_clone(&clean, "clean-preserved");
    enlarge_reflog_message(&clean_clone.join(".git/logs/HEAD"));
    assert!(
        git(
            &clean_clone,
            &["reflog", "show", "--all", "--format=%H%x00%gD%x00%gs"]
        )
        .len()
            > 64 * 1024
    );
    // The historical clone was registered by root. The exact archived merge
    // and both directories' physical owner must agree before the review runs Git.
    let set = |statement: &str| {
        clean
            .fixture
            .database
            .transaction(|connection| {
                connection.execute_batch(statement)?;
                Ok(())
            })
            .unwrap()
    };
    clean.fixture.database.transaction(|connection| {
        connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('feature-checkout','clone',$1,'t','t')",[clean_clone.to_string_lossy().into_owned()])?;
        connection.execute_batch("UPDATE repositories SET registered_by_uid=0 WHERE repository_id='clone'")?;
        Ok(())
    }).unwrap();
    let assert_unverified = || {
        let review = clean.reviewed_checkout();
        assert_eq!(
            review.job.error_code.as_deref(),
            Some("git_execution_owner_unverified")
        );
        assert!(review.plan.is_none() && clean_clone.is_dir());
    };
    assert_unverified();
    set("UPDATE repositories SET archived_at='t' WHERE repository_id='clone'");
    assert_unverified();
    set(
        "UPDATE repositories SET merged_into_repository_id='project-alpha' WHERE repository_id='clone'",
    );
    set("UPDATE repositories SET registered_by_uid=0 WHERE repository_id='project-alpha'");
    assert_unverified();
    let set_logical_owner = |uid: u32| {
        clean.fixture.database.transaction(|connection| {
        connection.execute("UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",[uid])?;
        Ok(())
    }).unwrap()
    };
    set_logical_owner(caller().uid.checked_add(1).unwrap());
    assert_unverified();
    set_logical_owner(caller().uid);
    set("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES('other','Other','other','t','t','fixture');
         INSERT INTO project_sources(project_id,repository_id,name) VALUES('other','project-alpha','Other source');
         INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES('other','project-alpha','clone')");
    assert_unverified();
    set("DELETE FROM project_repository_memberships WHERE project_id='other'");
    let clean_plan = clean.plan();
    assert!(clean_plan.ready, "{clean_plan:?}");
    assert!(clean_plan.targets[0].reflog_entries > 0);
    assert!(clean_plan.targets[0].unpreserved_git_history.is_empty());
    assert!(clean.execute(clean.start(&clean_plan, None)).targets[0].fully_removed);
    assert!(!clean_clone.exists());

    let history = CheckoutFixture::new();
    let clone = independent_history_clone(&history, "amended-history");
    fs::write(clone.join("source.txt"), "unpublished old content\n").unwrap();
    git(&clone, &["add", "source.txt"]);
    git(&clone, &["commit", "-qm", "unpublished old draft"]);
    let old = git(&clone, &["rev-parse", "HEAD"]);
    fs::write(clone.join("source.txt"), "published amended content\n").unwrap();
    git(&clone, &["add", "source.txt"]);
    git(&clone, &["commit", "--amend", "--no-edit", "-q"]);
    git(&clone, &["push", "-q", "origin", "feature"]);
    assert!(git(&clone, &["--no-optional-locks", "status", "--porcelain=v1"]).is_empty());
    let reflog = history.plan();
    assert!(
        reflog.targets[0]
            .unpreserved_git_history
            .contains(&format!("commit:{old}"))
    );
    assert!(
        reflog.targets[0]
            .possible_data_loss
            .iter()
            .any(|reason| reason == "unpreserved_local_history")
    );
    assert!(reflog.requires_approval && !reflog.ready && reflog.blockers.is_empty());
    history.assert_rejected(history.start(&reflog, None));
    git(&clone, &["reflog", "expire", "--expire=now", "--all"]);
    let dangling = history.plan();
    assert_eq!(dangling.targets[0].reflog_entries, 0);
    assert!(
        dangling.targets[0]
            .unpreserved_git_history
            .contains(&format!("commit:{old}"))
    );
    let approval = history.approve(&dangling);
    let blob_path = history
        .fixture
        ._temporary
        .path()
        .join("new-unreferenced-blob");
    fs::write(&blob_path, "new object after exact approval\n").unwrap();
    git(&clone, &["hash-object", "-w", blob_path.to_str().unwrap()]);
    history.assert_rejected(history.start(&dangling, Some(approval.receipt_id)));
    assert!(clone.exists());
    let fresh = history.plan();
    let approval = history.approve(&fresh);
    assert!(
        history
            .execute(history.start(&fresh, Some(approval.receipt_id)))
            .targets[0]
            .fully_removed
    );
    assert!(!clone.exists() && history.fixture.repository.exists() && history.checkout.exists());

    let corrupt = CheckoutFixture::new();
    let clone = independent_history_clone(&corrupt, "corrupt-objects");
    let invalid = clone.join(".git/objects/aa");
    fs::create_dir_all(&invalid).unwrap();
    fs::write(
        invalid.join("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        "invalid compressed Git object\n",
    )
    .unwrap();
    own_fixture_tree(corrupt.fixture._temporary.path());
    let review = corrupt.review(
        removal::Plan {
            atomic: None,
            project_id: "product".into(),
            idempotency_key: "corrupt-native-object-review".into(),
            expected_project_revision: 1,
            targets: vec![removal::Target {
                retained_ignored_copy: None,
                worktree_id: "feature-checkout".into(),
                expected_revision: 1,
            }],
            include_absolute_paths: false,
        },
        &caller(),
    );
    assert!(matches!(review.job.state, storage_api::JobState::Failed));
    assert!(review.plan.is_none());
    assert!(clone.exists());
}

fn independent_history_clone(fixture: &CheckoutFixture, name: &str) -> PathBuf {
    let clone = fixture.fixture._temporary.path().join(name);
    let remote = fixture.fixture._temporary.path().join("remote.git");
    git(
        &fixture.fixture.repository,
        &[
            "clone",
            "-q",
            "--no-hardlinks",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["switch", "-q", "feature"]);
    fixture.fixture.database.transaction(|connection| {
        connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('clone',$1,'History clone','t',$2,'t')",params![clone.to_string_lossy().into_owned(),caller().uid])?;
        connection.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES('product','project-alpha','clone')",[])?;
        connection.execute("UPDATE project_checkouts SET physical_repository_id='clone',absolute_path=$1,role='clone' WHERE worktree_id='feature-checkout'",[clone.to_string_lossy().into_owned()])?;
        Ok(())
    }).unwrap();
    clone
}

fn add_second_checkout(fixture: &CheckoutFixture) -> PathBuf {
    add_sibling(fixture, "second-feature", "feature-two", "second-checkout")
}

fn add_sibling(fixture: &CheckoutFixture, name: &str, branch: &str, id: &str) -> PathBuf {
    let second = fixture.fixture._temporary.path().join(name);
    git(
        &fixture.fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            second.to_str().unwrap(),
        ],
    );
    git(&second, &["push", "-q", "-u", "origin", branch]);
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO project_checkouts(project_id,repository_id,physical_repository_id,worktree_id,absolute_path,role,branch_name,head,dirty,exists_on_disk,lifecycle,revision,record_json,updated_at,updated_by) VALUES('product','project-alpha','project-alpha',$3,$1,'worktree',$4,$2,false,true,'active',1,'{}','t','fixture')",params![second.to_string_lossy().into_owned(),git(&second,&["rev-parse","HEAD"]),id,branch])?;Ok(())
    }).unwrap();
    second
}

#[track_caller]
fn review_siblings(fixture: &CheckoutFixture) -> removal::RemovalPlan {
    review_group(fixture, &["feature-checkout", "second-checkout"])
}

#[track_caller]
fn review_group(fixture: &CheckoutFixture, ids: &[&str]) -> removal::RemovalPlan {
    fixture
        .review(
            removal::Plan {
                atomic: None,
                project_id: "product".into(),
                idempotency_key: format!(
                    "fixture-review-{}",
                    REVIEW_KEY.fetch_add(1, Ordering::Relaxed)
                ),
                expected_project_revision: 1,
                targets: ids
                    .iter()
                    .map(|id| removal::Target {
                        retained_ignored_copy: None,
                        worktree_id: (*id).into(),
                        expected_revision: 1,
                    })
                    .collect(),
                include_absolute_paths: false,
            },
            &caller(),
        )
        .expect_plan("checkout group")
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn reviewed_sibling_worktrees_are_removed_by_the_same_job() {
    for count in [2, 3, 7] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        let mut paths = vec![fixture.checkout.clone(), second];
        let plan = if count > 2 {
            // In the three-copy case, remove the last Git entry, then the
            // first and middle. Repeat that prefix in a larger batch.
            paths.push(add_sibling(
                &fixture,
                "alpha-third",
                "feature-three",
                "third-checkout",
            ));
            let mut ids = vec!["second-checkout", "third-checkout", "feature-checkout"];
            for id in ["fourth", "fifth", "sixth", "seventh"]
                .into_iter()
                .take(count - 3)
            {
                paths.push(add_sibling(&fixture, id, id, id));
                ids.push(id);
            }
            review_group(&fixture, &ids)
        } else {
            review_siblings(&fixture)
        };
        assert!(plan.ready, "{:?}", plan);
        if count == 2 {
            validate_legacy_first_target(&fixture, &plan).unwrap();
        } else if count == 7 {
            // Also cover movement of the matching origin and tracking refs
            // before a local batch is rechecked after a delay.
            let root = &fixture.fixture.repository;
            git(root, &["commit", "--allow-empty", "-qm", "later main"]);
            git(root, &["push", "-q", "origin", "main"]);
            fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
        }
        let result = fixture.execute(fixture.start(&plan, None));
        assert!(
            matches!(result.job.state, storage_api::JobState::Completed),
            "{:?}",
            result.job
        );
        assert_eq!(result.targets.len(), paths.len());
        assert!(result.targets.iter().all(|target| target.fully_removed));
        assert!(paths.iter().all(|path| !path.exists()));
        let retained = git(
            &fixture.fixture.repository,
            &["worktree", "list", "--porcelain"],
        );
        assert_eq!(retained.matches("worktree ").count(), 1);
        assert!(fixture.fixture.repository.exists());
        if count == 7 {
            assert!(!result.job.refreshed_plan_ids.is_empty());
            assert_bounded_live_status(&fixture, &result);
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn retained_remote_must_have_provable_ancestry_after_a_concurrent_fetch() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for case in ["missing", "rewind", "dirty", "arriving"] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        let root = &fixture.fixture.repository;
        let outside = fixture.fixture._temporary.path().join("publisher");
        fs::write(second.join("feature.txt"), "preserved\n").unwrap();
        git(&second, &["add", "feature.txt"]);
        git(&second, &["commit", "-qm", "feature tip"]);
        git(&second, &["push", "-q", "origin", "feature-two"]);
        let original = git(&second, &["rev-parse", "HEAD"]);
        fixture
            .fixture
            .database
            .call(|c| {
                c.execute(
                    "UPDATE project_checkouts SET head=$1 WHERE worktree_id='second-checkout'",
                    [&original],
                )?;
                Ok(())
            })
            .unwrap();
        git(root, &["merge", "--squash", "feature-two"]);
        git(root, &["commit", "-qm", "squash integration"]);
        git(root, &["push", "-q", "origin", "main"]);
        let merge = git(root, &["rev-parse", "HEAD"]);
        record_squash_proof(&fixture, "feature-two", &original, &merge);
        let origin = git(root, &["remote", "get-url", "origin"]);
        git(root, &["clone", "-q", &origin, outside.to_str().unwrap()]);
        let plan = review_siblings(&fixture);
        assert!(plan.ready && !plan.requires_approval && !plan.atomic);
        assert!(
            plan.targets
                .iter()
                .any(|target| target.worktree_id == "second-checkout"
                    && target.integration_merge_commit.as_ref() == Some(&merge))
        );
        let fetch = root.clone();
        let selected = second.clone();
        let prior = fixture.checkout.clone();
        CHECKOUT_MUTATION.set(Some((
            "second-checkout",
            CheckoutStep::BeforeGuard,
            Box::new(move || {
                assert!(!prior.exists());
                if case == "rewind" {
                    git(
                        &outside,
                        &["push", "-q", "origin", "+HEAD~:refs/heads/main"],
                    );
                } else {
                    git(
                        &outside,
                        &["commit", "-q", "--allow-empty", "-m", "elsewhere"],
                    );
                    git(&outside, &["push", "-q", "origin", "main"]);
                }
                if matches!(case, "arriving" | "dirty") {
                    // Simulate the independent developer's fetch completing
                    // after the worker observed an unavailable remote tip.
                    CHECKOUT_MUTATION.set(Some((
                        "second-checkout",
                        CheckoutStep::GitObserved,
                        Box::new(move || {
                            git(&fetch, &["fetch", "-q", "origin", "main"]);
                            if case == "dirty" {
                                fs::write(selected.join("draft.txt"), "keep this edit\n").unwrap();
                            }
                        }),
                    )));
                }
            }),
        )));
        let result = fixture.execute(fixture.start(&plan, None));
        assert_mutation_reached(case, &result);
        assert_eq!(result.job.receipts.len(), 2);
        assert!(result.targets[0].fully_removed && result.targets[0].receipt_id.is_some());
        assert!(root.join("source.txt").is_file());
        assert!(fixture.fixture._temporary.path().join("publisher").is_dir());
        if case == "arriving" {
            assert!(result.targets[1].fully_removed, "{:?}", result.job);
            assert!(result.targets[1].receipt_id.is_some());
            assert!(!second.exists());
        } else {
            assert!(second.join("source.txt").is_file());
            assert!(!result.targets[1].fully_removed && result.targets[1].receipt_id.is_none());
            if case == "dirty" {
                assert_eq!(
                    fs::read_to_string(second.join("draft.txt")).unwrap(),
                    "keep this edit\n"
                );
            }
            assert_eq!(
                result.job.receipts[1].code.as_deref(),
                Some("checkout_git_changed")
            );
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn reviewed_batch_rechecks_an_advance_after_the_first_receipt() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for change in ["ordinary", "selected", "new_ref", "after_unlink"] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        let peer = add_sibling(&fixture, "ongoing", "ongoing", "ongoing-checkout");
        let private = PathBuf::from(git(&second, &["rev-parse", "--absolute-git-dir"]));
        assert!(private.starts_with(&fixture.fixture.repository));
        let plan = review_siblings(&fixture);
        assert!(plan.ready && !plan.requires_approval);
        let queued = fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &caller())
            .unwrap();
        let storage = fixture.storage.clone();
        let job_id = queued.job.job_id.clone();
        let first = fixture.checkout.clone();
        let advancing = if change == "selected" {
            second.clone()
        } else {
            peer.clone()
        };
        let earlier = Arc::new(AtomicU64::new(u64::MAX));
        let captured = earlier.clone();
        CHECKOUT_MUTATION.set(Some((
            "second-checkout",
            if change == "after_unlink" {
                CheckoutStep::FilesRemoved
            } else {
                CheckoutStep::FinalCheck
            },
            Box::new(move || {
                let job = storage.job(&job_id).unwrap();
                assert_eq!(job.receipts.len(), 1);
                assert_eq!(job.receipts[0].status, "removed");
                assert!(!first.exists());
                captured.store(job.reclaimed_bytes, Ordering::SeqCst);
                match change {
                    "after_unlink" => {
                        // Fail Git deregistration after the filesystem effect.
                        fs::write(private.join("locked"), "fixture").unwrap();
                        own_fixture_tree(&private);
                    }
                    "new_ref" => {
                        git(&advancing, &["branch", "new-ref"]);
                    }
                    _ => {
                        fs::write(advancing.join("source.txt"), "new work\n").unwrap();
                        git(&advancing, &["commit", "-qam", "continue work"]);
                    }
                }
            }),
        )));
        fixture
            .storage
            .execute_queued_job_for_fixture(&queued.job.job_id)
            .unwrap();
        let result = fixture
            .service
            .checkout_remove_job(
                removal::JobReference {
                    project_id: "product".into(),
                    job_id: queued.job.job_id,
                },
                &caller(),
            )
            .unwrap();
        assert_mutation_reached(change, &result);
        assert!(peer.exists());
        assert_eq!(result.job.receipts.len(), 2);
        assert_eq!(result.job.receipts[0].status, "removed");
        for target in &result.targets {
            let removed = target.worktree_id == "feature-checkout" || change == "ordinary";
            assert_eq!(target.fully_removed, removed, "{change}: {:?}", result.job);
            assert_eq!(target.receipt_id.is_some(), removed);
        }
        let last = &result.job.receipts[1];
        match change {
            "ordinary" => {
                assert!(matches!(result.job.state, storage_api::JobState::Completed));
                assert_eq!(last.status, "removed");
                assert!(!second.exists());
                assert_eq!(
                    fs::read_to_string(peer.join("source.txt")).unwrap(),
                    "new work\n"
                );
            }
            "after_unlink" => {
                assert!(!second.exists());
                assert_eq!(last.status, "partial");
                assert_eq!(last.code.as_deref(), Some("worktree_removal_failed"));
            }
            _ => {
                assert!(matches!(result.job.state, storage_api::JobState::Partial));
                assert_eq!(last.status, "blocked");
                assert_eq!(last.code.as_deref(), Some("checkout_git_changed"));
                assert!(last.removed_at_ms.is_none() && last.space_change.is_none());
                assert_eq!(result.job.reclaimed_bytes, earlier.load(Ordering::SeqCst));
                assert!(second.is_dir());
                if change == "selected" {
                    assert_eq!(
                        fs::read_to_string(second.join("source.txt")).unwrap(),
                        "new work\n"
                    );
                }
            }
        }
    }
}

fn assert_bounded_live_status(fixture: &CheckoutFixture, result: &removal::RemovalJob) {
    use crate::storage::native::WORKTREE_READS;
    let root = &fixture.fixture.repository;
    let other = fixture.fixture._temporary.path().join("unrelated");
    git(root, &["init", "-q", other.to_str().unwrap()]);
    fixture.fixture.database.transaction(|connection| {
        connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('unrelated',$1,'Other','t',$2,'t')", params![other.to_string_lossy().into_owned(), caller().uid])?;
        connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) SELECT 'other-'||n,'unrelated',$1||'/'||n,'t','t' FROM generate_series(1,4096) n", [other.to_string_lossy().into_owned()])?;
        connection.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('outsider','outsider@example.invalid',0,'t','fixture')", [])?;
        Ok(())
    }).unwrap();
    let request = removal::JobReference {
        project_id: "product".into(),
        job_id: result.job.job_id.clone(),
    };
    let outsider = Caller {
        identity: Some("outsider@example.invalid".into()),
        ..administrator()
    };
    WORKTREE_READS.set(Some(Vec::new()));
    assert_eq!(
        fixture
            .service
            .checkout_remove_job(request.clone(), &outsider)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    let other_project = removal::JobReference {
        project_id: "other".into(),
        ..request.clone()
    };
    assert!(
        fixture
            .service
            .checkout_remove_job(other_project, &caller())
            .is_err()
    );
    assert!(WORKTREE_READS.take().unwrap().is_empty());

    let poll = || {
        WORKTREE_READS.set(Some(Vec::new()));
        let started = std::time::Instant::now();
        let status = fixture
            .service
            .checkout_remove_job(request.clone(), &caller())
            .unwrap();
        let reads = WORKTREE_READS.take().unwrap();
        eprintln!(
            "Seven checkout results in {:?} with {} Git list(s)",
            started.elapsed(),
            reads.len()
        );
        assert_eq!(reads.len(), 1, "one fresh Git list per affected repository");
        assert_eq!(&reads[0], root);
        assert_eq!(status.targets.len(), 7);
        status
    };
    assert!(poll().targets.iter().all(|target| target.fully_removed));

    // Re-register the same path without a branch, then remove the files alone.
    // A cached result or a disk-only check would turn this into a false receipt.
    git(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            fixture.checkout.to_str().unwrap(),
        ],
    );
    fs::remove_dir_all(&fixture.checkout).unwrap();
    for target in poll().targets {
        let removed = target.worktree_id != "feature-checkout";
        assert_eq!(target.fully_removed, removed);
        assert_eq!(target.receipt_id.is_some(), removed);
    }
    git(
        root,
        &[
            "worktree",
            "remove",
            "--",
            fixture.checkout.to_str().unwrap(),
        ],
    );
    assert!(poll().targets.iter().all(|target| target.fully_removed));
    fs::create_dir(&fixture.checkout).unwrap();
    for target in poll().targets {
        assert_eq!(
            target.fully_removed,
            target.worktree_id != "feature-checkout"
        );
    }

    // Historical receipts survive a registry edit. No edited checkout can
    // gain a new receipt or be retired by the old status request.
    fixture.fixture.database.transaction(|connection| {
        connection.execute_batch(
            "UPDATE project_checkouts SET exists_on_disk=true,protected_role='deployment' WHERE worktree_id='fourth';
             UPDATE project_checkouts SET physical_repository_id='unrelated',exists_on_disk=true WHERE worktree_id='fifth';
             DELETE FROM project_checkouts WHERE worktree_id='sixth';
             UPDATE project_checkouts SET absolute_path=absolute_path||'-moved',exists_on_disk=true WHERE worktree_id='seventh';"
        )?;
        Ok(())
    }).unwrap();
    let status = poll();
    assert_eq!(status.job.receipts.len(), result.job.receipts.len());
    for target in status.targets {
        let removed = matches!(
            target.worktree_id.as_str(),
            "second-checkout" | "third-checkout"
        );
        assert_eq!(target.fully_removed, removed);
        assert_eq!(target.receipt_id.is_some(), removed);
    }
    fixture.fixture.database.transaction(|connection| {
        assert_eq!(connection.query_row("SELECT count(*) FROM project_events WHERE kind='checkout_removed'", [], |row| row.get::<_,i64>(0))?, 7);
        assert_eq!(connection.query_row("SELECT count(*) FROM project_checkouts WHERE worktree_id IN ('fourth','fifth','seventh') AND exists_on_disk", [], |row| row.get::<_,i64>(0))?, 3);
        connection.execute("UPDATE repositories SET registered_by_uid=0 WHERE repository_id='project-alpha'", [])?;
        Ok(())
    }).unwrap();
    assert_eq!(
        fixture
            .service
            .checkout_remove_job(request.clone(), &caller())
            .unwrap_err()
            .message,
        "git_execution_owner_unverified"
    );
    fixture
        .fixture
        .database
        .transaction(|connection| {
            connection.execute(
                "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",
                [caller().uid],
            )?;
            connection.execute(
                "DELETE FROM storage_artifacts WHERE artifact_id=$1",
                [&result.targets[0].artifact_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        fixture
            .service
            .checkout_remove_job(request, &caller())
            .unwrap_err()
            .message,
        "artifact_not_found"
    );
}

// A pre-upgrade batch used separate single-checkout observations. Recreate
// those raw Git digests, then validate with the complete legacy selection.
fn validate_legacy_first_target(
    fixture: &CheckoutFixture,
    plan: &removal::RemovalPlan,
) -> Result<(), ProtocolError> {
    let stored = fixture.storage.stored_plan(&plan.plan_id).unwrap();
    let mut context = fixture.storage.context().unwrap();
    let mut reviewed = Vec::new();
    for target in stored.checkout_removal.unwrap().targets {
        let (_, mut legacy) = fixture
            .storage
            .backend
            .observe_checkout(&target.binding, target.integration, &context)
            .unwrap();
        assert!(legacy.member.is_none());
        // Old plans contained only the raw Git digest. A fresh single-target
        // observation now supplies a scoped proof that those plans never had.
        legacy.linked_proof = None;
        reviewed.push((legacy.artifact_id.clone(), legacy));
    }
    context.checkout_removals.extend(reviewed);
    fixture
        .storage
        .backend
        .validate(&stored.records[0], &context, &[])
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn reviewed_sibling_is_not_a_recovery_root_for_another_target() {
    let fixture = CheckoutFixture::new();
    let second = add_second_checkout(&fixture);
    let tree = git(&fixture.checkout, &["rev-parse", "HEAD^{tree}"]);
    let old = git(
        &fixture.checkout,
        &["commit-tree", &tree, "-m", "private work"],
    );
    git(&fixture.checkout, &["switch", "-q", "--detach", &old]);
    git(&fixture.checkout, &["switch", "-q", "feature"]);
    git(&second, &["switch", "-q", "--detach", &old]);
    // The second checkout is the only retained HEAD in a single-target review.
    let entry = format!("commit:{old}");
    assert!(
        !fixture.plan().targets[0]
            .unpreserved_git_history
            .contains(&entry)
    );
    let plan = review_siblings(&fixture);
    let first = plan
        .targets
        .iter()
        .find(|t| t.worktree_id == "feature-checkout")
        .unwrap();
    assert!(first.unpreserved_git_history.contains(&entry));
    assert!(
        first
            .possible_data_loss
            .iter()
            .any(|r| r == "unpreserved_local_history")
    );
    assert!(plan.requires_approval && !plan.ready);
    assert_eq!(
        validate_legacy_first_target(&fixture, &plan)
            .unwrap_err()
            .message,
        "checkout_git_changed"
    );
    fixture.assert_rejected(fixture.start(&plan, None));
    assert!(fixture.checkout.exists() && second.exists());
}

// A large roster of attached worktrees with no checkout contents. Use
// the same on-disk registration format as git worktree add --no-checkout
// without spawning hundreds of Git processes through the root driver.
fn large_attached_roster(fixture: &CheckoutFixture) {
    let root = &fixture.fixture.repository;
    let head = git(root, &["rev-parse", "HEAD"]);
    for i in 0..910 {
        let name = format!("retained-{i}");
        let peer = fixture.fixture._temporary.path().join(&name);
        let admin = root.join(".git/worktrees").join(&name);
        fs::create_dir(&peer).unwrap();
        fs::create_dir(&admin).unwrap();
        fs::write(peer.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("gitdir"), format!("{}/.git\n", peer.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::write(admin.join("HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
        fs::write(
            root.join(".git/refs/heads").join(&name),
            format!("{head}\n"),
        )
        .unwrap();
    }
    let listing = git(root, &["worktree", "list", "--porcelain", "-z"]);
    assert_eq!(listing.matches("branch refs/heads/retained-").count(), 910);
    assert!(!listing.contains("prunable"));
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn linked_review_tracks_private_changes_while_unrelated_main_advances() {
    for (scope, changed) in [
        ("single_roster", None),
        ("large_batch", None),
        ("alias", Some("checkout_git_changed")),
        ("single", None),
        ("single", Some("checkout_git_head_changed")),
        ("single", Some("checkout_git_preservation_changed")),
        ("ordinary", None),
        ("atomic", Some("checkout_git_changed")),
        ("loss", Some("checkout_git_changed")),
    ] {
        let fixture = CheckoutFixture::new();
        if matches!(scope, "single_roster" | "large_batch") {
            large_attached_roster(&fixture);
        }
        let review = if scope.starts_with("single") {
            queued_review(&fixture, "linked-history")
        } else {
            let second = add_second_checkout(&fixture);
            // A clone normally carries a symbolic default-branch alias.
            // A push advances its resolved value alongside origin/main.
            git(
                &second,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/main",
                ],
            );
            if scope == "loss" {
                fs::write(second.join("draft"), "pending work").unwrap();
            }
            queued_review_for_targets(
                &fixture,
                "linked-history",
                &["feature-checkout", "second-checkout"],
                Some(scope == "atomic"),
            )
        };
        let job = &review.job.job_id;
        fixture
            .storage
            .begin_checkout_review_for_fixture(job)
            .unwrap();
        let budget = crate::storage::native::CheckoutReviewBudget {
            entries: 1,
            ..Default::default()
        };
        let root = &fixture.fixture.repository;
        let mut cursor = None;
        let mut advanced = false;
        let mut finished = false;
        for _ in 0..256 {
            let step = fixture
                .storage
                .execute_checkout_review_step(job, &mut cursor, budget);
            match step {
                Err(error) if changed.is_some() && advanced => {
                    assert_eq!(Some(error.message.as_str()), changed);
                    assert!(fixture.checkout.is_dir());
                    assert!(fixture.storage.job(job).unwrap().plan_id.is_none());
                    finished = true;
                    break;
                }
                Err(error) => {
                    panic!("{scope}: unrelated main advancement invalidated the review: {error:?}")
                }
                Ok(true) => {
                    assert!(
                        changed.is_none() && advanced,
                        "{scope}: review must reject a changed proof"
                    );
                    let plan = fixture
                        .service
                        .checkout_remove_plan_status(
                            removal::JobReference {
                                project_id: "product".into(),
                                job_id: job.clone(),
                            },
                            &caller(),
                        )
                        .unwrap()
                        .expect_plan(format_args!("{scope} after main advanced"));
                    assert!(plan.ready);
                    // Revalidate the same preservation conditions again at removal.
                    if scope == "single_roster" {
                        let peer = fixture.fixture._temporary.path().join("concurrent");
                        git(&peer, &["commit", "--allow-empty", "-qm", "peer progress"]);
                        git(root, &["worktree", "remove", "--", peer.to_str().unwrap()]);
                    }
                    git(root, &["commit", "--allow-empty", "-qm", "later main"]);
                    git(root, &["push", "-q", "origin", "main"]);
                    let result = fixture.execute(fixture.start(&plan, None));
                    assert!(
                        result.targets.iter().all(|target| target.fully_removed),
                        "{:?}",
                        result.job
                    );
                    assert!(root.is_dir());
                    if matches!(scope, "single_roster" | "large_batch") {
                        assert_eq!(
                            git(root, &["worktree", "list", "--porcelain", "-z"])
                                .matches("branch refs/heads/retained-")
                                .count(),
                            910
                        );
                    }
                    finished = true;
                    break;
                }
                Ok(false) => {}
            }
            if !advanced
                && fixture
                    .storage
                    .checkout_review(job)
                    .unwrap()
                    .1
                    .progress
                    .entries_hashed
                    > 0
            {
                if scope == "alias" {
                    git(
                        root,
                        &[
                            "symbolic-ref",
                            "refs/remotes/origin/HEAD",
                            "refs/remotes/origin/feature",
                        ],
                    );
                } else {
                    git(root, &["commit", "--allow-empty", "-qm", "unrelated main"]);
                    git(root, &["push", "-q", "origin", "main"]);
                }
                if scope == "single_roster" {
                    let peer = fixture.fixture._temporary.path().join("concurrent");
                    git(
                        root,
                        &[
                            "worktree",
                            "add",
                            "-q",
                            "-b",
                            "concurrent",
                            peer.to_str().unwrap(),
                        ],
                    );
                }
                if changed == Some("checkout_git_head_changed") {
                    git(
                        &fixture.checkout,
                        &["commit", "--allow-empty", "-qm", "private feature"],
                    );
                } else if changed == Some("checkout_git_preservation_changed") {
                    // Retain the local tracking ref but remove its actual
                    // remote counterpart after the first observation.
                    git(
                        &fixture.fixture._temporary.path().join("remote.git"),
                        &["update-ref", "-d", "refs/heads/feature"],
                    );
                }
                advanced = true;
            }
        }
        assert!(advanced && finished);
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn disjoint_sibling_does_not_hide_late_private_or_recovery_changes() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for change in [
        "ordinary",
        "locked",
        "recovery",
        "private_admin",
        "draft",
        "atomic",
        "loss",
    ] {
        let fixture = CheckoutFixture::new();
        let root = fixture.fixture.repository.clone();
        let selected = fixture.checkout.clone();
        let remote = fixture.fixture._temporary.path().join("remote.git");
        let sibling = fixture.fixture._temporary.path().join("concurrent");
        let peer = sibling.clone();
        let metadata = PathBuf::from(git(&selected, &["rev-parse", "--absolute-git-dir"]));
        if change == "loss" {
            fs::write(selected.join("draft"), "preserve private work").unwrap();
            own_fixture_tree(fixture.fixture._temporary.path());
        }
        let plan = fixture
            .review(
                removal::Plan {
                    atomic: Some(change == "atomic"),
                    project_id: "product".into(),
                    idempotency_key: format!("late-{change}"),
                    expected_project_revision: 1,
                    targets: vec![removal::Target {
                        retained_ignored_copy: None,
                        worktree_id: "feature-checkout".into(),
                        expected_revision: 1,
                    }],
                    include_absolute_paths: false,
                },
                &caller(),
            )
            .expect_plan(format_args!("{change} before sibling mutation"));
        assert_eq!(plan.requires_approval, change == "loss");
        let approval = plan
            .requires_approval
            .then(|| fixture.approve(&plan).receipt_id);
        CHECKOUT_MUTATION.set(Some((
            "feature-checkout",
            CheckoutStep::FinalCheck,
            Box::new(move || {
                git(
                    &root,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        "concurrent",
                        peer.to_str().unwrap(),
                    ],
                );
                match change {
                    "locked" => {
                        git(&root, &["worktree", "lock", selected.to_str().unwrap()]);
                    }
                    "recovery" => {
                        git(&remote, &["update-ref", "-d", "refs/heads/feature"]);
                    }
                    "private_admin" => {
                        // Same Git path, pointers, reflog, index and HEAD, but a replaced private directory.
                        let old = metadata.with_extension("old");
                        fs::rename(&metadata, &old).unwrap();
                        fs::create_dir(&metadata).unwrap();
                        for child in fs::read_dir(&old).unwrap() {
                            let child = child.unwrap();
                            fs::rename(child.path(), metadata.join(child.file_name())).unwrap();
                        }
                        own_fixture_tree(&metadata);
                    }
                    "draft" => {
                        fs::write(selected.join("draft"), "preserve private work").unwrap();
                    }
                    "ordinary" | "atomic" | "loss" => {}
                    _ => unreachable!(),
                }
            }),
        )));
        let result = fixture.execute(fixture.start(&plan, approval));
        assert_mutation_reached(change, &result);
        assert!(sibling.join("source.txt").is_file());
        assert_eq!(
            result.targets[0].fully_removed,
            change == "ordinary",
            "{change}: {:?}",
            result.job
        );
        if change == "ordinary" {
            assert!(result.targets[0].receipt_id.is_some());
        } else {
            assert!(fixture.checkout.join("source.txt").is_file());
            assert_eq!(result.job.receipts[0].status, "blocked");
            assert!(result.job.receipts[0].removed_at_ms.is_none());
            if matches!(change, "draft" | "loss") {
                assert_eq!(
                    fs::read_to_string(fixture.checkout.join("draft")).unwrap(),
                    "preserve private work"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn reviewed_siblings_still_reject_external_membership_branch_and_archive_changes() {
    for change in [
        "peer_alias_retargeted",
        "missing",
        "extra",
        "locked",
        "branch",
        "archive",
        "peer_locked",
        "peer_detached",
        "peer_replaced",
        "peer_rewind",
        "peer_switched",
        "peer_ref_removed",
        "recovery_lost",
    ] {
        let fixture = CheckoutFixture::new();
        let second = add_second_checkout(&fixture);
        let root = &fixture.fixture.repository;
        let peer = add_sibling(&fixture, "ongoing", "ongoing", "ongoing-checkout");
        let before = git(&peer, &["rev-parse", "HEAD"]);
        match change {
            "peer_alias_retargeted" => {
                git(
                    &peer,
                    &[
                        "symbolic-ref",
                        "refs/remotes/origin/HEAD",
                        "refs/remotes/origin/main",
                    ],
                );
            }
            "peer_detached" => {
                git(&peer, &["switch", "-q", "--detach"]);
            }
            "peer_rewind" => {
                git(&peer, &["commit", "--allow-empty", "-qm", "peer history"]);
            }
            "peer_switched" => {
                git(&peer, &["branch", "other"]);
            }
            "recovery_lost" => {
                git(
                    &second,
                    &["commit", "--allow-empty", "-qm", "selected history"],
                );
                git(&second, &["push", "-q", "origin", "feature-two"]);
            }
            _ => {}
        }
        let archive = second.join("ignored.bin");
        if change == "archive" {
            fs::write(&archive, "reviewed evidence").unwrap();
            own_fixture_tree(fixture.fixture._temporary.path());
        }
        let plan = review_siblings(&fixture);
        let approval = if change == "archive" {
            assert!(plan.requires_approval);
            Some(fixture.approve(&plan).receipt_id)
        } else {
            assert!(plan.ready, "{:?}", plan);
            None
        };
        match change {
            "peer_alias_retargeted" => {
                // Both branches point at the same commit, only the alias changed.
                git(
                    &peer,
                    &[
                        "symbolic-ref",
                        "refs/remotes/origin/HEAD",
                        "refs/remotes/origin/ongoing",
                    ],
                );
            }
            "missing" => {
                git(
                    root,
                    &[
                        "worktree",
                        "remove",
                        "--",
                        fixture.checkout.to_str().unwrap(),
                    ],
                );
            }
            "extra" => {
                let extra = fixture.fixture._temporary.path().join("unreviewed");
                git(
                    root,
                    &["worktree", "add", "-q", "--detach", extra.to_str().unwrap()],
                );
            }
            "locked" => {
                git(root, &["worktree", "lock", second.to_str().unwrap()]);
            }
            "branch" => {
                git(root, &["branch", "unreviewed"]);
            }
            "peer_locked" => {
                git(root, &["worktree", "lock", peer.to_str().unwrap()]);
            }
            "peer_detached" => {
                git(&peer, &["commit", "--allow-empty", "-qm", "detached"]);
            }
            "peer_replaced" => {
                let old = fixture.fixture._temporary.path().join("old-peer");
                fs::rename(&peer, &old).unwrap();
                fs::create_dir(&peer).unwrap();
                fs::copy(old.join(".git"), peer.join(".git")).unwrap();
                own_fixture_tree(&peer);
            }
            "peer_rewind" => {
                git(root, &["update-ref", "refs/heads/ongoing", &before]);
            }
            "peer_switched" => {
                git(&peer, &["switch", "-q", "other"]);
            }
            "peer_ref_removed" => {
                git(root, &["update-ref", "-d", "refs/remotes/origin/ongoing"]);
            }
            "recovery_lost" => {
                git(&peer, &["commit", "--allow-empty", "-qm", "other progress"]);
                git(
                    &fixture.fixture._temporary.path().join("remote.git"),
                    &["update-ref", "-d", "refs/heads/feature-two"],
                );
            }
            "archive" => fs::write(&archive, "new evidence").unwrap(),
            _ => unreachable!(),
        }
        let result = fixture.execute(fixture.start(&plan, approval));
        assert!(second.exists(), "{change}: {:?}", result.job);
        assert!(
            result
                .targets
                .iter()
                .any(|t| t.worktree_id == "second-checkout" && !t.fully_removed)
        );
        if change == "archive" {
            // Approval binds the whole selection. A late change to its loss
            // evidence must hold even the clean sibling before the first unlink.
            assert!(fixture.checkout.join("source.txt").is_file());
            assert_eq!(result.job.receipts.len(), 2);
            assert!(
                result.job.receipts.iter().all(|receipt| {
                    receipt.status == "blocked" && receipt.removed_at_ms.is_none()
                })
            );
            assert_eq!(fs::read_to_string(&archive).unwrap(), "new evidence");
            assert!(
                result
                    .job
                    .receipts
                    .iter()
                    .any(|r| r.code.as_deref() == Some("checkout_contents_changed")),
                "{:?}",
                result.job
            );
        } else {
            assert!(!result.targets.iter().any(|t| t.fully_removed));
            assert!(
                result
                    .job
                    .receipts
                    .iter()
                    .any(|r| r.code.as_deref() == Some("checkout_git_changed")),
                "{change}: {:?}",
                result.job
            );
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn partial_cleanup_and_late_leases_do_not_complete_unremoved_targets() {
    let fixture = CheckoutFixture::new();
    let second = add_second_checkout(&fixture);
    let plan = review_siblings(&fixture);
    assert!(plan.ready, "{:?}", plan);
    let queued = fixture
        .service
        .checkout_remove_start(fixture.start(&plan, None), &caller())
        .unwrap();
    fs::write(
        second.join("late-draft.txt"),
        "work created after cleanup was queued",
    )
    .unwrap();
    fixture
        .storage
        .execute_queued_job_for_fixture(&queued.job.job_id)
        .unwrap();
    let result = fixture
        .service
        .checkout_remove_job(
            removal::JobReference {
                project_id: "product".into(),
                job_id: queued.job.job_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert!(
        matches!(result.job.state, storage_api::JobState::Partial),
        "{:?}",
        result.job
    );
    assert!(
        result
            .targets
            .iter()
            .find(|target| target.worktree_id == "feature-checkout")
            .unwrap()
            .fully_removed
    );
    assert!(
        !result
            .targets
            .iter()
            .find(|target| target.worktree_id == "second-checkout")
            .unwrap()
            .fully_removed
    );
    assert_eq!(
        fs::read_to_string(second.join("late-draft.txt")).unwrap(),
        "work created after cleanup was queued"
    );
    assert!(
        fixture
            .service
            .verified_checkout_removal("product", &queued.job.job_id, "second-checkout")
            .is_err()
    );

    let leased = CheckoutFixture::new();
    let plan = leased.plan();
    let queued = leased
        .service
        .checkout_remove_start(leased.start(&plan, None), &caller())
        .unwrap();
    let artifact = leased.storage.stored_plan(&plan.plan_id).unwrap().records[0]
        .artifact
        .artifact_id
        .clone();
    leased
        .storage
        .lease(
            storage_api::LeaseSet {
                lease_id: None,
                artifact_ids: vec![artifact],
                duration_seconds: 600,
            },
            &caller(),
        )
        .unwrap();
    leased
        .storage
        .execute_queued_job_for_fixture(&queued.job.job_id)
        .unwrap();
    let result = leased
        .service
        .checkout_remove_job(
            removal::JobReference {
                project_id: "product".into(),
                job_id: queued.job.job_id,
            },
            &caller(),
        )
        .unwrap();
    assert!(!result.targets[0].fully_removed);
    assert!(leased.checkout.exists());
}

fn record_squash_proof(fixture: &CheckoutFixture, branch: &str, head: &str, merge: &str) {
    let remote = git(
        &fixture.fixture.repository,
        &["remote", "get-url", "origin"],
    );
    let proof = IntegrationProof {
        branch_name: branch.into(),
        original_head: head.into(),
        merge_commit: merge.into(),
        integration_branch: "main".into(),
        integration_head: merge.into(),
        remote_identity: crate::storage::hash(format!("{remote}\n").as_bytes()),
        verified_at_ms: fixture.now.load(Ordering::SeqCst),
    };
    let value =
        serde_json::json!({"repository_id":"project-alpha","branch_name":branch,"proof":proof});
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO storage_changes(kind,actor,created_at_ms,change_json) VALUES('checkout_integration_verified','fixture',$1,$2)",
            params![fixture.now.load(Ordering::SeqCst) as i64, value.to_string()])?;
        Ok(())
    }).unwrap();
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn squash_proof_preserves_original_feature_tip_and_rejects_postmerge_work() {
    let fixture = CheckoutFixture::new();
    fs::write(fixture.checkout.join("feature.txt"), "squash feature\n").unwrap();
    git(&fixture.checkout, &["add", "feature.txt"]);
    git(&fixture.checkout, &["commit", "-qm", "feature tip"]);
    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
    let original = git(&fixture.checkout, &["rev-parse", "HEAD"]);
    git(
        &fixture.fixture.repository,
        &["merge", "--squash", "feature"],
    );
    git(
        &fixture.fixture.repository,
        &["commit", "-qm", "squash integration"],
    );
    git(
        &fixture.fixture.repository,
        &["push", "-q", "origin", "main"],
    );
    git(
        &fixture.fixture.repository,
        &["push", "-q", "origin", "--delete", "feature"],
    );
    assert!(fixture.plan().requires_approval);
    let merge = git(&fixture.fixture.repository, &["rev-parse", "HEAD"]);
    record_squash_proof(&fixture, "feature", &original, &merge);
    let integrated = fixture.plan();
    assert!(integrated.ready, "{:?}", integrated.targets);
    assert_eq!(
        integrated.targets[0].head.as_deref(),
        Some(original.as_str())
    );
    assert_eq!(
        integrated.targets[0].integration_merge_commit.as_deref(),
        Some(merge.as_str())
    );
    fixture
        .now
        .fetch_add(crate::storage::SAFETY_FRESH_MS + 1, Ordering::SeqCst);
    let later = fixture.plan();
    assert!(
        later.ready,
        "immutable integration mapping still needs fresh remote recoverability: {:?}",
        later
    );
    fs::write(fixture.checkout.join("postmerge.txt"), "later work\n").unwrap();
    git(&fixture.checkout, &["add", "postmerge.txt"]);
    git(&fixture.checkout, &["commit", "-qm", "postmerge commit"]);
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&integrated, None), &caller())
            .is_err()
    );
    let after = fixture.plan();
    assert!(after.requires_approval);
    assert!(after.targets[0].integration_merge_commit.is_none());
    assert!(fixture.checkout.exists());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn expired_approval_recovers_only_the_already_removed_checkout_metadata() {
    let fixture = CheckoutFixture::new();
    fs::write(
        fixture.checkout.join("approved-draft"),
        "approved fixture data loss",
    )
    .unwrap();
    let plan = fixture.plan();
    let approval = fixture.approve(&plan);
    let queued = fixture
        .service
        .checkout_remove_start(fixture.start(&plan, Some(approval.receipt_id)), &caller())
        .unwrap();
    let original = fixture.storage.stored_plan(&plan.plan_id).unwrap().records[0].clone();
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO storage_item_intents(job_id,artifact_id,fingerprint,revision,started_at_ms) VALUES($1,$2,$3,$4,$5)",params![queued.job.job_id,original.artifact.artifact_id,original.fingerprint,original.artifact.revision as i64,fixture.now.load(Ordering::SeqCst) as i64])?;
        Ok(())
    }).unwrap();
    let identity = crate::storage::fs::identity(&fixture.checkout).unwrap();
    crate::storage::fs::remove_tree(&fixture.checkout, identity, true, true).unwrap();
    assert!(
        git(
            &fixture.fixture.repository,
            &["worktree", "list", "--porcelain"]
        )
        .contains(fixture.checkout.to_str().unwrap())
    );
    fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst);
    fixture
        .storage
        .execute_queued_job_for_fixture(&queued.job.job_id)
        .unwrap();
    let result = fixture
        .service
        .checkout_remove_job(
            removal::JobReference {
                project_id: "product".into(),
                job_id: queued.job.job_id,
            },
            &caller(),
        )
        .unwrap();
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
    assert!(
        !git(
            &fixture.fixture.repository,
            &["worktree", "list", "--porcelain"]
        )
        .contains(fixture.checkout.to_str().unwrap())
    );
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn local_agent_approval_retains_the_exact_recorded_human_message_citation() {
    let fixture = CheckoutFixture::new();
    fs::write(fixture.checkout.join("draft"), "approved fixture draft").unwrap();
    let plan = fixture.plan();
    let note=serde_json::json!({"kind":"project_checkout_data_loss_consent","project_id":"product","plan_id":plan.plan_id,"fingerprint":plan.fingerprint,"effect":plan.effect,"user_consent_source":"fixture-chat:human-message-17"}).to_string();
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO decisions(decision_id,repository_id,seq,aspect,title,body,technical_note,created_at,created_by) VALUES('exact-human-consent','project-alpha',2,'data','Remove the local draft','The fixture human approved the exact displayed loss.',$1,'t',$2)",params![note,caller().actor()])?;Ok(())
    }).unwrap();
    let receipt = fixture
        .service
        .checkout_remove_approve(
            removal::Approve {
                project_id: "product".into(),
                plan_id: plan.plan_id.clone(),
                fingerprint: plan.fingerprint.clone(),
                idempotency_key: "cited-exact-loss".into(),
                consent_decision_id: Some("exact-human-consent".into()),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(
        receipt.consent_decision_id.as_deref(),
        Some("exact-human-consent")
    );
    assert_eq!(
        receipt.user_consent_source.as_deref(),
        Some("fixture-chat:human-message-17")
    );
    let result = fixture.execute(fixture.start(&plan, Some(receipt.receipt_id)));
    assert!(result.targets[0].fully_removed);
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn selected_rollback_origins_and_real_processes_must_be_released_before_removal() {
    let fixture = CheckoutFixture::new();
    fixture.fixture.database.transaction(|connection| {
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,previous_generation,created_at,created_by_uid,client,updated_at) VALUES('deployment','project-alpha','w1111111111111111','web','checkout','fixture','{}','stopped',2,1,'t',$1,'fixture','t')",[caller().uid])?;
        for number in [1,2] {
            connection.execute("INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES('deployment',$1,'fixture',0,$2,'fixture','t','current')",params![number,fixture.fixture._temporary.path().join(format!("immutable-{number}")).to_string_lossy().into_owned()])?;
        }
        connection.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('deployment',1,'feature-checkout',$1)",[fixture.checkout.to_string_lossy().into_owned()])?;
        Ok(())
    }).unwrap();
    let plan = fixture.plan();
    assert!(
        plan.targets[0]
            .active_uses
            .iter()
            .any(|reason| reason == "current_or_rollback_deployment")
    );
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&plan, None), &caller())
            .is_err()
    );
    fixture
        .fixture
        .database
        .call(|connection| {
            connection.execute(
                "UPDATE generation_source_origins SET path=$1 WHERE deployment_id='deployment'",
                [fixture.fixture.repository.to_string_lossy().into_owned()],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(fixture.plan().ready);

    struct OwnedProcess(std::process::Child);
    impl Drop for OwnedProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let process = OwnedProcess(
        Command::new("/usr/bin/sleep")
            .arg("60")
            .current_dir(&fixture.checkout)
            .spawn()
            .unwrap(),
    );
    let busy = fixture.plan();
    assert!(
        busy.targets[0]
            .active_uses
            .iter()
            .any(|reason| reason == "active_process")
    );
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&busy, None), &caller())
            .is_err()
    );
    drop(process);
    assert!(fixture.plan().ready);

    #[cfg(target_os = "linux")]
    {
        let source = fixture.checkout.join("source.txt");
        let worker = crate::storage::native::process_tests::Worker::hold(&source);
        let held = fixture.reviewed_checkout();
        drop(worker);
        assert_eq!(
            held.job.error_code.as_deref(),
            Some("process_inventory_incomplete")
        );
        assert!(held.plan.is_none());
        assert_eq!(fs::read_to_string(&source).unwrap(), "preserved source\n");
        assert!(fixture.plan().ready);
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn local_ref_retirement_requires_cleanup_and_compare_and_swap_head() {
    let fixture = CheckoutFixture::new();
    let plan = fixture.plan();
    let result = fixture.execute(fixture.start(&plan, None));
    let proof = fixture
        .service
        .verified_checkout_removal("product", &result.job.job_id, "feature-checkout")
        .unwrap();
    let tree = git(&fixture.fixture.repository, &["rev-parse", "HEAD^{tree}"]);
    let old = git(
        &fixture.fixture.repository,
        &["commit-tree", &tree, "-m", "unpreserved reflog history"],
    );
    git(
        &fixture.fixture.repository,
        &["update-ref", "refs/heads/feature", &old],
    );
    let long_message = "h".repeat(70 * 1024);
    git(
        &fixture.fixture.repository,
        &[
            "update-ref",
            "-m",
            &long_message,
            "refs/heads/feature",
            proof.head_sha(),
        ],
    );
    assert!(
        fs::metadata(
            fixture
                .fixture
                .repository
                .join(".git/logs/refs/heads/feature")
        )
        .unwrap()
        .len()
            > 64 * 1024
    );
    let blocked = fixture
        .service
        .retire_local_checkout_branch("product", "project-alpha", "feature", &proof, &caller())
        .unwrap_err();
    assert!(
        blocked.message.contains("history not preserved"),
        "{blocked:?}"
    );
    assert_eq!(
        git(
            &fixture.fixture.repository,
            &["rev-parse", "refs/heads/feature"]
        ),
        proof.head_sha()
    );
    git(
        &fixture.fixture.repository,
        &["reflog", "delete", "refs/heads/feature@{1}"],
    );
    assert!(
        !git(
            &fixture.fixture.repository,
            &["reflog", "show", "--format=%H", "refs/heads/feature"]
        )
        .lines()
        .any(|oid| oid == old)
    );
    assert!(
        fs::read_to_string(
            fixture
                .fixture
                .repository
                .join(".git/logs/refs/heads/feature")
        )
        .unwrap()
        .contains(&old)
    );
    let blocked = fixture
        .service
        .retire_local_checkout_branch("product", "project-alpha", "feature", &proof, &caller())
        .unwrap_err();
    assert!(
        blocked.message.contains("history not preserved"),
        "{blocked:?}"
    );
    // Existing active work in the canonical main branch now preserves this
    // exact old commit; the product does not create a recovery/archive ref.
    git(
        &fixture.fixture.repository,
        &["update-ref", "refs/heads/main", &old],
    );

    for unavailable_owner in [0_u32, 4_294_967_200] {
        fixture.fixture.database.call(|connection|{connection.execute("UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",[unavailable_owner])?;Ok(())}).unwrap();
        assert!(
            fixture
                .service
                .retire_local_checkout_branch(
                    "product",
                    "project-alpha",
                    "feature",
                    &proof,
                    &caller()
                )
                .is_err()
        );
        assert!(
            !git(
                &fixture.fixture.repository,
                &["rev-parse", "refs/heads/feature"]
            )
            .is_empty()
        );
    }
    fixture
        .fixture
        .database
        .call(|connection| {
            connection.execute(
                "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    git(
        &fixture.fixture.repository,
        &["update-ref", "refs/heads/feature", proof.head_sha()],
    );
    let retired = fixture
        .service
        .retire_local_checkout_branch("product", "project-alpha", "feature", &proof, &caller())
        .unwrap();
    assert!(!retired.receipt_id.is_empty());
    let again = fixture
        .service
        .retire_local_checkout_branch("product", "project-alpha", "feature", &proof, &caller())
        .unwrap();
    assert_eq!(retired.receipt_id, again.receipt_id);
    fs::write(
        fixture.fixture.repository.join("main-change"),
        "another head",
    )
    .unwrap();
    git(&fixture.fixture.repository, &["add", "main-change"]);
    git(&fixture.fixture.repository, &["commit", "-qm", "new head"]);
    let other = git(&fixture.fixture.repository, &["rev-parse", "HEAD"]);
    git(
        &fixture.fixture.repository,
        &["update-ref", "refs/heads/feature", &other],
    );
    assert!(
        fixture
            .service
            .retire_local_checkout_branch("product", "project-alpha", "feature", &proof, &caller())
            .is_err()
    );
    assert_eq!(
        git(
            &fixture.fixture.repository,
            &["rev-parse", "refs/heads/feature"]
        ),
        other
    );
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn approved_reflog_history_is_the_only_unpreserved_branch_loss_allowed() {
    let fixture = CheckoutFixture::new();
    let root = &fixture.fixture.repository;
    let current = git(root, &["rev-parse", "refs/heads/feature"]);
    let tree = git(root, &["rev-parse", "HEAD^{tree}"]);
    let old = git(
        root,
        &["commit-tree", &tree, "-m", "approved intermediate history"],
    );
    git(root, &["update-ref", "refs/heads/feature", &old]);
    git(
        root,
        &[
            "update-ref",
            "-m",
            "restore reviewed head",
            "refs/heads/feature",
            &current,
        ],
    );
    let owner = Some((caller().uid, caller().gid));
    let reference = "refs/heads/feature";
    let blocked =
        super::verify_branch_reflog_preserved(root, owner, reference, &current, &[]).unwrap_err();
    assert!(
        blocked.message.contains("history not preserved"),
        "{blocked:?}"
    );
    super::verify_branch_reflog_preserved(
        root,
        owner,
        reference,
        &current,
        &[format!("commit:{old}")],
    )
    .unwrap();
}

fn queued_review(fixture: &CheckoutFixture, key: &str) -> removal::ReviewJob {
    queued_review_for_targets(fixture, key, &["feature-checkout"], None)
}

fn queued_review_for_targets(
    fixture: &CheckoutFixture,
    key: &str,
    ids: &[&str],
    atomic: Option<bool>,
) -> removal::ReviewJob {
    own_fixture_tree(fixture.fixture._temporary.path());
    fixture
        .service
        .checkout_remove_plan(
            removal::Plan {
                atomic,
                project_id: "product".into(),
                idempotency_key: key.into(),
                expected_project_revision: 1,
                targets: ids
                    .iter()
                    .map(|id| removal::Target {
                        retained_ignored_copy: None,
                        worktree_id: (*id).into(),
                        expected_revision: 1,
                    })
                    .collect(),
                include_absolute_paths: false,
            },
            &caller(),
        )
        .unwrap()
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn pending_review_exact_project_and_source_authorization_precedes_status_and_cancel() {
    let fixture = CheckoutFixture::new();
    let review = queued_review(&fixture, "pending-auth");
    assert!(matches!(review.job.state, storage_api::JobState::Queued));
    assert_eq!(review.job.actor, caller().actor());
    assert_eq!(review.progress.targets_total, 1);
    assert_eq!(review.progress.bytes_hashed, 0);
    assert!(review.plan.is_none());
    assert_eq!(
        queued_review(&fixture, "pending-auth").job.job_id,
        review.job.job_id
    );
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO projects(project_id,name,slug,revision,created_at,updated_at,updated_by) VALUES('different','Different','different',1,'t','t','fixture')",[])?;
        connection.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('outsider','outsider@example.invalid',0,'t','fixture')",[])?;
        Ok(())
    }).unwrap();
    let wrong_project = removal::JobReference {
        project_id: "different".into(),
        job_id: review.job.job_id.clone(),
    };
    assert!(
        fixture
            .service
            .checkout_remove_plan_status(wrong_project.clone(), &administrator())
            .is_err()
    );
    assert!(
        fixture
            .service
            .checkout_remove_plan_cancel(wrong_project, &administrator())
            .is_err()
    );
    let outsider = Caller {
        identity: Some("outsider@example.invalid".into()),
        ..administrator()
    };
    let exact = removal::JobReference {
        project_id: "product".into(),
        job_id: review.job.job_id.clone(),
    };
    assert!(
        fixture
            .service
            .checkout_remove_plan_status(exact.clone(), &outsider)
            .is_err()
    );
    assert!(
        fixture
            .service
            .checkout_remove_plan_cancel(exact.clone(), &outsider)
            .is_err()
    );
    assert!(matches!(
        fixture.storage.job(&review.job.job_id).unwrap().state,
        storage_api::JobState::Queued
    ));
    let cancelled = fixture
        .service
        .checkout_remove_plan_cancel(exact, &caller())
        .unwrap();
    assert!(matches!(
        cancelled.job.state,
        storage_api::JobState::Cancelled
    ));
    assert!(cancelled.plan.is_none());
    assert!(fixture.checkout.exists());
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('operator','operator@example.invalid',0,'t','fixture')",[])?;
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES('operator-access','project-alpha','w1111111111111111','Operator source grant','checkout','fixture','{}','stopped','t',$1,'fixture','t')",[caller().uid])?;
        connection.execute("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('operator','operator-access','operator','t','fixture')",[])?;
        Ok(())
    }).unwrap();
    let operator = Caller {
        identity: Some("operator@example.invalid".into()),
        ..administrator()
    };
    let private_review = fixture
        .service
        .checkout_remove_plan(
            removal::Plan {
                atomic: None,
                project_id: "product".into(),
                idempotency_key: "administrator-absolute-review".into(),
                expected_project_revision: 1,
                targets: vec![removal::Target {
                    retained_ignored_copy: None,
                    worktree_id: "feature-checkout".into(),
                    expected_revision: 1,
                }],
                include_absolute_paths: true,
            },
            &administrator(),
        )
        .unwrap();
    let reference = removal::JobReference {
        project_id: "product".into(),
        job_id: private_review.job.job_id.clone(),
    };
    for completed in [false, true] {
        if completed {
            fixture
                .storage
                .execute_queued_job_for_fixture(&reference.job_id)
                .unwrap();
        }
        assert_eq!(
            fixture
                .service
                .checkout_remove_plan_status(reference.clone(), &operator)
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            fixture
                .service
                .checkout_remove_plan_cancel(reference.clone(), &operator)
                .unwrap_err()
                .code,
            ErrorCode::PermissionDenied
        );
        let observed = fixture
            .service
            .checkout_remove_plan_status(reference.clone(), &administrator())
            .unwrap();
        assert!(if completed {
            matches!(observed.job.state, storage_api::JobState::Completed)
        } else {
            matches!(observed.job.state, storage_api::JobState::Queued)
        });
        if completed {
            assert!(observed.expect_plan("authorized absolute paths").targets[0].path_is_absolute);
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn review_hashing_yields_reports_real_progress_cancels_and_restarts_without_partial_plan() {
    let fixture = CheckoutFixture::new();
    let (staged, committed) = tracked_listing_bytes(&fixture, 1280);
    for bytes in [staged, committed] {
        assert!(bytes > 2 * crate::repository::WORKTREE_LIST_OUTPUT_LIMIT);
        assert!(bytes < crate::repository::GIT_AUDIT_OUTPUT_LIMIT);
    }
    fs::write(
        fixture.checkout.join("ignored.bin"),
        vec![b'x'; 3 * 1024 * 1024],
    )
    .unwrap();
    let review = queued_review(&fixture, "bounded-review");
    assert_eq!(review.progress.phase.as_deref(), Some("queued"));
    assert_eq!(
        review.progress.wait.as_ref().unwrap().reason,
        "worker_dispatch"
    );
    fixture
        .storage
        .begin_checkout_review_for_fixture(&review.job.job_id)
        .unwrap();
    let mut cursor = None;
    let budget = || crate::storage::native::CheckoutReviewBudget {
        bytes: 256 * 1024,
        git_operations: 1,
        entries: 8,
        elapsed: std::time::Duration::from_millis(25),
    };
    let mut previous = 0;
    for _ in 0..512 {
        assert!(
            !fixture
                .storage
                .execute_checkout_review_step(&review.job.job_id, &mut cursor, budget())
                .unwrap()
        );
        let progress = fixture
            .service
            .checkout_remove_plan_status(
                removal::JobReference {
                    project_id: "product".into(),
                    job_id: review.job.job_id.clone(),
                },
                &caller(),
            )
            .unwrap();
        assert!(progress.plan.is_none());
        assert_eq!(progress.progress.targets_done, 0);
        assert!(progress.progress.last_progress_at_ms.is_some());
        assert!(progress.progress.wait.is_none());
        assert!(progress.progress.bytes_hashed >= previous);
        assert!(progress.progress.bytes_hashed - previous <= 256 * 1024);
        previous = progress.progress.bytes_hashed;
        if previous > 512 * 1024 {
            break;
        }
    }
    assert!(
        previous > 512 * 1024,
        "real file content must be incrementally read"
    );
    let cancelled = fixture
        .service
        .checkout_remove_plan_cancel(
            removal::JobReference {
                project_id: "product".into(),
                job_id: review.job.job_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert!(matches!(
        cancelled.job.state,
        storage_api::JobState::Cancelling
    ));
    assert!(
        fixture
            .storage
            .execute_checkout_review_step(&review.job.job_id, &mut cursor, budget())
            .unwrap()
    );
    assert!(fixture.checkout.join("ignored.bin").is_file());
    let plans = fixture
        .fixture
        .database
        .read(|connection| {
            connection
                .query_row("SELECT count(*) FROM storage_plans", [], |row| {
                    row.get::<_, u64>(0)
                })
                .map_err(DatabaseError::from)
        })
        .unwrap();
    assert_eq!(plans, 0, "a cancelled partial proof cannot enable approval");

    let recovered = queued_review(&fixture, "recovered-review");
    fixture
        .storage
        .begin_checkout_review_for_fixture(&recovered.job.job_id)
        .unwrap();
    let mut old_cursor = None;
    for _ in 0..512 {
        assert!(
            !fixture
                .storage
                .execute_checkout_review_step(&recovered.job.job_id, &mut old_cursor, budget())
                .unwrap()
        );
        if fixture
            .storage
            .checkout_review(&recovered.job.job_id)
            .unwrap()
            .1
            .progress
            .bytes_hashed
            > 512 * 1024
        {
            break;
        }
    }
    drop(old_cursor); // Native handles/digests are lost on daemon interruption.
    fs::write(
        fixture.checkout.join("source.txt"),
        "work changed while review was interrupted\n",
    )
    .unwrap();
    own_fixture_tree(fixture.fixture._temporary.path());
    let mut restored = None;
    assert!(
        !fixture
            .storage
            .execute_checkout_review_step(&recovered.job.job_id, &mut restored, budget())
            .unwrap()
    );
    let reset = fixture
        .storage
        .checkout_review(&recovered.job.job_id)
        .unwrap();
    assert_eq!(reset.1.progress.bytes_hashed, 0);
    assert_eq!(reset.1.progress.entries_hashed, 0);
    assert!(reset.0.plan_id.is_none());
    for _ in 0..1024 {
        if fixture
            .storage
            .execute_checkout_review_step(&recovered.job.job_id, &mut restored, budget())
            .unwrap()
        {
            break;
        }
    }
    let completed = fixture
        .service
        .checkout_remove_plan_status(
            removal::JobReference {
                project_id: "product".into(),
                job_id: recovered.job.job_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert!(matches!(
        completed.job.state,
        storage_api::JobState::Completed
    ));
    assert_eq!(completed.progress.targets_done, 1);
    assert!(completed.progress.bytes_hashed >= 3 * 1024 * 1024);
    assert!(completed.progress.entries_hashed > 0);
    let plan = completed.expect_plan("after review restart");
    assert!(plan.targets[0].dirty);
    assert!(plan.requires_approval);
    let actor = fixture
        .fixture
        .database
        .read(|connection| {
            connection
                .query_row(
                    "SELECT actor FROM storage_plans WHERE plan_id=$1",
                    [&plan.plan_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(DatabaseError::from)
        })
        .unwrap();
    assert_eq!(
        actor,
        caller().actor(),
        "review attribution must not become uid:0"
    );
    let approval = fixture.approve(&plan);
    let removed = fixture.execute(fixture.start(&plan, Some(approval.receipt_id)));
    assert!(removed.targets[0].fully_removed);
    assert!(!fixture.checkout.exists());
    assert!(fixture.fixture.repository.join("source.txt").is_file());
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn staged_listing_overflow_fails_without_a_removal_plan() {
    use crate::repository::GIT_AUDIT_OUTPUT_LIMIT;

    let fixture = CheckoutFixture::new();
    let (staged, _) = tracked_listing_bytes(&fixture, 5300);
    assert!(staged > GIT_AUDIT_OUTPUT_LIMIT);
    assert_incomplete_listing_refused(
        &fixture,
        "oversized-staged-listing",
        &fixture.checkout.join("source.txt"),
    );

    // Tree records are three bytes longer per path than stage-zero records.
    // Review must still reject a truncated HEAD tree after reading a complete index.
    let tree = CheckoutFixture::new();
    let (staged, committed) = tracked_listing_bytes(&tree, 4948);
    assert!(staged < GIT_AUDIT_OUTPUT_LIMIT && committed > GIT_AUDIT_OUTPUT_LIMIT);
    assert_incomplete_listing_refused(
        &tree,
        "oversized-committed-tree",
        &tree.checkout.join(".npmrc"),
    );

    let ignored = CheckoutFixture::new();
    let (retained, bytes) = ignored_listing_fixture(&ignored, 6144);
    assert!(bytes > GIT_AUDIT_OUTPUT_LIMIT);
    assert_incomplete_listing_refused(&ignored, "oversized-ignored-listing", &retained);
}

fn assert_incomplete_listing_refused(fixture: &CheckoutFixture, key: &str, retained: &Path) {
    let review = queued_review(fixture, key);
    fixture
        .storage
        .execute_checkout_review_for_fixture(&review.job.job_id)
        .unwrap();
    let rejected = fixture
        .service
        .checkout_remove_plan_status(
            removal::JobReference {
                project_id: "product".into(),
                job_id: review.job.job_id,
            },
            &caller(),
        )
        .unwrap();
    assert!(matches!(rejected.job.state, storage_api::JobState::Failed));
    assert_eq!(
        rejected.job.error_code.as_deref(),
        Some("git_baseline_unverified")
    );
    assert!(rejected.plan.is_none());
    assert!(review_status(&rejected).ends_with("error_code=git_baseline_unverified"));
    assert!(rejected.job.plan_id.is_none());
    assert!(retained.is_file());
    let plans = fixture
        .fixture
        .database
        .read(|connection| {
            connection
                .query_row("SELECT count(*) FROM storage_plans", [], |row| {
                    row.get::<_, u64>(0)
                })
                .map_err(DatabaseError::from)
        })
        .unwrap();
    assert_eq!(plans, 0, "an incomplete listing cannot enable approval");
}

fn tracked_listing_bytes(fixture: &CheckoutFixture, count: usize) -> (usize, usize) {
    // Long paths exercise realistic inventory sizes with a modest file count.
    // The committed .npmrc makes review verify the complete HEAD tree too.
    git(&fixture.checkout, &["config", "gc.auto", "0"]);
    let mut directory = fixture.checkout.join("tracked-index-fixture");
    for _ in 0..8 {
        directory.push("x".repeat(200));
    }
    fs::create_dir_all(&directory).unwrap();
    for index in 0..count {
        fs::write(directory.join(format!("file-{index}.txt")), b"fixture\n").unwrap();
    }
    fs::write(
        fixture.checkout.join(".npmrc"),
        "auto-install-peers=true\nstrict-peer-dependencies=false\n",
    )
    .unwrap();
    git(
        &fixture.checkout,
        &["add", "--", "tracked-index-fixture", ".npmrc"],
    );
    git(
        &fixture.checkout,
        &["commit", "-qm", "tracked listing fixture"],
    );
    git(&fixture.checkout, &["push", "-q", "origin", "feature"]);
    (
        git(&fixture.checkout, &["ls-files", "--stage", "-z"]).len(),
        git(
            &fixture.checkout,
            &["ls-tree", "-r", "-z", "--full-tree", "HEAD"],
        )
        .len(),
    )
}

fn ignored_listing_fixture(fixture: &CheckoutFixture, count: usize) -> (PathBuf, usize) {
    let mut directory = fixture.checkout.join("ignored.bin");
    for index in 0..5 {
        directory.push(format!("segment-{index}-{}", "x".repeat(220)));
    }
    fs::create_dir_all(&directory).unwrap();
    let mut retained = directory.clone();
    for index in 0..count {
        retained = directory.join(format!("entry-{index:04}-{}", "y".repeat(220)));
        fs::write(&retained, "ignored fixture output\n").unwrap();
    }
    let bytes = git(
        &fixture.checkout,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
    )
    .len();
    (retained, bytes)
}

fn enlarge_reflog_message(log: &Path) {
    let original = fs::read_to_string(log).unwrap();
    assert!(original.contains('\t'));
    fs::write(
        log,
        original.replacen('\t', &format!("\t{}", "r".repeat(70 * 1024)), 1),
    )
    .unwrap();
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn staged_only_change_with_unchanged_mm_status_invalidates_exact_loss_approval() {
    let fixture = CheckoutFixture::new();
    fs::write(
        fixture.checkout.join("source.txt"),
        "first staged content\n",
    )
    .unwrap();
    git(&fixture.checkout, &["add", "source.txt"]);
    fs::write(
        fixture.checkout.join("source.txt"),
        "unchanged working bytes\n",
    )
    .unwrap();
    let original = git(
        &fixture.checkout,
        &["--no-optional-locks", "status", "--porcelain=v1"],
    );
    assert!(original.starts_with("MM "), "{original}");
    let plan = fixture.plan();
    let approval = fixture.approve(&plan);
    let snapshot_before = crate::storage::fs::checkout_snapshot(&fixture.checkout)
        .unwrap()
        .fingerprint;
    let blob_path = fixture.fixture._temporary.path().join("new-stage-blob");
    fs::write(&blob_path, "different staged content\n").unwrap();
    let blob = git(
        &fixture.checkout,
        &["hash-object", "-w", blob_path.to_str().unwrap()],
    );
    git(
        &fixture.checkout,
        &[
            "update-index",
            "--cacheinfo",
            &format!("100644,{blob},source.txt"),
        ],
    );
    assert_eq!(
        git(
            &fixture.checkout,
            &["--no-optional-locks", "status", "--porcelain=v1"]
        ),
        original
    );
    assert_eq!(
        crate::storage::fs::checkout_snapshot(&fixture.checkout)
            .unwrap()
            .fingerprint,
        snapshot_before,
        "only external linked-worktree index bytes changed"
    );
    fixture.assert_rejected(fixture.start(&plan, Some(approval.receipt_id)));
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("source.txt")).unwrap(),
        "unchanged working bytes\n"
    );
    let fresh = fixture.plan();
    let approval = fixture.approve(&fresh);
    let log = PathBuf::from(git(
        &fixture.checkout,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "logs/HEAD",
        ],
    ));
    let heads_before = git(
        &fixture.checkout,
        &["reflog", "show", "--format=%H", "HEAD"],
    );
    let content_before = crate::storage::fs::checkout_snapshot(&fixture.checkout)
        .unwrap()
        .fingerprint;
    let original_log = fs::read_to_string(&log).unwrap();
    assert!(original_log.contains("Checkout fixture <checkout@example.invalid>"));
    fs::write(
        &log,
        original_log.replace(
            "Checkout fixture <checkout@example.invalid>",
            "Altered author <checkout@example.invalid>",
        ),
    )
    .unwrap();
    assert_eq!(
        git(
            &fixture.checkout,
            &["reflog", "show", "--format=%H", "HEAD"]
        ),
        heads_before
    );
    assert_eq!(
        crate::storage::fs::checkout_snapshot(&fixture.checkout)
            .unwrap()
            .fingerprint,
        content_before
    );
    fixture.assert_rejected(fixture.start(&fresh, Some(approval.receipt_id)));
    assert!(fixture.checkout.join("source.txt").is_file());
    let private = CheckoutFixture::new();
    let tree = git(&private.checkout, &["rev-parse", "HEAD^{tree}"]);
    let old = git(
        &private.checkout,
        &["commit-tree", &tree, "-m", "private HEAD history"],
    );
    git(&private.checkout, &["switch", "-q", "--detach", &old]);
    git(&private.checkout, &["switch", "-q", "feature"]);
    git(&private.checkout, &["reflog", "delete", "HEAD@{1}"]);
    assert!(
        !git(
            &private.checkout,
            &["reflog", "show", "--format=%H", "HEAD"]
        )
        .lines()
        .any(|oid| oid == old)
    );
    let head_log = PathBuf::from(git(
        &private.checkout,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "logs/HEAD",
        ],
    ));
    assert!(fs::read_to_string(&head_log).unwrap().contains(&old));
    enlarge_reflog_message(&head_log);
    assert!(
        git(
            &private.checkout,
            &["reflog", "show", "--format=%H%x00%gD%x00%gs", "HEAD"]
        )
        .len()
            > 64 * 1024
    );
    let plan = private.plan();
    assert!(
        plan.targets[0]
            .unpreserved_git_history
            .contains(&format!("commit:{old}"))
    );
    assert!(plan.requires_approval && !plan.ready && plan.blockers.is_empty());
    private.assert_rejected(private.start(&plan, None));
    let approval = private.approve(&plan);
    assert!(
        private
            .execute(private.start(&plan, Some(approval.receipt_id)))
            .targets[0]
            .fully_removed
    );
    assert!(private.fixture.repository.exists());
}

fn checkout_build_record(
    fixture: &CheckoutFixture,
    template: &crate::storage::model::Record,
    path: &Path,
    id: &str,
) -> crate::storage::model::Record {
    fs::create_dir_all(path).unwrap();
    fs::write(
        path.join("check-report.json"),
        "{\"disposable_build_fixture\":true}\n",
    )
    .unwrap();
    own_fixture_tree(fixture.fixture._temporary.path());
    let measured = crate::storage::fs::measure(path).unwrap();
    let mut record = template.clone();
    record.artifact.artifact_id = id.into();
    record.artifact.revision = 1;
    record.artifact.accounting_id = format!("allocation-{id}");
    record.artifact.name = id.into();
    record.artifact.kind = if id == "external-build" {
        storage_api::Kind::DependencyCache
    } else {
        storage_api::Kind::BuildOutput
    };
    record.artifact.effect = storage_api::Effect::Rebuildable;
    record.discovered_effect = storage_api::Effect::Rebuildable;
    record.directory_baseline = measured.directory_baseline;
    record.last_activity_signature = format!(
        "{}:{}:{}",
        measured.newest_modified_ns, measured.bytes, measured.entries
    );
    record.artifact.allocated_bytes = Some(measured.bytes);
    record.artifact.removed_at_ms = None;
    record.locator = crate::storage::model::Locator::Directory {
        path: path.into(),
        device: measured.device,
        inode: measured.inode,
        root: fixture.fixture._temporary.path().into(),
        git_root: None,
    };
    record.resource_key = format!("fs:{}:{}", measured.device, measured.inode);
    record.ancestor_keys = path
        .ancestors()
        .skip(1)
        .filter_map(|parent| {
            crate::storage::fs::identity(parent)
                .ok()
                .map(|(dev, ino)| format!("fs:{dev}:{ino}"))
        })
        .collect();
    record.private_aliases = vec![path.into()];
    record.fingerprint = format!("fixture-build-{id}");
    record.blockers.clear();
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES($1,'project-alpha',$2,1,$3,1)",params![id,crate::storage::model::atom(record.artifact.kind),json(&record)?])?;
        Ok(())
    }).unwrap();
    record
}
fn bind_checkout_build(
    fixture: &CheckoutFixture,
    record: &crate::storage::model::Record,
    checkout: &str,
    ownership: &str,
) {
    let (device, inode) = match &record.locator {
        crate::storage::model::Locator::Directory { device, inode, .. } => (*device, *inode),
        _ => unreachable!(),
    };
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO project_checkout_artifacts(association_id,project_id,worktree_id,artifact_id,revision,ownership,bound_device,bound_inode,active,provenance,created_at,updated_at,updated_by) VALUES($1,'product',$2,$3,1,$4,$5,$6,true,'explicit','t','t','fixture')",params![format!("association-{}",record.artifact.artifact_id),checkout,record.artifact.artifact_id,ownership,device.to_string(),inode.to_string()])?;
        connection.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,worktree_id,kind,allocated_bytes,measured_at) VALUES('product','project-alpha','project-alpha',$1,$2,$3,'build',$4,'t')",params![record.artifact.accounting_id,record.artifact.artifact_id,checkout,record.artifact.allocated_bytes])?;
        Ok(())
    }).unwrap();
}

fn checkout_build_root(fixture: &CheckoutFixture) -> PathBuf {
    let builds = fixture.fixture._temporary.path().join("builds");
    fixture.fixture.database.call(|c| {
        c.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('product','build','build','Builds',$1)", [builds.to_str().unwrap()])?;
        Ok(())
    }).unwrap();
    builds
}

fn check_cleanup_projection(reconciled: bool) {
    let fixture = CheckoutFixture::new();
    let first = fixture.plan();
    let template = fixture.storage.stored_plan(&first.plan_id).unwrap().records[0].clone();
    let builds = checkout_build_root(&fixture);
    let external_path = builds.join("shared-cache");
    let owned_path = builds.join("owned");
    let unrelated = builds.join("other-work");
    let inside_path = fixture.checkout.join(".devcoordinator/test/current");
    let external = checkout_build_record(&fixture, &template, &external_path, "external-build");
    let owned = checkout_build_record(&fixture, &template, &owned_path, "owned-build");
    let inside = checkout_build_record(&fixture, &template, &inside_path, "inside-build");
    fs::write(&unrelated, "unrelated build data").unwrap();
    own_fixture_tree(fixture.fixture._temporary.path());
    bind_checkout_build(&fixture, &external, "feature-checkout", "shared");
    bind_checkout_build(&fixture, &owned, "feature-checkout", "exclusive");
    bind_checkout_build(&fixture, &inside, "feature-checkout", "exclusive");
    let mut row = empty_checkout(
        "feature-checkout",
        "project-alpha",
        fixture.checkout.to_str().unwrap(),
        "linked-feature".into(),
        "source".into(),
        "worktree",
    );
    row.lifecycle = "paused".into();
    row.exists = Some(true);
    row.branch_name = Some("feature".into());
    row.task_id = Some("spec".into());
    row.source_bytes = Some(999);
    row.build_bytes = Some(999);
    row.local_bytes = Some(1998);
    row.locations = ["external-build", "inside-build", "owned-build"]
        .map(|id| api::Location {
            kind: "artifact".into(),
            relative_path: id.into(),
            root_kind: "build".into(),
            allocated_bytes: None,
            artifact_id: Some(id.into()),
        })
        .into();
    fixture.fixture.database.call(|connection| {
        connection.execute("INSERT INTO project_storage(project_id,repository_id,physical_repository_id,accounting_id,artifact_id,worktree_id,kind,allocated_bytes,measured_at) VALUES('product','project-alpha','project-alpha','fixture-source','','feature-checkout','source',999,'t')",[])?;
        connection.execute("UPDATE project_checkouts SET record_json=$1 WHERE worktree_id='feature-checkout'", [json(&row)?])?;
        Ok(())
    }).unwrap();
    let lease = fixture
        .storage
        .lease(
            storage_api::LeaseSet {
                lease_id: None,
                artifact_ids: vec!["owned-build".into()],
                duration_seconds: 600,
            },
            &caller(),
        )
        .unwrap();
    let held = fixture.plan();
    assert!(
        held.blockers.iter().any(|b| b == "active_lease"),
        "{held:?}"
    );
    assert!(!held.ready);
    assert!(
        fixture
            .service
            .checkout_remove_start(fixture.start(&held, None), &caller())
            .is_err()
    );
    assert!(owned_path.is_dir() && inside_path.is_dir());
    fixture
        .storage
        .release_lease(
            storage_api::LeaseRelease {
                lease_id: lease.lease_id,
            },
            &caller(),
        )
        .unwrap();
    let plan = fixture.plan();
    assert_eq!(
        plan.targets[0].retained_external_artifacts, 1,
        "only the shared external allocation should be retained"
    );
    assert_eq!(
        plan.targets[0].retained_external_bytes,
        external.artifact.allocated_bytes
    );
    assert!(plan.blockers.is_empty(), "{:?}", plan);
    let effects = serde_json::to_value(&plan.targets[0]).unwrap();
    let effects = effects["artifacts"].as_array().unwrap();
    assert_eq!(effects.len(), 3);
    for (id, disposition) in [
        ("external-build", "retain"),
        ("inside-build", "remove_with_checkout"),
        ("owned-build", "remove"),
    ] {
        let effect = effects.iter().find(|row| row["artifact_id"] == id).unwrap();
        assert_eq!(effect["disposition"], disposition);
        assert!(effect["blockers"].as_array().unwrap().is_empty());
    }
    let reviewed = fixture.storage.stored_plan(&plan.plan_id).unwrap();
    let source = reviewed
        .records
        .iter()
        .find(|record| record.artifact.kind == storage_api::Kind::Worktree)
        .unwrap();
    assert_eq!(
        plan.estimated_reclaimable_bytes,
        Some(source.artifact.allocated_bytes.unwrap() + owned.artifact.allocated_bytes.unwrap())
    );
    assert!(plan.effect.contains("owned-build"));
    let approval = fixture.approve(&plan);
    assert_eq!(approval.effect, plan.effect);
    let start = fixture.start(&plan, Some(approval.receipt_id));
    let queued = fixture
        .service
        .checkout_remove_start(start.clone(), &caller())
        .unwrap();
    let detach = fixture
        .service
        .detach_artifact(
            devcoordinator2_api::project::artifacts::Detach {
                project_id: "product".into(),
                worktree_id: "feature-checkout".into(),
                association_id: "association-external-build".into(),
                expected_revision: 1,
                idempotency_key: "detach-during-cleanup".into(),
            },
            &caller(),
        )
        .unwrap_err();
    assert_eq!(detach.code, ErrorCode::Busy, "{detach:?}");
    // Another checkout cannot claim a nested allocation after this exact tree
    // was accepted for cleanup, including through another ownership link.
    let adopt = fixture
        .service
        .adopt_artifact(
            devcoordinator2_api::project::artifacts::Adopt {
                project_id: "product".into(),
                worktree_id: "primary".into(),
                artifact_id: inside.artifact.artifact_id.clone(),
                expected_checkout_revision: 1,
                expected_artifact_revision: 1,
                expected_revision: 0,
                ownership: "shared".into(),
                idempotency_key: "adopt-during-cleanup".into(),
            },
            &caller(),
        )
        .unwrap_err();
    assert_eq!(adopt.code, ErrorCode::Busy, "{adopt:?}");
    assert!(matches!(
        fixture.storage.job(&queued.job.job_id).unwrap().state,
        storage_api::JobState::Queued
    ));
    fixture
        .storage
        .execute_queued_job_for_fixture(&queued.job.job_id)
        .unwrap();
    // A refresh observes absence before the first status poll. Its existence
    // flag cannot stand in for retirement and clearing nested ownership.
    row.exists = Some(fixture.checkout.try_exists().unwrap());
    assert_eq!(row.exists, Some(false));
    fixture
        .fixture
        .database
        .transaction(|connection| {
            // A scan can reconcile the missing build before the status poll.
            if reconciled {
                connection.execute(
                    "UPDATE storage_artifacts SET removed_at_ms=1,revision=revision+1,
                    record_json=jsonb_set(jsonb_set(record_json,'{artifact,removed_at_ms}','1'),'{artifact,revision}',to_jsonb(revision+1))
                    WHERE artifact_id='inside-build'", [])?;
            }
            fixture.service.persist_checkout(
                connection,
                "product",
                "project-alpha",
                &row,
                true,
                "t",
                "refresh",
            )
        })
        .unwrap();
    let proof = || {
        fixture
            .service
            .verified_checkout_removal("product", &queued.job.job_id, "feature-checkout")
    };
    assert!(
        proof().is_err(),
        "a refresh alone cannot authorize branch retirement"
    );
    let request = removal::JobReference {
        project_id: "product".into(),
        job_id: queued.job.job_id.clone(),
    };
    if reconciled {
        // A replaced ownership binding must not be settled by old evidence.
        let change = |statement: &str| {
            fixture
                .fixture
                .database
                .transaction(|connection| {
                    connection.execute_batch(statement)?;
                    Ok(())
                })
                .unwrap()
        };
        change(
            "UPDATE project_checkout_artifacts SET bound_inode='0' WHERE artifact_id='inside-build'",
        );
        assert!(
            fixture
                .service
                .checkout_remove_job(request.clone(), &caller())
                .is_err()
        );
        assert!(proof().is_err());
        change(
            "UPDATE project_checkout_artifacts p SET bound_inode=s.record_json#>>'{locator,inode}' FROM storage_artifacts s WHERE p.artifact_id=s.artifact_id AND p.artifact_id='inside-build'",
        );
    }
    let poll = || {
        fixture
            .service
            .checkout_remove_job(request.clone(), &caller())
            .unwrap()
    };
    let result = std::thread::scope(|scope| {
        let other = scope.spawn(poll);
        let result = poll();
        assert!(other.join().unwrap().targets[0].fully_removed);
        result
    });
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
    assert!(proof().is_ok());
    let events = fixture
        .fixture
        .database
        .read(|connection| {
            Ok(connection.query_row(
                "SELECT count(*) FROM project_events WHERE kind='checkout_removed'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(events, 1);
    assert!(external_path.join("check-report.json").is_file());
    assert_eq!(
        fs::read_to_string(&unrelated).unwrap(),
        "unrelated build data"
    );
    assert!(!owned_path.exists());
    assert!(!inside_path.exists());
    for id in [
        &template.artifact.artifact_id,
        &owned.artifact.artifact_id,
        &inside.artifact.artifact_id,
    ] {
        let receipts: Vec<_> = result
            .job
            .receipts
            .iter()
            .filter(|r| &r.artifact_id == id)
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].status, "removed");
        assert!(receipts[0].removed_at_ms.is_some());
    }
    assert_eq!(result.job.receipts.len(), 3);
    let (active_external,active_inside,bytes,projection)=fixture.fixture.database.read(|connection|Ok((
        connection.query_row("SELECT active FROM project_checkout_artifacts WHERE artifact_id='external-build'",[],|row|row.get::<_,bool>(0))?,
        connection.query_row("SELECT active FROM project_checkout_artifacts WHERE artifact_id='inside-build'",[],|row|row.get::<_,bool>(0))?,
        connection.query_row("SELECT sum(allocated_bytes)::bigint FROM project_storage WHERE project_id='product' AND worktree_id='feature-checkout'",[],|row|row.get::<_,u64>(0))?,
        connection.query_row("SELECT record_json FROM project_checkouts WHERE worktree_id='feature-checkout'",[],|row|row.get::<_,String>(0))?
    ))).unwrap();
    assert!(active_external);
    assert!(!active_inside);
    assert_eq!(Some(bytes), external.artifact.allocated_bytes);
    let projection: serde_json::Value = serde_json::from_str(&projection).unwrap();
    assert_eq!(projection["source_bytes"], 0);
    assert_eq!(projection["build_bytes"], bytes);
    assert_eq!(projection["local_bytes"], bytes);
    assert_eq!(projection["locations"].as_array().unwrap().len(), 1);
    assert_eq!(projection["locations"][0]["artifact_id"], "external-build");
    let removed_at = fixture
        .storage
        .record("inside-build")
        .unwrap()
        .artifact
        .removed_at_ms;
    assert_eq!(
        removed_at,
        Some(if reconciled {
            1
        } else {
            fixture.storage.now_ms()
        })
    );
    assert!(
        fixture
            .storage
            .record("external-build")
            .unwrap()
            .artifact
            .removed_at_ms
            .is_none()
    );
    // A previous event cannot override a changed lifecycle or an active
    // ownership link inside the removed copy. External links remain valid.
    for edit in [
        "UPDATE project_checkout_artifacts SET active=true WHERE artifact_id='inside-build'",
        "UPDATE project_checkout_artifacts SET active=false WHERE artifact_id='inside-build';
         UPDATE project_checkouts SET lifecycle='paused' WHERE worktree_id='feature-checkout'",
    ] {
        fixture
            .fixture
            .database
            .transaction(|connection| {
                connection.execute_batch(edit)?;
                Ok(())
            })
            .unwrap();
        assert!(proof().is_err());
        assert!(!poll().targets[0].fully_removed);
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn exact_cleanup_rechecks_exclusive_outputs_before_and_after_the_first_receipt() {
    use crate::storage::native::{CHECKOUT_MUTATION, CheckoutStep};
    for mode in [
        "lease",
        "ownership",
        "new-child",
        "consumer",
        "git-owner",
        "rewrite",
        "cancel",
        "partial",
        "retry",
    ] {
        let fixture = CheckoutFixture::new();
        let initial = fixture
            .reviewed_checkout()
            .expect_plan(format_args!("{mode} before binding output"));
        let template = fixture
            .storage
            .stored_plan(&initial.plan_id)
            .unwrap()
            .records[0]
            .clone();
        let path = checkout_build_root(&fixture).join("owned");
        let record = checkout_build_record(&fixture, &template, &path, "owned-build");
        bind_checkout_build(&fixture, &record, "feature-checkout", "exclusive");
        let plan = fixture
            .reviewed_checkout()
            .expect_plan(format_args!("{mode} after binding output"));
        assert!(plan.ready && !plan.requires_approval, "{plan:?}");
        let start = fixture.start(&plan, None);
        let queued = fixture
            .service
            .checkout_remove_start(start.clone(), &caller())
            .unwrap();
        let request = removal::JobReference {
            project_id: "product".into(),
            job_id: queued.job.job_id.clone(),
        };
        match mode {
            "lease" => {
                fixture
                    .storage
                    .lease(
                        storage_api::LeaseSet {
                            lease_id: None,
                            artifact_ids: vec!["owned-build".into()],
                            duration_seconds: 600,
                        },
                        &caller(),
                    )
                    .unwrap();
            }
            "ownership" => {
                fixture.fixture.database.call(|c| {
                    c.execute("UPDATE project_checkout_artifacts SET ownership='shared',revision=revision+1 WHERE artifact_id='owned-build'", [])?;
                    Ok(())
                }).unwrap();
            }
            "new-child" => {
                let child =
                    checkout_build_record(&fixture, &template, &path.join("nested"), "nested");
                bind_checkout_build(&fixture, &child, "primary", "shared");
            }
            "consumer" => {
                checkout_build_record(
                    &fixture,
                    &template,
                    &path.with_file_name("other"),
                    "consumer",
                );
                fixture.fixture.database.call(|c| {
                    c.execute("UPDATE storage_artifacts SET record_json=jsonb_set(record_json,
                        '{artifact,dependencies}',jsonb_build_array('owned-build'::text)) WHERE artifact_id='consumer'", [])?;
                    Ok(())
                }).unwrap();
            }
            "git-owner" => {
                git(path.parent().unwrap(), &["init", "-q", "-b", "main"]);
            }
            "rewrite" => fs::write(path.join("check-report.json"), "newer work").unwrap(),
            "cancel" => {
                fixture
                    .service
                    .checkout_remove_cancel(request.clone(), &caller())
                    .unwrap();
            }
            "partial" => {
                let output = path.clone();
                CHECKOUT_MUTATION.set(Some((
                    "feature-checkout",
                    CheckoutStep::FilesRemoved,
                    Box::new(move || {
                        fs::write(output.join("check-report.json"), "newer work").unwrap()
                    }),
                )));
            }
            "retry" => fixture.now.store(plan.expires_at_ms + 1, Ordering::SeqCst),
            _ => unreachable!(),
        }
        if mode != "cancel" {
            fixture
                .storage
                .execute_queued_job_for_fixture(&queued.job.job_id)
                .unwrap();
        }
        let result = fixture
            .service
            .checkout_remove_job(request, &caller())
            .unwrap();
        assert_eq!(
            fixture
                .service
                .checkout_remove_start(start, &caller())
                .unwrap()
                .job
                .job_id,
            queued.job.job_id
        );
        if mode == "retry" {
            assert!(result.targets[0].fully_removed, "{:?}", result.job);
            assert_eq!(result.job.refreshed_plan_ids.len(), 1);
            assert!(!path.exists() && !fixture.checkout.exists());
            fs::create_dir(&path).unwrap();
            assert!(
                fixture
                    .service
                    .verified_checkout_removal("product", &queued.job.job_id, "feature-checkout")
                    .is_err()
            );
            continue;
        }
        assert!(!result.targets[0].fully_removed, "{mode}: {:?}", result.job);
        assert!(path.join("check-report.json").is_file());
        if mode == "partial" {
            assert_mutation_reached(mode, &result);
            assert!(matches!(result.job.state, storage_api::JobState::Partial));
            assert!(!fixture.checkout.exists());
            let (source, build) = fixture.fixture.database.read(|c| {
                Ok(c.query_row("SELECT (record_json->>'source_bytes')::bigint,(record_json->>'build_bytes')::bigint FROM project_checkouts WHERE worktree_id='feature-checkout'", [], |r| Ok((r.get::<_,u64>(0)?,r.get::<_,Option<u64>>(1)?)))?)
            }).unwrap();
            assert_eq!(source, 0);
            assert_eq!(build, None, "a changed output requires a fresh measurement");
        } else {
            assert!(fixture.checkout.exists(), "{mode}: {:?}", result.job);
        }
    }
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn exact_cleanup_removes_exclusive_outputs_freezes_ownership_and_clears_only_removed_bytes() {
    check_cleanup_projection(true);
    check_cleanup_projection(false);
    let shared = CheckoutFixture::new();
    let base = shared.plan();
    let template = shared.storage.stored_plan(&base.plan_id).unwrap().records[0].clone();
    let nested = checkout_build_record(
        &shared,
        &template,
        &shared.checkout.join(".devcoordinator/test/current"),
        "shared-nested",
    );
    bind_checkout_build(&shared, &nested, "primary", "shared");
    let blocked = shared.plan();
    assert!(
        blocked
            .blockers
            .iter()
            .any(|reason| reason == "shared_artifact_inside_checkout")
    );
    assert!(
        shared
            .service
            .checkout_remove_approve(
                removal::Approve {
                    project_id: "product".into(),
                    plan_id: blocked.plan_id,
                    fingerprint: blocked.fingerprint,
                    idempotency_key: "cannot-delete-shared-child".into(),
                    consent_decision_id: None
                },
                &administrator()
            )
            .is_err()
    );
    assert!(
        shared
            .checkout
            .join(".devcoordinator/test/current/check-report.json")
            .is_file()
    );
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn pure_refresh_keeps_loaded_cleanup_revisions_but_real_project_edits_invalidate_them() {
    check_retirement_after_refresh(false);
    check_retirement_after_refresh(true);
}

fn check_retirement_after_refresh(recreate_git_entry: bool) {
    let fixture = CheckoutFixture::new();
    own_fixture_tree(fixture.fixture._temporary.path());
    let registered = fixture
        .service
        .registry
        .register(&fixture.fixture.repository, caller().uid, caller().gid)
        .unwrap();
    fixture
        .service
        .registry
        .register(&fixture.checkout, caller().uid, caller().gid)
        .unwrap();
    let configuration =
        |project_id: Option<String>, expected_revision, name: &str| api::Configure {
            project_id,
            expected_revision,
            name: name.into(),
            slug: "cleanup-refresh-native".into(),
            roots: vec![api::RootInput {
                kind: "source".into(),
                label: "Source".into(),
                path: fixture
                    .fixture
                    ._temporary
                    .path()
                    .to_string_lossy()
                    .into_owned(),
            }],
            bare_worktrees: vec![],
            repositories: vec![api::RepositoryInput {
                repository_id: registered.repository_id.clone(),
                name: "Source".into(),
                github_url: None,
                default_branch: Some("main".into()),
                physical_repository_ids: vec![registered.repository_id.clone()],
            }],
        };
    // The older native cleanup fixture intentionally uses minimal registry
    // rows. Refresh requires complete persisted Checkout DTOs, so this journey
    // creates its product through the actual configuration boundary.
    let configured = fixture
        .service
        .configure(configuration(None, 0, "Native cleanup refresh"), &caller())
        .unwrap();
    let project = configured.project.project_id;
    let refresh = |key: &str| {
        let job = fixture
            .service
            .refresh(
                api::Refresh {
                    project_id: project.clone(),
                    idempotency_key: key.into(),
                    include_remote: false,
                },
                &caller(),
            )
            .unwrap();
        for _ in 0..256 {
            let mut budget = crate::maintenance::Budget::new(
                std::time::Duration::from_secs(5),
                256,
                1024 * 1024,
            );
            fixture.service.refresh_step(&mut budget);
            let state = fixture
                .service
                .job(
                    api::JobReference {
                        project_id: project.clone(),
                        job_id: job.job_id.clone(),
                    },
                    &caller(),
                )
                .unwrap();
            if matches!(state.state.as_str(), "succeeded" | "failed" | "partial") {
                assert_eq!(state.state, "succeeded", "{state:?}");
                return;
            }
        }
        panic!("real root project refresh did not reach a terminal result");
    };
    refresh("cleanup-initial-observation");
    let loaded = fixture
        .service
        .status(
            api::Reference {
                project_id: project.clone(),
            },
            &caller(),
        )
        .unwrap();
    let target = loaded
        .checkouts
        .iter()
        .find(|row| row.absolute_path.as_deref() == fixture.checkout.to_str())
        .expect("registered real feature checkout");
    let request = removal::Plan {
        atomic: None,
        project_id: project.clone(),
        idempotency_key: "review-after-pure-refresh".into(),
        expected_project_revision: u64::from(loaded.project.revision),
        targets: vec![removal::Target {
            retained_ignored_copy: None,
            worktree_id: target.worktree_id.clone(),
            expected_revision: u64::from(target.revision),
        }],
        include_absolute_paths: false,
    };
    refresh("cleanup-unchanged-observation");
    let current = fixture
        .service
        .status(
            api::Reference {
                project_id: project.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(current.project.revision, loaded.project.revision);
    assert_eq!(
        current
            .checkouts
            .iter()
            .find(|row| row.worktree_id == target.worktree_id)
            .unwrap()
            .revision,
        target.revision
    );
    let reviewed = fixture.review(request.clone(), &caller());
    let plan = reviewed.expect_plan("after unchanged refresh");
    assert!(plan.ready, "{plan:?}");
    let edited = fixture
        .service
        .configure(
            configuration(
                Some(project.clone()),
                loaded.project.revision,
                "Operator edited metadata",
            ),
            &caller(),
        )
        .unwrap();
    let mut stale = request.clone();
    stale.idempotency_key = "review-after-real-metadata-edit".into();
    let rejected = fixture
        .service
        .checkout_remove_plan(stale, &caller())
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::ConfigurationConflict);
    let rejected_start = fixture
        .service
        .checkout_remove_start(
            removal::Start {
                project_id: project.clone(),
                plan_id: plan.plan_id,
                fingerprint: plan.fingerprint,
                idempotency_key: "start-after-real-metadata-edit".into(),
                approval_receipt_id: None,
            },
            &caller(),
        )
        .unwrap_err();
    assert_eq!(rejected_start.code, ErrorCode::StorageConflict);
    assert_eq!(rejected_start.message, "project_changed");
    assert!(fixture.checkout.join("source.txt").is_file());

    // A real removal leaves one receipt. Re-reading Git and storage must not
    // turn the missing, retired copy back into an unknown allocation.
    let reviewed = fixture.review(
        removal::Plan {
            idempotency_key: "review-after-edit".into(),
            expected_project_revision: u64::from(edited.revision),
            ..request
        },
        &caller(),
    );
    let plan = reviewed.expect_plan("after metadata edit");
    assert!(plan.ready && !plan.requires_approval, "{plan:?}");
    let result = fixture.execute(removal::Start {
        project_id: project.clone(),
        ..fixture.start(&plan, None)
    });
    assert!(result.targets[0].fully_removed, "{:?}", result.job);
    let status = || {
        fixture
            .service
            .status(
                api::Reference {
                    project_id: project.clone(),
                },
                &caller(),
            )
            .unwrap()
    };
    assert_eq!(status().storage.unmeasured_count, 0);
    for pass in ["after-removal", "still-removed"] {
        refresh(pass);
        let view = status();
        let retired = view
            .checkouts
            .iter()
            .find(|row| row.worktree_id == target.worktree_id)
            .unwrap();
        assert_eq!(retired.lifecycle, "retired");
        assert_eq!(retired.exists, Some(false));
        assert_eq!(retired.source_bytes, Some(0));
        assert_eq!(view.storage.unmeasured_count, 0, "{pass}");
        assert_eq!(
            view.storage.allocated_bytes,
            Some(
                crate::storage::fs::measure(&fixture.fixture.repository)
                    .unwrap()
                    .bytes
            )
        );
        assert_eq!(view.project.local_bytes, view.storage.allocated_bytes);
    }

    // Seeing content at the same pathname invalidates the old removal.
    // Its later disappearance must not silently restore that credit.
    if recreate_git_entry {
        let path = fixture.checkout.to_str().unwrap();
        git(
            &fixture.fixture.repository,
            &["worktree", "add", "-q", "--detach", path],
        );
        let elsewhere = fixture.checkout.with_file_name("temporarily-away");
        fs::rename(&fixture.checkout, &elsewhere).unwrap();
        // The physical path is absent but Git lists its registration again.
        refresh("replacement-git-entry");
        assert!(status().storage.allocated_bytes.is_none());
        fs::rename(&elsewhere, &fixture.checkout).unwrap();
        git(&fixture.fixture.repository, &["worktree", "remove", path]);
    } else {
        fs::write(&fixture.checkout, b"unrelated replacement").unwrap();
        refresh("replacement-file");
        assert!(status().storage.allocated_bytes.is_none());
        assert_eq!(
            fs::read(&fixture.checkout).unwrap(),
            b"unrelated replacement"
        );
        fs::remove_file(&fixture.checkout).unwrap();
    }
    refresh("replacement-disappeared");
    let after = status();
    assert!(after.storage.source_bytes.is_none());
    assert_eq!(after.storage.unmeasured_count, 1);
}

#[test]
#[ignore = "requires a marked isolated root work area and explicit nonroot Git/PostgreSQL identities"]
fn aged_terminal_current_directories_are_retired_with_their_checkout() {
    use crate::test_state::{TestRunStore, initial_summary, terminal_status};
    use devcoordinator2_api::results::TestStatus;
    use devcoordinator2_executor_protocol::{ProofKind, ValidationTier};
    let fixture = CheckoutFixture::new();
    fixture.now.store(1_797_000_000_000, Ordering::Relaxed);
    let worktree = &fixture.checkout;
    let current = worktree.join(".devcoordinator/test/current");
    for name in ["artifacts", "checks", "scratch"] {
        fs::create_dir_all(current.join(name)).unwrap();
    }
    let actor = caller();
    let mut summary = initial_summary(
        "t20260901T000000Z-aabbcc",
        "all",
        "2026-09-01T00:00:00Z",
        actor.uid,
        "codex",
        ProofKind::Complete,
        Vec::new(),
        None,
        ValidationTier::Release,
    );
    terminal_status(
        &mut summary,
        TestStatus::Passed,
        "2026-09-01T00:00:05Z".into(),
        5.0,
        Some(0),
        None,
    );
    let store = TestRunStore;
    let opened = store.open_current(worktree).unwrap().unwrap();
    store
        .write_summary(&opened, &summary, actor.uid, actor.gid)
        .unwrap();
    let mut previous = summary.clone();
    previous.run_id = "t20260830T000000Z-aabbcc".into();
    previous.started_at = "2026-08-30T00:00:00Z".into();
    previous.finished_at = Some("2026-08-30T00:00:01Z".into());
    store
        .record_history(worktree, &previous, actor.uid, actor.gid)
        .unwrap();
    store
        .record_history(worktree, &summary, actor.uid, actor.gid)
        .unwrap();
    let declared_plan = serde_json::from_value(serde_json::json!({
        "schema": 2, "run_id": summary.run_id, "test": summary.test, "worktree_root":worktree,
        "current_dir":current, "log_dir": worktree.join(".devcoordinator/test/logs/runs").join(&summary.run_id),
        "requested_tier":"release", "readiness_eligible":true, "proof":"complete", "selection":[],
        "source_digest":"a".repeat(64), "config_digest":"b".repeat(64), "reused":{},
        "checks":[{"name":"live-summary","tier":"release","role":"work","after":[],"requires":[],
          "invalidates":[],"cwd":".","env":{},"completion":"process","on_failure":"continue",
          "produces":[".devcoordinator/test/current/artifacts/output.txt"],"command":["true"]}]
    })).unwrap();
    store
        .write_plan(&opened, &declared_plan, actor.uid, actor.gid)
        .unwrap();
    fs::create_dir(current.join("scratch/live-summary")).unwrap();
    fixture.fixture.database.call(|c| {
        c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES('feature-checkout','project-alpha',$1,'t','t')",[worktree.to_string_lossy().as_ref()])?;
        Ok(())
    }).unwrap();
    let payload = b"recorded output";
    let artifact = current.join("artifacts/output.txt");
    let report = serde_json::json!({
        "schema":2, "run_id":summary.run_id, "test":summary.test, "proof":"complete",
        "requested_tier":"release", "readiness_eligible":true, "selection":[], "status":"passed",
        "started_at":"2026-09-01T00:00:02Z", "finished_at":"2026-09-01T00:00:03Z", "duration_seconds":1.0,
        "source_digest":declared_plan.source_digest, "config_digest":declared_plan.config_digest,
        "source_changed":false,"capacity":devcoordinator2_executor_protocol::CapacityReport::default(),
        "counts":{"pending":0,"running":0,"reused":0,"passed":1,"failed":0,"timed_out":0,
                  "invalidated":0,"not_meaningful":0,"cancelled":0,"unsafe":0},
        "failure_index":[], "failure_index_truncated":false,
        "checks":[{"name":"live-summary","tier":"release","role":"work","status":"passed",
          "started_at":"2026-09-01T00:00:02Z","finished_at":"2026-09-01T00:00:03Z","duration_seconds":1.0,
          "exit":{"code":0,"signal":null},"artifacts":[{"path":".devcoordinator/test/current/artifacts/output.txt",
          "size":payload.len(),"sha256":crate::storage::hash(payload)}],
          "retained_artifacts":[],"streams":[],"case_count":0,"cases":[],"cases_truncated":false}]
    });
    fs::write(
        current.join("check-report.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    assert!(store.read_report(&opened).unwrap().is_some());
    fs::write(&artifact, payload).unwrap();
    drop(opened);
    own_fixture_tree(fixture.fixture._temporary.path());
    let assert_protected = |case: &str| {
        let result = fixture.review_checkout_with_current_owners();
        assert!(
            result.plan.as_ref().is_some_and(|p| p.targets[0]
                .blockers
                .iter()
                .any(|reason| reason == "protected_source_or_credentials")),
            "{case}: {:?} {:?}",
            result.job,
            result.plan.map(|plan| plan.targets[0].blockers.clone())
        );
        assert!(current.is_dir());
    };
    fixture.now.store(1_788_310_000_000, Ordering::Relaxed);
    assert_protected("recent");
    fixture.now.store(1_797_000_000_000, Ordering::Relaxed);

    let held = store.open_current(worktree).unwrap().unwrap();
    let mut running = summary.clone();
    running.status = TestStatus::Running;
    running.finished_at = None;
    store
        .write_summary(&held, &running, actor.uid, actor.gid)
        .unwrap();
    assert_protected("active");
    store
        .write_summary(&held, &summary, actor.uid, actor.gid)
        .unwrap();

    // A legacy run may lack retry evidence. When present it must agree
    // with this exact run, including an interrupted executor snapshot.
    let actual = store.read_report(&held).unwrap().unwrap();
    store
        .record_evidence(
            worktree,
            &actual,
            &summary.status,
            None,
            actor.uid,
            actor.gid,
        )
        .unwrap();
    let receipt_file = current.parent().unwrap().join("evidence.json");
    let exact = fs::read(&receipt_file).unwrap();
    let mut receipts: serde_json::Value = serde_json::from_slice(&exact).unwrap();
    let rows = receipts["runs"].as_array_mut().unwrap();
    assert_eq!(rows.len(), 1);
    rows.push(rows[0].clone());
    fs::write(&receipt_file, serde_json::to_vec(&receipts).unwrap()).unwrap();
    assert_protected("ambiguous retry receipt");
    receipts["runs"].as_array_mut().unwrap().pop();
    receipts["runs"][0]["case_selection"] = serde_json::json!({"different": ["case"]});
    fs::write(&receipt_file, serde_json::to_vec(&receipts).unwrap()).unwrap();
    assert_protected("different case selection");
    fs::write(&receipt_file, exact).unwrap();

    let report_file = current.join("check-report.json");
    for (key, value) in [
        ("/started_at", "2026-09-01T00:00:04Z"),
        ("/finished_at", "2026-09-01T00:00:06Z"),
        ("/checks/0/started_at", "2026-09-01T00:00:01Z"),
        ("/checks/0/finished_at", "2026-09-01T00:00:04Z"),
        ("/checks/0/started_at", "2026-09-01T00:00:03Z"),
        ("/checks/0/finished_at", "2026-09-01T00:00:03+00:00"),
        ("/checks/0/name", "unknown"),
    ] {
        let mut changed = report.clone();
        *changed.pointer_mut(key).unwrap() = value.into();
        if key == "/checks/0/started_at" && value.ends_with("03Z") {
            changed["checks"][0]["finished_at"] = "2026-09-01T00:00:02Z".into();
        }
        fs::write(&report_file, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_protected("mismatched check or time");
    }
    fs::write(&report_file, serde_json::to_vec(&report).unwrap()).unwrap();

    // A previous test's plan in another checkout is not this checkout's run.
    let mut wrong = declared_plan.clone();
    wrong.worktree_root = "/another/checkout".into();
    wrong.current_dir = "/another/checkout/.devcoordinator/test/current".into();
    wrong.log_dir = format!(
        "/another/checkout/.devcoordinator/test/logs/runs/{}",
        summary.run_id
    );
    store
        .write_plan(&held, &wrong, actor.uid, actor.gid)
        .unwrap();
    assert_protected("other-checkout");
    store
        .write_plan(&held, &declared_plan, actor.uid, actor.gid)
        .unwrap();
    let seal = current.join(crate::test_state::CONTAINER_CREATION_CLOSED_FILE);
    store
        .seal_container_creation(worktree, &held, &previous.run_id, actor.uid, actor.gid)
        .unwrap();
    assert_protected("seal-from-another-run");
    store
        .seal_container_creation(worktree, &held, &summary.run_id, 0, actor.gid)
        .unwrap();
    // Let Git read the bytes while the ownership proof remains incorrect.
    fs::set_permissions(&seal, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    assert_protected("seal-from-another-owner");
    store
        .seal_container_creation(worktree, &held, &summary.run_id, actor.uid, actor.gid)
        .unwrap();
    let exact_seal = fs::read(&seal).unwrap();
    fs::write(&seal, exact_seal.strip_suffix(b"\n").unwrap()).unwrap();
    assert_protected("modified-finalization-seal");
    fs::write(&seal, exact_seal).unwrap();
    drop(held);

    fs::write(&artifact, b"tampered output").unwrap();
    assert_protected("changed-receipted-output");
    fs::write(&artifact, payload).unwrap();
    let unknown = current.join("scratch/live-summary/operator-input.txt");
    fs::write(&unknown, b"private input").unwrap();
    assert_protected("unknown-operator-file");
    assert_eq!(fs::read(&unknown).unwrap(), b"private input");
    fs::remove_file(&unknown).unwrap();

    // An authoritative review of the earlier run is created after approval. Revalidation must
    // preserve the checkout even though none of its bytes has changed.
    let prior = fixture.plan();
    let approved = fixture.approve(&prior);
    let review = serde_json::json!({"experiment":{"evidenceRefs":[{"kind":"run","reference":format!("feature-checkout/{}",previous.run_id)}],"resultEvidenceRefs":[],"baseline":{"evidenceRefs":[]},"observations":[]}}).to_string();
    fixture.fixture.database.transaction(|c| {
        c.execute("INSERT INTO review_records(record_id,revision,repository_id,window_start_ms,window_end_ms,record_json,actor,recorded_at_ms) VALUES('kept-review',1,'project-alpha',1,2,$1,'fixture',2)",[review])?;
        c.execute("INSERT INTO review_policies(repository_id,workstream_key,interval_ms,escalation_ms,active,window_start_ms,window_end_ms,last_receipt) VALUES('project-alpha','current-output',1,1,1,1,2,'kept-review@1')",[])?;
        Ok(())
    }).unwrap();
    fixture.assert_rejected(fixture.start(&prior, Some(approved.receipt_id)));
    assert_protected("retained-review");
    fixture.fixture.database.call(|c| {
        c.execute("UPDATE review_policies SET active=0 WHERE repository_id='project-alpha' AND workstream_key='current-output'",[])?;
        Ok(())
    }).unwrap();
    // A terminal plan keeps its original paths across successive registered moves.
    let origin = "/historical/terminal-original";
    let middle = "/historical/terminal-intermediate";
    let current_path = worktree.to_str().unwrap();
    let add_edge = |id: &str, old: &str, new: &str, revision: i64| {
        fixture.fixture.database.transaction(|c| {
            c.execute("INSERT INTO repository_relocations(relocation_id,project_id,repository_id,worktree_id,old_path,new_path,moves_repository_root,idempotency_key,request_json,fingerprint,native_json,state,checkout_revision,actor_uid,prepared_at,verified_at,committed_at)
                VALUES($1,'product','project-alpha','feature-checkout',$2,$3,false,$1,'{}',repeat('a',64),'{}','committed',$4,1000,'t','t','t')", params![id,old,new,revision])?;
            c.execute("INSERT INTO registry_path_aliases(old_path,repository_id,worktree_id,new_path,relocation_id,created_at)
                VALUES($1,'project-alpha','feature-checkout',$2,$3,'t')", params![old,new,id])?;
            Ok(())
        }).unwrap();
    };
    add_edge("first-move", origin, middle, 2);
    add_edge("second-move", middle, current_path, 3);
    let at_origin = |from: &str| {
        let mut plan = declared_plan.clone();
        plan.worktree_root = from.into();
        plan.current_dir = format!("{from}/.devcoordinator/test/current");
        plan.log_dir = format!("{from}/.devcoordinator/test/logs/runs/{}", summary.run_id);
        let held = store.open_current(worktree).unwrap().unwrap();
        store
            .write_plan(&held, &plan, actor.uid, actor.gid)
            .unwrap();
    };
    at_origin(middle);
    assert!(
        fixture
            .review_checkout_with_current_owners()
            .expect_plan("aged terminal directories")
            .targets[0]
            .blockers
            .is_empty()
    );
    at_origin(origin);
    let change = |sql: &str| {
        fixture
            .fixture
            .database
            .transaction(|c| {
                c.execute(sql, [])?;
                Ok(())
            })
            .unwrap();
    };

    change("UPDATE repository_relocations SET state='verified' WHERE relocation_id='first-move'");
    let pending = fixture.review_checkout_with_current_owners();
    assert_eq!(
        pending.job.error_code.as_deref(),
        Some("checkout_relocation_pending")
    );
    assert!(pending.plan.is_none() && current.is_dir());
    change("UPDATE repository_relocations SET state='cancelled' WHERE relocation_id='first-move'");
    assert_protected("cancelled-first-move");
    change("UPDATE repository_relocations SET state='committed' WHERE relocation_id='first-move'");
    change(
        "UPDATE repository_relocations SET checkout_revision=2 WHERE relocation_id='second-move'",
    );
    assert_protected("unordered-moves");
    change(
        "UPDATE repository_relocations SET checkout_revision=3 WHERE relocation_id='second-move'",
    );

    add_edge("ambiguous-move", "/historical/other-origin", middle, 2);
    assert_protected("two-predecessors");
    change("DELETE FROM registry_path_aliases WHERE relocation_id='ambiguous-move'");
    change("DELETE FROM repository_relocations WHERE relocation_id='ambiguous-move'");
    add_edge("cycle", current_path, origin, 4);
    assert_protected("cycle-through-registered-checkout");
    change("DELETE FROM registry_path_aliases WHERE relocation_id='cycle'");
    change("DELETE FROM repository_relocations WHERE relocation_id='cycle'");

    change(
        "INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at)
            VALUES('foreign-checkout','project-alpha','/historical/terminal-original','t','t')",
    );
    assert_protected("foreign-registered-path");
    change(
        "UPDATE worktrees SET worktree_path='/historical/foreign-path' WHERE worktree_id='foreign-checkout'",
    );
    change(
        "UPDATE repository_relocations SET worktree_id='foreign-checkout' WHERE relocation_id='first-move'",
    );
    assert_protected("foreign-relocation-receipt");
    change(
        "UPDATE repository_relocations SET worktree_id='feature-checkout' WHERE relocation_id='first-move'",
    );
    change(
        "UPDATE repository_relocations SET new_path='/historical/foreign-path' WHERE relocation_id='first-move'",
    );
    assert_protected("contradictory-relocation-destination");
    change(
        "UPDATE repository_relocations SET new_path='/historical/terminal-intermediate' WHERE relocation_id='first-move'",
    );

    let measured = fixture.review_checkout_with_current_owners();
    assert!(
        measured.expect_plan("after committed moves").targets[0]
            .blockers
            .is_empty(),
        "two committed moves must preserve the bound terminal plan"
    );
    let plan = fixture.plan();
    assert!(
        plan.targets[0].blockers.is_empty(),
        "{:?}",
        plan.targets[0].blockers
    );
    let approval = fixture.approve(&plan);
    let removed = fixture.execute(fixture.start(&plan, Some(approval.receipt_id)));
    assert!(matches!(
        removed.job.state,
        storage_api::JobState::Completed
    ));
    assert!(!worktree.exists());
}

#[path = "manual_interrupted_tests.rs"]
mod manual_interrupted_tests;

#[path = "expired_database_tests.rs"]
mod expired_database_tests;

#[path = "review_throughput_tests.rs"]
mod review_throughput_tests;

#[path = "safe_recovery_tests.rs"]
mod safe_recovery_tests;

#[path = "preserved_ignored_tests.rs"]
mod preserved_ignored_tests;
