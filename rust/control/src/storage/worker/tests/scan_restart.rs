//! Exercise the durable job and worker restart boundary with real PostgreSQL,
//! Git and files. Only Docker is isolated from this process.
use super::*;
use crate::{platform::FixedClock, storage::native::DiscoveryBudget};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

fn git(path: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(path)
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

fn service_at(fixture: &Fixture, at: i64) -> StorageService {
    let mut service = scan_service(fixture, Arc::new(ScanDocker::default()));
    service.clock = Arc::new(FixedClock(
        time::OffsetDateTime::from_unix_timestamp(at).unwrap(),
    ));
    service
}

fn prepare(fixture: &Fixture) -> Vec<PathBuf> {
    prepare_with_links(fixture, &["a", "b", "c"])
}

fn prepare_with_links(fixture: &Fixture, links: &[&str]) -> Vec<PathBuf> {
    let main = &fixture.repository;
    std::fs::create_dir(main.join("build")).unwrap();
    std::fs::write(main.join("build/source"), b"tracked").unwrap();
    git(main, &["init", "--quiet", "--initial-branch=main"]);
    git(main, &["add", "build/source"]);
    git(
        main,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let mut paths = vec![main.clone()];
    for name in links {
        let path = fixture._temporary.path().join(name);
        git(
            main,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ],
        );
        paths.push(path);
    }
    for path in &paths {
        std::fs::create_dir(path.join("dist")).unwrap();
        std::fs::write(path.join("dist/output"), b"data").unwrap();
    }
    fixture
        .database
        .call(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",
                [unsafe { libc::geteuid() } as i64],
            )?;
            Ok(())
        })
        .unwrap();
    paths
}

fn step(service: &StorageService, id: &str, cursor: &mut Option<ScanCursor>) -> bool {
    service
        .execute_scan_step(
            id,
            cursor,
            DiscoveryBudget {
                entries: 3,
                elapsed: Duration::from_millis(25),
            },
        )
        .unwrap()
}

fn interrupt_after(service: &StorageService, id: &str, root: &Path) {
    service.recover_jobs().unwrap();
    assert!(service.begin_job(id).unwrap().is_some());
    let mut cursor = None;
    for _ in 0..500 {
        assert!(!step(service, id, &mut cursor));
        let found = service.database.read(|c| Ok(c.query_row(
            "SELECT EXISTS(SELECT 1 FROM storage_scan_pages WHERE job_id=$1 AND record_json#>>'{locator,root}'=$2)",
            [id, root.to_str().unwrap()], |r|r.get::<_,bool>(0),
        )?)).unwrap();
        if found {
            // Dropping the cursor loses the entire in-memory traversal.
            return;
        }
    }
    panic!("worker failed to finish a checkout");
}

fn global(service: &StorageService) -> String {
    service
        .scan(
            api::Scan {
                repository_id: None,
                root: None,
                idempotency_key: "continue-global-scan".into(),
            },
            &system_caller(),
        )
        .unwrap()
        .job_id
}

fn through_sources(service: &StorageService, id: &str) -> Option<ScanCursor> {
    service.recover_jobs().unwrap();
    assert!(service.begin_job(id).unwrap().is_some());
    let mut cursor = None;
    for _ in 0..2500 {
        assert!(!step(service, id, &mut cursor));
        if cursor.as_ref().unwrap().discovery.phase() == "test_evidence" {
            return cursor;
        }
    }
    panic!("worker failed to finish its source roots");
}

fn finish(service: &StorageService, id: &str, mut cursor: Option<ScanCursor>) {
    for _ in 0..2500 {
        if step(service, id, &mut cursor) {
            break;
        }
    }
    let job = service.job(id).unwrap();
    assert!(matches!(job.state, api::JobState::Completed));
    assert_eq!(job.started_at_ms, Some(1_000_000));
    for _ in 0..50 {
        service.pending_jobs().unwrap();
        if service
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM storage_scan_passes WHERE job_id=$1)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap()
        {
            break;
        }
    }
    service
        .database
        .read(|c| {
            for table in [
                "storage_scan_passes",
                "storage_scan_pages",
                "storage_scan_tracked",
                "storage_scan_roots",
            ] {
                let count: i64 = c.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE job_id=$1"),
                    [id],
                    |r| r.get(0),
                )?;
                assert_eq!(count, 0, "private observations leaked from {table}");
            }
            Ok(())
        })
        .unwrap();
}

fn outputs(service: &StorageService) -> std::collections::BTreeMap<PathBuf, i64> {
    service.database.read(|c| {
        let mut query = c.prepare(
            "SELECT record_json#>>'{locator,path}', (record_json#>>'{artifact,verified_at_ms}')::bigint
             FROM storage_artifacts WHERE removed_at_ms IS NULL AND kind='build_output'",
        )?;
        Ok(query.query_map([], |r| Ok((PathBuf::from(r.get::<_,String>(0)?),r.get::<_,i64>(1)?)))?
            .collect::<Result<_,_>>()?)
    }).unwrap()
}

#[test]
fn resume_rechecks_checkout_and_exact_generated_directory() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));

    // The parent's directory, Git status, apparent size and mtime stay put.
    // Only the private entry evidence distinguishes this rewrite.
    let output = roots[0].join("dist/output");
    let before = std::fs::metadata(&output).unwrap().modified().unwrap();
    std::fs::write(&output, b"edit").unwrap();
    std::fs::File::open(&output)
        .unwrap()
        .set_modified(before)
        .unwrap();
    git(&roots[1], &["rm", "--cached", "-q", "build/source"]);
    git(
        &roots[2],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "new head",
            "--allow-empty",
        ],
    );
    let resumed = service_at(&fixture, 1100);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.len(), 5);
    for root in &roots[..3] {
        assert_eq!(observed[&root.join("dist")], 1_100_000);
    }
    assert_eq!(observed[&roots[1].join("build")], 1_100_000);
    assert_eq!(observed[&roots[3].join("dist")], 1_000_000);
}

#[test]
fn stale_and_unbound_observations_do_not_claim_current_coverage() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));
    // Simulate an older job-private observation and a lost page in a
    // different receipt. Neither may be inherited as complete.
    fixture.database.call(|c| {
        c.execute(
            "UPDATE storage_scan_pages SET root_key=NULL WHERE job_id=$1 AND record_json#>>'{locator,root}'=$2",
            [&id,roots[0].to_str().unwrap()],
        )?;
        c.execute(
            "DELETE FROM storage_scan_pages WHERE job_id=$1 AND record_json#>>'{locator,path}'=$2",
            [&id,roots[1].join("dist").to_str().unwrap()],
        )?;
        c.execute(
            "UPDATE storage_scan_roots SET captured_at_ms=0 WHERE job_id=$1 AND root_key IN
             (SELECT root_key FROM storage_scan_pages WHERE job_id=$1 AND record_json#>>'{locator,root}'=$2)",
            [&id,roots[2].to_str().unwrap()],
        )?;
        Ok(())
    }).unwrap();
    // Only the third receipt is expired. Both incomplete receipts still
    // require fresh work even within the ordinary two-hour inventory window.
    let resumed = service_at(&fixture, 7300);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.len(), 4);
    for root in &roots[..3] {
        assert_eq!(observed[&root.join("dist")], 7_300_000);
    }
    assert_eq!(observed[&roots[3].join("dist")], 1_000_000);
}

#[test]
fn global_discovery_continues_across_worker_restarts() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    // One dirty primary and a clean linked checkout with stale stat data.
    // Ordinary Git status would be allowed to refresh the latter's index.
    std::fs::write(roots[0].join("build/source"), b"local edit").unwrap();
    std::fs::write(roots[1].join(".gitignore"), b"dist/\n").unwrap();
    git(&roots[1], &["add", ".gitignore"]);
    git(
        &roots[1],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "ignore output",
        ],
    );
    std::fs::File::open(roots[1].join("build/source"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(100))
        .unwrap();
    let indexes = || {
        [".git/index", ".git/worktrees/a/index"].map(|relative| {
            let path = roots[0].join(relative);
            let m = std::fs::metadata(&path).unwrap();
            (
                m.dev(),
                m.ino(),
                m.ctime(),
                m.ctime_nsec(),
                hash(&std::fs::read(path).unwrap()),
            )
        })
    };
    let before = indexes();
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    interrupt_after(&first, &id, &roots[1]);
    drop(first);
    interrupt_after(&service_at(&fixture, 1100), &id, &roots[2]);
    let restored: i64 = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
        "SELECT count(*) FROM storage_scan_pages WHERE job_id=$1 AND pass=2 AND captured_pass=1",
        [&id],|r|r.get(0),
    )?)
        })
        .unwrap();
    assert_eq!(restored, 0, "new work must get a turn before replay");
    let resumed = service_at(&fixture, 1200);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.len(), roots.len());
    assert_eq!(indexes(), before, "discovery rewrote a Git index");
    for (root, at) in roots.iter().zip([1000, 1000, 1100, 1200]) {
        assert_eq!(
            observed[&root.join("dist")],
            at * 1000,
            "a worker restart must not replay completed checkouts or refresh their observations"
        );
        assert!(root.join("build/source").is_file());
    }
}

fn save_prior_output(
    service: &StorageService,
    root: &Path,
    relative: &str,
    name: &str,
    protected: bool,
) {
    let path = root.join(relative);
    let (device, inode) = crate::storage::fs::identity(&path).unwrap();
    let mut old = crate::storage::read_tests::record(name, service.now_ms());
    old.artifact.kind = api::Kind::BuildOutput;
    old.artifact.protected = protected;
    old.artifact.repository_id = Some("project-alpha".into());
    old.resource_key = format!("fs:{device}:{inode}");
    old.private_aliases.push(path.clone());
    old.locator = crate::storage::model::Locator::Directory {
        path,
        device,
        inode,
        root: root.into(),
        git_root: Some(root.into()),
    };
    crate::storage::read_tests::save(service, &old);
}

#[test]
fn interrupted_source_adoption_preserves_every_tracked_exception() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let primary = &roots[0];
    for index in 0..35 {
        let project = primary.join(format!("project-{index}"));
        std::fs::create_dir_all(project.join("build")).unwrap();
        std::fs::write(project.join("build/source"), b"tracked").unwrap();
        std::fs::create_dir(project.join("dist")).unwrap();
        std::fs::write(project.join("dist/output"), b"generated").unwrap();
        git(primary, &["add", project.join("build").to_str().unwrap()]);
    }
    let first = service_at(&fixture, 1000);
    for (name, relative, protected) in [
        ("prior-attribution", "build", false),
        ("protected-attribution", "project-1/build", true),
    ] {
        save_prior_output(&first, primary, relative, name, protected);
    }
    let id = global(&first);
    drop(through_sources(&first, &id));
    let interrupted = service_at(&fixture, 1100);
    interrupted.recover_jobs().unwrap();
    assert!(interrupted.begin_job(&id).unwrap().is_some());
    let mut cursor = None;
    let mut adopted = 0i64;
    for _ in 0..2500 {
        assert!(!step(&interrupted, &id, &mut cursor));
        adopted = fixture.database.read(|c|Ok(c.query_row(
            "SELECT count(*) FROM storage_scan_pages WHERE job_id=$1 AND pass=2 AND captured_pass=1 AND record_json#>>'{locator,root}'=$2",
            [&id,primary.to_str().unwrap()], |r|r.get(0),
        )?)).unwrap();
        if adopted != 0 {
            break;
        }
    }
    assert_eq!(adopted, crate::storage::scan_pages::PAGE as i64);
    // The primary has 71 source directories and 36 generated outputs.
    // Limits on database pages do not supersede a smaller native work budget.
    let turns = interrupted
        .job(&id)
        .unwrap()
        .scan_progress
        .unwrap()
        .steps_completed;
    assert!(
        turns >= 107_u64.div_ceil(3),
        "only {turns} turns for 107 inspected directories"
    );
    drop(cursor);
    let final_attempt = service_at(&fixture, 1200);
    let cursor = through_sources(&final_attempt, &id);
    fixture.database.read(|c| {
        let tracked:i64=c.query_row(
            "SELECT count(*) FROM storage_scan_tracked WHERE job_id=$1 AND pass=3",
            [&id],|r|r.get(0),
        )?;
        let rows:i64=c.query_row(
            "SELECT count(*) FROM storage_scan_pages WHERE job_id=$1 AND pass=3 AND captured_pass=1",
            [&id],|r|r.get(0),
        )?;
        assert_eq!(tracked,39);
        assert_eq!(rows,42);
        Ok(())
    }).unwrap();
    finish(&final_attempt, &id, cursor);
    for (name, removed) in [
        ("prior-attribution", true),
        ("protected-attribution", false),
    ] {
        let actual: bool = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT removed_at_ms IS NOT NULL FROM storage_artifacts WHERE artifact_id=$1",
                    [name],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(actual, removed);
    }
    assert!(primary.join("build/source").is_file());
}

#[test]
fn only_live_checkout_members_are_eligible_to_resume() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));
    git(
        &roots[0],
        &["worktree", "remove", "--force", roots[1].to_str().unwrap()],
    );
    let added = fixture._temporary.path().join("new");
    git(
        &roots[0],
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            added.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::create_dir(added.join("dist")).unwrap();
    std::fs::write(added.join("dist/output"), b"new").unwrap();
    // A Git entry still exists for b, but its physical checkout was replaced
    // with an alias to c. Do not follow it or inherit its historical pages.
    std::fs::rename(&roots[2], fixture._temporary.path().join("saved")).unwrap();
    std::os::unix::fs::symlink(&roots[3], &roots[2]).unwrap();
    let resumed = service_at(&fixture, 1100);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.len(), 3);
    assert_eq!(observed[&roots[0].join("dist")], 1_000_000);
    assert_eq!(observed[&roots[3].join("dist")], 1_000_000);
    assert_eq!(observed[&added.join("dist")], 1_100_000);
    let coverage: String = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT coverage_json FROM storage_scan_state WHERE singleton=1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(coverage.contains("source_discovery_unavailable"));
}

#[test]
fn observation_expiring_during_an_uninterrupted_pass_leaves_a_visible_gap() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let mut service = service_at(&fixture, 1000);
    let id = global(&service);
    let cursor = through_sources(&service, &id);
    service.clock = Arc::new(FixedClock(
        time::OffsetDateTime::from_unix_timestamp(8201).unwrap(),
    ));
    finish(&service, &id, cursor);
    assert_eq!(outputs(&service)[&roots[0].join("dist")], 1_000_000);
    let coverage: String = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT coverage_json FROM storage_scan_state WHERE singleton=1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(coverage.contains("source_observation_stale"));
}

#[test]
fn a_tracked_only_receipt_can_expire_during_publication() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let main = &roots[0];
    for path in &roots[1..] {
        git(
            main,
            &["worktree", "remove", "--force", path.to_str().unwrap()],
        );
    }
    std::fs::remove_file(main.join("dist/output")).unwrap();
    std::fs::remove_dir(main.join("dist")).unwrap();
    let first = service_at(&fixture, 1000);
    save_prior_output(&first, main, "build", "prior-output", false);
    let id = global(&first);
    drop(through_sources(&first, &id));
    let mut resumed = service_at(&fixture, 8199);
    let mut cursor = through_sources(&resumed, &id);
    for _ in 0..100 {
        if cursor.as_ref().unwrap().reconciliation.is_some() {
            break;
        }
        assert!(!step(&resumed, &id, &mut cursor));
    }
    assert!(cursor.as_ref().unwrap().reconciliation.is_some());
    // Nothing emitted a directory record. The original source observation
    // still expires, and cannot retire a changed classification.
    resumed.clock = Arc::new(FixedClock(
        time::OffsetDateTime::from_unix_timestamp(8201).unwrap(),
    ));
    git(main, &["rm", "--cached", "-q", "build/source"]);
    finish(&resumed, &id, cursor);
    let (gaps, kept): (String, bool) = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT coverage_json, EXISTS(SELECT 1 FROM storage_artifacts
             WHERE artifact_id='prior-output' AND removed_at_ms IS NULL)
             FROM storage_scan_state WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert!(
        gaps.contains("source_observation_stale") && kept,
        "coverage={gaps}, kept={kept}"
    );
}

#[test]
fn post_publication_interruption_resumes_only_private_page_reclamation() {
    let fixture = Fixture::new();
    prepare(&fixture);
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    let mut cursor = through_sources(&first, &id);
    for _ in 0..500 {
        let complete = step(&first, &id, &mut cursor);
        let committed = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT last_global_sequence > 0 FROM storage_scan_state WHERE singleton=1",
                    [],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap();
        if committed {
            if !complete {
                step(&first, &id, &mut cursor);
            }
            break;
        }
    }
    drop(cursor);
    let before = outputs(&first);
    assert_eq!(before.len(), 4);
    let recovered = service_at(&fixture, 1200);
    recovered.recover_jobs().unwrap();
    assert!(
        matches!(recovered.job(&id).unwrap().state, api::JobState::Completed),
        "a successful scan was requeued while discarding its private pages"
    );
    // A worker on an earlier version must not mistake an unfamiliar state
    // or a different job kind for a terminal scan it owns.
    fixture.database.call(|c| {
        for (marker, kind, state) in [
            ("aa-future-state", "scan", "paused_for_review"),
            ("aa-future-operation", "future_operation", "completed"),
        ] {
            c.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,
                actor,caller_uid,job_json,request_json,created_at_ms)
                SELECT $1,$2,$3,$1,request_sha256,actor,caller_uid,
                    job_json || jsonb_build_object('job_id',$1::text,'kind',$2::text,'state',$3::text),
                    request_json,created_at_ms FROM storage_jobs WHERE job_id=$4",
                [marker,kind,state,&id])?;
            c.execute("INSERT INTO storage_scan_passes(job_id,sequence,pass)
                SELECT $1,sequence,pass FROM storage_scan_passes WHERE job_id=$2", [marker,&id])?;
        }
        Ok(())
    }).unwrap();
    for _ in 0..12 {
        assert!(
            recovered
                .pending_jobs()
                .unwrap()
                .iter()
                .all(|(j, _)| j.job_id != id)
        );
        let cleaned = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM storage_scan_passes WHERE job_id=$1)",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap();
        if cleaned {
            assert_eq!(outputs(&recovered), before);
            let intact: i64 = fixture
                .database
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT count(*) FROM storage_scan_passes
                    WHERE job_id IN ('aa-future-state','aa-future-operation')",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(intact, 2, "reclaimed another operation's checkpoint");
            return;
        }
    }
    panic!("worker left private scan pages behind");
}

#[test]
fn source_change_during_multi_page_adoption_requires_recapture() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    for index in 0..35 {
        std::fs::create_dir_all(roots[0].join(format!("project-{index}/dist"))).unwrap();
    }
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));
    let interrupted = service_at(&fixture, 1100);
    interrupted.recover_jobs().unwrap();
    assert!(interrupted.begin_job(&id).unwrap().is_some());
    let mut cursor = None;
    for _ in 0..1000 {
        assert!(!step(&interrupted, &id, &mut cursor));
        let attached = fixture.database.read(|c|Ok(c.query_row(
            "SELECT EXISTS(SELECT 1 FROM storage_scan_pages WHERE job_id=$1 AND pass=2 AND captured_pass=1)",
            [&id],|r|r.get::<_,bool>(0),
        )?)).unwrap();
        if attached {
            git(&roots[0], &["rm", "--cached", "-q", "build/source"]);
            finish(&interrupted, &id, cursor);
            let observed = outputs(&interrupted);
            assert_eq!(
                observed.get(&roots[0].join("build")),
                Some(&1_100_000),
                "Git classification changed before the final saved page was attached"
            );
            assert_eq!(observed[&roots[0].join("dist")], 1_100_000);
            assert_eq!(observed[&roots[1].join("dist")], 1_000_000);
            return;
        }
    }
    panic!("a complete source was scanned again");
}

#[test]
fn nested_ignored_new_output_is_not_hidden_by_saved_root_stamps() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let primary = &roots[0];
    std::fs::create_dir(primary.join("project")).unwrap();
    std::fs::write(primary.join("project/source"), b"tracked").unwrap();
    std::fs::write(primary.join(".gitignore"), b"dist/\n").unwrap();
    git(primary, &["add", ".gitignore", "project/source"]);
    git(
        primary,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "project",
        ],
    );
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));
    let nested = primary.join("project/dist");
    let before = std::fs::metadata(primary).unwrap().modified().unwrap();
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("output"), b"new").unwrap();
    assert_eq!(
        std::fs::metadata(primary).unwrap().modified().unwrap(),
        before
    );
    let resumed = service_at(&fixture, 1100);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.get(&nested), Some(&1_100_000));
    assert_eq!(observed[&roots[1].join("dist")], 1_000_000);
}

#[test]
fn unavailable_current_use_probe_cannot_inherit_an_actionable_observation() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let active = roots[0].join(".pytest_cache");
    std::fs::create_dir(&active).unwrap();
    std::fs::write(active.join("CACHEDIR.TAG"), b"cache").unwrap();
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));

    // The test process cannot enumerate host consumers. Model the one prior
    // successful consumer observation a privileged worker could have left.
    fixture.database.call(|c| {
        let changed = c.execute(
            "UPDATE storage_scan_pages SET record_json=jsonb_set(record_json,'{blockers}','[]'::jsonb)
             WHERE job_id=$1 AND record_json#>>'{locator,path}'=$2
               AND record_json->'blockers' @> '[\"docker_observation_incomplete\"]'::jsonb",
            [&id,active.to_str().unwrap()],
        )?;
        assert_eq!(changed,1);
        Ok(())
    }).unwrap();
    let resumed = service_at(&fixture, 1100);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let blocked: bool = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT record_json->'blockers' @> '[\"docker_observation_incomplete\"]'::jsonb
         FROM storage_artifacts WHERE record_json#>>'{locator,path}'=$1",
                [active.to_str().unwrap()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(blocked, "a missing consumer inventory must block reuse");
    assert_eq!(outputs(&resumed)[&roots[1].join("dist")], 1_000_000);
}

#[test]
fn scoped_restart_checks_directories_without_rewalking_all_checkout_files() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let sources = roots[1].join("ordinary");
    std::fs::create_dir(&sources).unwrap();
    for index in 0..1800 {
        std::fs::write(sources.join(format!("source-{index}")), b"ordinary").unwrap();
    }
    let first = service_at(&fixture, 1000);
    let id = first
        .scan(
            api::Scan {
                repository_id: Some("project-alpha".into()),
                root: None,
                idempotency_key: "continue-scoped-scan".into(),
            },
            &system_caller(),
        )
        .unwrap()
        .job_id;
    drop(through_sources(&first, &id));
    let initial = first
        .job(&id)
        .unwrap()
        .scan_progress
        .unwrap()
        .steps_completed;
    let resumed = service_at(&fixture, 1100);
    let cursor = through_sources(&resumed, &id);
    let checked = resumed
        .job(&id)
        .unwrap()
        .scan_progress
        .unwrap()
        .steps_completed;
    eprintln!("source worker steps before restart={initial} after restart={checked}");
    assert!(initial >= 1200 && checked * 10 < initial);
    finish(&resumed, &id, cursor);
    assert_eq!(outputs(&resumed)[&roots[1].join("dist")], 1_000_000);
    let global: Option<u64> = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT last_scan_at_ms FROM storage_scan_state WHERE singleton=1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(global, None);
}

#[test]
fn changed_source_mid_traversal_does_not_publish_unsealed_rows() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    for index in 0..35 {
        std::fs::create_dir_all(roots[0].join(format!("project-{index}/dist"))).unwrap();
    }
    let service = service_at(&fixture, 1000);
    let id = global(&service);
    assert!(service.begin_job(&id).unwrap().is_some());
    let mut cursor = None;
    for _ in 0..1000 {
        assert!(!step(&service, &id, &mut cursor));
        let staged = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_scan_pages WHERE job_id=$1 AND pass=1)",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap();
        if staged {
            git(&roots[0], &["rm", "--cached", "-q", "build/source"]);
            finish(&service, &id, cursor);
            let observed = outputs(&service);
            assert_eq!(observed.len(), 3);
            assert!(!observed.contains_key(&roots[0].join("dist")));
            let coverage: String = fixture
                .database
                .read(|c| {
                    Ok(c.query_row(
                        "SELECT coverage_json FROM storage_scan_state WHERE singleton=1",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert!(coverage.contains("source_changed_during_discovery"));
            return;
        }
    }
    panic!("worker produced no staged observation");
}

#[test]
fn interrupted_large_checkouts_take_turns_without_reusing_unsealed_pages() {
    let fixture = Fixture::new();
    let roots = prepare_with_links(&fixture, &["a", "b"]);
    for (index, root) in roots.iter().enumerate() {
        // Even long, highly escaped names must stay inside the turn's byte budget.
        let prefix = if index == 2 {
            "\u{1}".repeat(240)
        } else {
            "project".into()
        };
        for n in 0..384 {
            std::fs::create_dir(root.join(format!("{prefix}-{n}"))).unwrap();
        }
    }
    let id = global(&service_at(&fixture, 1000));
    let mut order = Vec::new();
    let mut keys = Vec::new();
    for pass in 1..=6_i64 {
        let service = service_at(&fixture, 900 + 100 * pass);
        service.recover_jobs().unwrap();
        assert!(service.begin_job(&id).unwrap().is_some());
        let mut cursor = None;
        for _ in 0..1500 {
            assert!(!step(&service, &id, &mut cursor));
            let page =
                fixture
                    .database
                    .read(|c| {
                        c.query_row(
                        "SELECT root_key, jsonb_object_keys(coverage), octet_length(coverage::text)
                         FROM storage_scan_roots WHERE job_id=$1 AND pass=$2
                           AND root_key LIKE '%/directories/0' LIMIT 1",
                        crate::database::params![id, pass],
                        |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_,i32>(2)?)),
                    )
                    .optional()
                    .map_err(DatabaseError::from)
                    })
                    .unwrap();
            if let Some((key, path, bytes)) = page {
                assert!(bytes < 160 * 1024);
                keys.push(key.strip_suffix("/directories/0").unwrap().to_owned());
                let path = PathBuf::from(path);
                let index = roots
                    .iter()
                    .position(|root| path.starts_with(root))
                    .unwrap();
                order.push(index);
                // Change a previously enumerated subtree after losing the cursor.
                // Unsealed pages may affect order, never what gets inspected.
                if pass == 1 {
                    std::fs::create_dir(path.join("dist")).unwrap();
                    // Pre-upgrade jobs have real directory pages but no
                    // explicit start marker. They must yield too.
                    fixture
                        .database
                        .call(|c| {
                            assert_eq!(
                                c.execute(
                                    "DELETE FROM storage_scan_roots WHERE job_id=$1
                             AND pass=1 AND root_key LIKE '%/started'",
                                    [&id],
                                )?,
                                1
                            );
                            Ok(())
                        })
                        .unwrap();
                }
                break;
            }
        }
        assert_eq!(order.len(), pass as usize);
        assert!(outputs(&service).is_empty());
        let sealed: i64 = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM storage_scan_roots
                     WHERE job_id=$1 AND coverage ? 'records'",
                    [&id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(sealed, 0);
    }
    assert_eq!(
        order,
        [0, 1, 2, 0, 1, 2],
        "unsealed roots must yield to untouched and older siblings"
    );
    // Two very short attempts cannot even fill a directory page. The
    // second must still move past the first, without sealing any work.
    for (pass, expected) in [(7_i64, &keys[0]), (8, &keys[1])] {
        let service = service_at(&fixture, 900 + 100 * pass);
        service.recover_jobs().unwrap();
        assert!(service.begin_job(&id).unwrap().is_some());
        let mut cursor = None;
        let mut marker = None;
        for _ in 0..100 {
            assert!(!step(&service, &id, &mut cursor));
            marker = fixture
                .database
                .read(|c| {
                    c.query_row(
                        "SELECT root_key FROM storage_scan_roots WHERE job_id=$1 AND pass=$2",
                        crate::database::params![id, pass],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(DatabaseError::from)
                })
                .unwrap();
            if marker.is_some() {
                break;
            }
        }
        assert_eq!(marker.unwrap(), format!("{expected}/started"));
        assert!(outputs(&service).is_empty());
    }
    let resumed = service_at(&fixture, 1800);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed.len(), roots.len() + 1);
    assert!(observed.values().all(|at| *at == 1_800_000));
}

#[test]
fn dense_source_observation_and_recheck_use_bounded_directory_batches() {
    let fixture = Fixture::new();
    let roots = prepare_with_links(&fixture, &[]);
    for n in 0..1024 {
        std::fs::create_dir(roots[0].join(format!("package-{n}"))).unwrap();
    }
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    let observe = |service: &StorageService| {
        service.recover_jobs().unwrap();
        assert!(service.begin_job(&id).unwrap().is_some());
        let mut cursor = None;
        for turn in 1..=500 {
            assert!(
                !service
                    .execute_scan_step(
                        &id,
                        &mut cursor,
                        DiscoveryBudget {
                            entries: DISCOVERY_ENTRIES,
                            elapsed: Duration::from_millis(25)
                        },
                    )
                    .unwrap()
            );
            if cursor.as_ref().unwrap().discovery.phase() == "test_evidence" {
                return (turn, cursor);
            }
        }
        panic!("source discovery never reached its next phase");
    };
    let (initial, _) = observe(&first);
    let (pages, directories, bytes) = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*),sum((SELECT count(*) FROM jsonb_object_keys(coverage)))::bigint,
                            max(octet_length(coverage::text))
                     FROM storage_scan_roots WHERE job_id=$1 AND root_key LIKE '%/directories/%'",
                [&id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i32>(2)?,
                    ))
                },
            )?)
        })
        .unwrap();
    let resumed = service_at(&fixture, 1100);
    let (checked, cursor) = observe(&resumed);
    finish(&resumed, &id, cursor);
    eprintln!(
        "dense source directories={directories} chunks={pages} initial turns={initial} restart turns={checked} max bytes={bytes}"
    );
    assert!(directories >= 1024);
    assert_eq!(outputs(&resumed)[&roots[0].join("dist")], 1_000_000);
    assert!(bytes < 256 * 1024);
    assert!(
        pages <= 10,
        "a 32-record database page must not force a scheduler turn for every 32 directory stamps"
    );
}

#[test]
fn repeated_stale_restarts_advance_before_replaying_fresh_sources() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let first = service_at(&fixture, 1000);
    let id = global(&first);
    drop(through_sources(&first, &id));
    let mut pending = None;
    for (pass, clock, root) in [(2_i64, 8300, &roots[0]), (3, 8400, &roots[1])] {
        let service = service_at(&fixture, clock);
        service.recover_jobs().unwrap();
        assert!(service.begin_job(&id).unwrap().is_some());
        let mut cursor = None;
        for _ in 0..2500 {
            assert!(!step(&service, &id, &mut cursor));
            let counts = fixture.database.read(|c|Ok(c.query_row(
                "SELECT count(*) FILTER(WHERE captured_pass = pass AND record_json#>>'{locator,root}'=$3),
                        count(*) FILTER(WHERE captured_pass <> pass)
                 FROM storage_scan_pages WHERE job_id=$1 AND pass=$2",
                crate::database::params![id,pass,root.to_str().unwrap()],
                |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)),
            )?)).unwrap();
            assert_eq!(
                counts.1, 0,
                "fresh roots must yield to still-expired siblings"
            );
            if counts.0 > 0 {
                break;
            }
        }
        pending = Some((service, cursor));
    }
    let (resumed, cursor) = pending.unwrap();
    finish(&resumed, &id, cursor);
    let observed = outputs(&resumed);
    assert_eq!(observed[&roots[0].join("dist")], 8_300_000);
    for root in &roots[1..] {
        assert_eq!(observed[&root.join("dist")], 8_400_000);
    }
}

#[test]
fn old_consumer_snapshot_is_replaced_only_for_later_source_roots() {
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let docker = Arc::new(ScanDocker {
        empty_inventory: true,
        ..Default::default()
    });
    let mut service = scan_service(&fixture, docker.clone());
    service.clock = Arc::new(FixedClock(
        time::OffsetDateTime::from_unix_timestamp(1000).unwrap(),
    ));
    let id = global(&service);
    assert!(service.begin_job(&id).unwrap().is_some());
    let mut cursor = None;
    for _ in 0..500 {
        assert!(!step(&service, &id, &mut cursor));
        let staged = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_scan_pages WHERE job_id=$1 AND pass=1)",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .unwrap();
        if staged {
            break;
        }
    }
    assert_eq!(docker.calls.load(Ordering::SeqCst), 1);
    service.clock = Arc::new(FixedClock(
        time::OffsetDateTime::from_unix_timestamp(8201).unwrap(),
    ));
    finish(&service, &id, cursor);
    let observed = outputs(&service);
    assert_eq!(observed[&roots[0].join("dist")], 1_000_000);
    for root in &roots[1..] {
        assert_eq!(observed[&root.join("dist")], 8_201_000);
    }
}

#[test]
fn existing_ignored_review_is_rechecked_before_its_worktree_can_resume() {
    use crate::storage::model::{IgnoredReview, IgnoredReviewFile, Locator};
    let fixture = Fixture::new();
    let roots = prepare(&fixture);
    let first = service_at(&fixture, 1000);
    std::fs::write(roots[0].join(".git/info/exclude"), b"review.dat\n").unwrap();
    for root in &roots[1..3] {
        let path = root.join("review.dat");
        std::fs::write(&path, b"before").unwrap();
        let data = std::fs::metadata(&path).unwrap();
        let (device, inode) = crate::storage::fs::identity(root).unwrap();
        let locator = Locator::Directory {
            path: root.clone(),
            device,
            inode,
            root: root.clone(),
            git_root: Some(roots[0].clone()),
        };
        let id = crate::storage::stable_id("sa", json(&locator).unwrap().as_bytes());
        let mut old = crate::storage::read_tests::record(&id, first.now_ms());
        old.artifact.kind = api::Kind::Worktree;
        old.artifact.repository_id = Some("project-alpha".into());
        old.locator = locator;
        old.resource_key = format!("fs:{device}:{inode}");
        old.private_aliases.push(root.clone());
        old.ignored_review = Some(IgnoredReview {
            worktree_device: device,
            worktree_inode: inode,
            total_bytes: data.len(),
            files: vec![IgnoredReviewFile {
                path: "review.dat".into(),
                device: data.dev(),
                inode: data.ino(),
                size: data.len(),
                sha256: hash(b"before"),
            }],
        });
        crate::storage::read_tests::save(&first, &old);
    }
    let id = global(&first);
    drop(through_sources(&first, &id));
    let path = roots[1].join("review.dat");
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, b"edited").unwrap();
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(before)
        .unwrap();
    let resumed = service_at(&fixture, 1100);
    finish(&resumed, &id, through_sources(&resumed, &id));
    let observed = outputs(&resumed);
    assert_eq!(observed[&roots[1].join("dist")], 1_100_000);
    assert_eq!(observed[&roots[2].join("dist")], 1_000_000);
}
