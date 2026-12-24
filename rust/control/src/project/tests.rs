//! Acceptance regressions extend the existing real PostgreSQL fixture with
//! actual Git clones/worktrees. Existing control-plane/registry suites do not
//! express explicit multi-source products or clone-scoped cached projections.
use super::*;
use crate::{automation_test_support::Fixture, maintenance::Budget};
use devcoordinator2_api::ClientKind;
use std::{fs, process::Command, time::Duration};

mod bare_worktrees;

fn caller() -> Caller {
    Caller {
        via_edge: false,
        pid: std::process::id(),
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        client_kind: ClientKind::Codex,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    }
}
fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(path)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Project fixture",
            "-c",
            "user.email=project@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Git fixture failed: {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn initialize(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", "main"]);
    fs::write(path.join("source.txt"), "source\n").unwrap();
    git(path, &["add", "source.txt"]);
    git(path, &["commit", "-qm", "initial"]);
}
fn seed(f: &Fixture, id: &str, path: &Path, wid: &str) {
    f.database.transaction(|c|{c.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,$2,$1,'t',$3,'t')",params![id,path.to_string_lossy().into_owned(),caller().uid])?;c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,$2,$3,'t','t')",params![wid,id,path.to_string_lossy().into_owned()])?;Ok(())}).unwrap();
}
fn source(id: &str, physical: &[&str]) -> api::RepositoryInput {
    api::RepositoryInput {
        repository_id: id.into(),
        name: id.into(),
        github_url: None,
        default_branch: Some("main".into()),
        physical_repository_ids: physical.iter().map(|s| s.to_string()).collect(),
    }
}
fn configure(
    service: &ProjectService,
    f: &Fixture,
    name: &str,
    sources: Vec<api::RepositoryInput>,
) -> api::Status {
    service
        .configure(
            api::Configure {
                project_id: None,
                expected_revision: 0,
                name: name.into(),
                slug: name.to_ascii_lowercase(),
                roots: vec![api::RootInput {
                    kind: "source".into(),
                    label: "Sources".into(),
                    path: f._temporary.path().to_string_lossy().into_owned(),
                }],
                repositories: sources,
                bare_worktrees: vec![],
            },
            &caller(),
        )
        .unwrap()
}
fn drain(service: &ProjectService, project: &str, key: &str) {
    let result = drain_refresh(service, project, key);
    assert_eq!(result.state, "succeeded", "{result:?}");
}
fn drain_refresh(service: &ProjectService, project: &str, key: &str) -> api::Job {
    drain_refresh_kind(service, project, key, false)
}
fn drain_refresh_kind(
    service: &ProjectService,
    project: &str,
    key: &str,
    include_remote: bool,
) -> api::Job {
    let job = service
        .refresh(
            api::Refresh {
                project_id: project.into(),
                idempotency_key: key.into(),
                include_remote,
            },
            &caller(),
        )
        .unwrap();
    for _ in 0..512 {
        let mut budget = Budget::new(Duration::from_secs(10), 256, 1024 * 1024);
        let step = service.refresh_step(&mut budget);
        assert!(
            !matches!(step.status, crate::maintenance::JobStatus::Retry { .. }),
            "refresh unexpectedly retried"
        );
        let result = service
            .job(
                api::JobReference {
                    project_id: project.into(),
                    job_id: job.job_id.clone(),
                },
                &caller(),
            )
            .unwrap();
        if matches!(result.state.as_str(), "succeeded" | "failed" | "partial") {
            return result;
        }
    }
    panic!("refresh did not finish its bounded fixture inventory");
}

#[test]
fn equivalent_refreshes_preserve_concurrent_request_keys_and_bounded_aliases() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let mut input = source("project-alpha", &["project-alpha"]);
    input.github_url = Some("https://github.com/fixture-owner/fixture-project".into());
    let configured = configure(&service, &fixture, "Admission", vec![input]);
    let project = configured.project.project_id;
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let threads = (0..4)
        .map(|index| {
            let service = service.clone();
            let project = project.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                service
                    .refresh(
                        api::Refresh {
                            project_id: project,
                            idempotency_key: format!("parallel-{index}"),
                            include_remote: false,
                        },
                        &caller(),
                    )
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let jobs = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert!(jobs.iter().all(|job| job.job_id == jobs[0].job_id));
    let first = &jobs[0].job_id;
    let duplicates = (0..4)
        .map(|_| {
            let service = service.clone();
            let project = project.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                service
                    .refresh(
                        api::Refresh {
                            project_id: project,
                            idempotency_key: "same-key".into(),
                            include_remote: false,
                        },
                        &caller(),
                    )
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    assert!(
        duplicates
            .into_iter()
            .all(|thread| thread.join().unwrap().job_id == *first)
    );
    let refresh = |key: &str, include_remote| {
        service.refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: key.into(),
                include_remote,
            },
            &caller(),
        )
    };
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE project_jobs SET state='running' WHERE job_id=$1",
                [first],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(refresh("while-running", false).unwrap().job_id, *first);
    let remote = refresh("remote-intent", true).unwrap();
    assert_ne!(remote.job_id, *first);
    assert!(refresh("while-running", true).is_err());
    for _ in 0..8 {
        service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
        let current = service.status(reference(&project), &caller()).unwrap();
        if current.repositories.iter().any(|row| {
            row.github_observation
                .as_ref()
                .is_some_and(|observation| observation.job_id == remote.job_id)
        }) {
            break;
        }
    }
    let status = service.status(reference(&project), &caller()).unwrap();
    let github = status.repositories[0].github_observation.as_ref().unwrap();
    assert_eq!(github.job_id, remote.job_id);
    assert_eq!(github.state, "refreshing");
    assert!(
        github.last_success.is_none(),
        "queue admission cannot invent a receipt"
    );
    assert_eq!(
        drain_refresh(&service, &project, "parallel-0").job_id,
        *first
    );
    for key in [
        "parallel-0",
        "parallel-1",
        "parallel-2",
        "parallel-3",
        "same-key",
        "while-running",
    ] {
        assert_eq!(refresh(key, false).unwrap().job_id, *first, "{key}");
    }

    let capacity = refresh("capacity-start", false).unwrap();
    assert_ne!(
        capacity.job_id, *first,
        "completed work is not new pending work"
    );
    for index in 0..REFRESH_ALIAS_LIMIT {
        assert_eq!(
            refresh(&format!("capacity-{index}"), false).unwrap().job_id,
            capacity.job_id
        );
    }
    let overflow = refresh("capacity-overflow", false).unwrap();
    assert_ne!(
        overflow.job_id, capacity.job_id,
        "full alias storage requires honest distinct work"
    );
    for key in ["capacity-start", "capacity-0", "capacity-255"] {
        assert_eq!(
            refresh(key, false).unwrap().job_id,
            capacity.job_id,
            "{key}"
        );
    }
    assert_eq!(
        refresh("capacity-overflow", false).unwrap().job_id,
        overflow.job_id
    );
    let (actor, raw) = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT actor,cursor FROM project_jobs WHERE job_id=$1",
                [&capacity.job_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?)
        })
        .unwrap();
    let cursor: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let aliases = cursor["refresh_request_aliases"].as_array().unwrap();
    assert_eq!(aliases.len(), REFRESH_ALIAS_LIMIT);
    assert_eq!(actor, caller().actor());
    assert!(
        aliases
            .iter()
            .all(|alias| alias["actor"] == caller().actor())
    );
    let status = service.status(reference(&project), &caller()).unwrap();
    let commits = service
        .refresh_commits_page(
            api::CommitRefresh {
                project_id: project.clone(),
                branch_id: status.branches[0].branch_id.clone(),
                cursor: None,
                idempotency_key: "commits-after-equivalent-refreshes".into(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(commits.kind, "commits");
    assert_eq!(
        commits.state, "queued",
        "equivalent refreshes must leave admission room for visible history"
    );
}
fn reference(id: &str) -> api::Reference {
    api::Reference {
        project_id: id.into(),
    }
}
fn page(id: &str, limit: u16) -> api::Page {
    api::Page {
        project_id: id.into(),
        cursor: None,
        limit,
        query: None,
        lifecycle: None,
    }
}
fn all_branches(service: &ProjectService, project: &str) -> Vec<api::Branch> {
    let mut request = page(project, 100);
    let mut branches = Vec::new();
    for _ in 0..50 {
        let result = service.branches(request.clone(), &caller()).unwrap();
        branches.extend(result.branches);
        request.cursor = result.next_cursor;
        if request.cursor.is_none() {
            return branches;
        }
    }
    panic!("branch fixture pagination exceeded its bound");
}

mod refresh_progress;

fn visit_refresh_worker(fixture: &Fixture) {
    use crate::{
        automation_test_support::FixtureClock,
        control_plane::ControlPlane,
        maintenance::{JobStatus, Scheduler, jobs},
    };
    let plane = ControlPlane::with_adapters(
        fixture.config.clone(),
        fixture.database.clone(),
        Arc::new(|_: &crate::access::RouteAccessSection| Ok(())),
        Arc::new(FixtureClock),
    )
    .unwrap();
    let job = jobs::periodic(&plane)
        .into_iter()
        .find(|spec| spec.job.key() == "project-refresh")
        .unwrap();
    let scheduler = Scheduler::new(fixture.database.clone(), 1, 2).unwrap();
    let result = scheduler.visit_periodic(&job);
    scheduler.shutdown_and_join();
    assert_eq!(result.status, JobStatus::Complete);
    assert_eq!(result.rows, 1);
}

#[test]
fn independent_refreshes_take_turns_across_restarts_without_splitting_a_project() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let project = |name: &str, copies: usize| {
        let path = fixture._temporary.path().join(name);
        initialize(&path);
        seed(&fixture, name, &path, &format!("{name}-main"));
        for i in 0..copies {
            let copy = fixture._temporary.path().join(format!("{name}-{i}"));
            git(
                &path,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("topic-{i}"),
                    copy.to_str().unwrap(),
                ],
            );
        }
        configure(&service, &fixture, name, vec![source(name, &[name])])
            .project
            .project_id
    };
    let large = project("large", 5);
    let quick = project("quick", 0);
    let start = |id: &str, key: &str, include_remote| {
        service
            .refresh(
                api::Refresh {
                    project_id: id.into(),
                    idempotency_key: key.into(),
                    include_remote,
                },
                &caller(),
            )
            .unwrap()
    };
    let status = |job: &api::Job| {
        service
            .job(
                api::JobReference {
                    project_id: job.project_id.clone(),
                    job_id: job.job_id.clone(),
                },
                &caller(),
            )
            .unwrap()
    };
    // Recreate both the service and the actual worker. Only PostgreSQL can
    // carry the selection order or the individual scans between visits.
    let step = || visit_refresh_worker(&fixture);
    let first = start(&large, "local", false);
    step();
    let active = start(&large, "alias", false);
    assert_eq!(active.job_id, first.job_id);
    assert!(active.started_at.is_some());
    let sibling = start(&large, "remote", true);
    let later = start(&quick, "local", false);
    step();
    assert_eq!(
        status(&later).state,
        "running",
        "publish the other inventory before scanning every copy"
    );
    let visible = service.status(reference(&quick), &caller()).unwrap();
    assert_eq!(visible.checkouts.len(), 1);
    assert_eq!(visible.branches.len(), 1);
    assert_eq!(status(&first).revision, active.revision);
    assert_eq!(status(&sibling).state, "queued");

    let commits = service
        .refresh_commits_page(
            api::CommitRefresh {
                project_id: quick.clone(),
                branch_id: visible.branches[0].branch_id.clone(),
                cursor: None,
                idempotency_key: "visible-history".into(),
            },
            &caller(),
        )
        .unwrap();
    assert!(commits.refresh_progress.is_none());
    step();
    assert_eq!(status(&commits).state, "succeeded");
    assert_eq!(status(&first).revision, active.revision);
    // A concurrent alias attachment can lock a head. Its later sibling must
    // not start a second observation while the first one remains active.
    fixture
        .database
        .transaction(|c| {
            c.query_row(
                "SELECT job_id FROM project_jobs WHERE job_id=$1 FOR UPDATE",
                [&first.job_id],
                |_| Ok(()),
            )?;
            step();
            Ok(())
        })
        .unwrap();
    assert_eq!(status(&sibling).state, "queued");
    let progress = status(&later);
    step();
    let resumed = status(&first);
    assert!(resumed.revision > active.revision);
    assert_eq!(status(&later).revision, progress.revision);
    // Both other projects get a visit before the large one repeats. A
    // vanished source must still report its failure and retain its receipt.
    let offline = project("offline", 0);
    let lost = start(&offline, "lost", false);
    let root = fixture._temporary.path();
    fs::rename(root.join("offline"), root.join("moved")).unwrap();
    step();
    step();
    assert_eq!(status(&lost).state, "partial");
    assert!(status(&lost).error.is_some());
    assert_eq!(status(&later).state, "succeeded");
    assert_eq!(status(&first).state, "running");
    assert_eq!(status(&first).revision, resumed.revision);
    assert_eq!(status(&sibling).state, "queued");
    let finished = drain_refresh(&service, &large, "alias");
    assert_eq!(finished.state, "succeeded");
    assert_eq!(finished.job_id, first.job_id);
    assert_eq!(finished.queued_at, first.queued_at);
    assert_eq!(finished.started_at, active.started_at);
    let copies = service
        .status(reference(&large), &caller())
        .unwrap()
        .checkouts;
    assert_eq!(copies.len(), 6);
    assert!(
        copies
            .iter()
            .all(|copy| copy.registration_state == "registered" && copy.dirty == Some(false))
    );
    let last = drain_refresh_kind(&service, &large, "remote", true);
    assert_eq!(last.job_id, sibling.job_id);
    assert_eq!(last.state, "succeeded");
    assert_eq!(start(&offline, "lost", false).state, "partial");
    assert_eq!(
        start(&large, "local", false).finished_at,
        finished.finished_at
    );
}

fn worktree_page(
    service: &ProjectService,
    project: &str,
    caller: &Caller,
    selector: serde_json::Value,
) -> serde_json::Value {
    let mut scope = serde_json::json!({"project_id":project,"repository_id":"project-alpha"});
    scope
        .as_object_mut()
        .unwrap()
        .extend(selector.as_object().unwrap().clone());
    let request = serde_json::from_value(serde_json::json!({
        "repository_ids":["project-alpha"], "worktree_scope":scope
    }))
    .unwrap();
    let reply = serde_json::to_value(service.context(request, caller).unwrap()).unwrap();
    assert!(reply.get("repositories").is_none());
    let page = reply.get("worktree_page").unwrap();
    for row in page["worktrees"].as_array().unwrap() {
        assert_eq!(row.as_object().unwrap().len(), 5);
        assert!(row.get("branch_name").is_some());
        assert!(row.get("primary").unwrap().is_boolean());
        assert!(row.get("repository_id").unwrap().is_string());
        assert!(row.get("worktree_id").unwrap().is_string());
        assert!(row.get("access_role").unwrap().is_string());
    }
    page.clone()
}

#[test]
fn persistent_products_group_explicit_sources_and_clones_and_preserve_missing_intent() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let clone = fixture._temporary.path().join("clone");
    git(
        fixture._temporary.path(),
        &[
            "clone",
            "-q",
            fixture.repository.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    seed(&fixture, "physical-clone", &clone, "clone-checkout");
    let second = fixture._temporary.path().join("second");
    initialize(&second);
    seed(&fixture, "source-second", &second, "second-checkout");
    let unrelated = fixture._temporary.path().join("unrelated");
    initialize(&unrelated);
    seed(
        &fixture,
        "source-unrelated",
        &unrelated,
        "unrelated-checkout",
    );
    let linked = fixture._temporary.path().join("linked with spaces");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    fs::write(linked.join("untracked.txt"), "untracked\n").unwrap();
    git(
        &fixture.repository,
        &[
            "worktree",
            "lock",
            linked.to_str().unwrap(),
            "--reason",
            "fixture lock",
        ],
    );
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let product = configure(
        &service,
        &fixture,
        "Product",
        vec![
            source("project-alpha", &["project-alpha", "physical-clone"]),
            source("source-second", &["source-second"]),
        ],
    );
    let other = configure(
        &service,
        &fixture,
        "Other",
        vec![source("source-unrelated", &["source-unrelated"])],
    );
    assert_eq!(product.project.repository_count, 2);
    assert_eq!(product.project.checkout_count, 3);
    assert_eq!(product.project.local_bytes, None);
    drain(&service, &product.project.project_id, "first");
    let status = service
        .status(reference(&product.project.project_id), &caller())
        .unwrap();
    assert_eq!(status.checkouts.len(), 4);
    assert_eq!(status.repositories.len(), 2);
    let feature = status
        .branches
        .iter()
        .find(|b| b.branch_name == "feature")
        .unwrap();
    let linked_row = status
        .checkouts
        .iter()
        .find(|c| c.branch_name.as_deref() == Some("feature"))
        .unwrap();
    assert_eq!(linked_row.dirty, Some(true));
    assert!(!linked_row.can_remove);
    assert!(
        linked_row
            .protection_reasons
            .iter()
            .any(|r| r.contains("locked"))
    );
    let patch:api::BranchUpdate=serde_json::from_value(serde_json::json!({"project_id":status.project.project_id,"branch_id":feature.branch_id,"expected_revision":feature.revision,"intent":"Finish user workflow","owner":"Agent","task_id":"spec","lifecycle":"paused"})).unwrap();
    let edited = service.update_branch(patch.clone(), &caller()).unwrap();
    assert_eq!(edited.intent.as_deref(), Some("Finish user workflow"));
    assert!(service.update_branch(patch, &caller()).is_err());
    let clear:api::BranchUpdate=serde_json::from_value(serde_json::json!({"project_id":status.project.project_id,"branch_id":edited.branch_id,"expected_revision":edited.revision,"owner":null})).unwrap();
    let edited = service.update_branch(clear, &caller()).unwrap();
    assert_eq!(edited.owner, None);
    assert!(edited.intent.is_some());
    let invalid:api::BranchUpdate=serde_json::from_value(serde_json::json!({"project_id":status.project.project_id,"branch_id":edited.branch_id,"expected_revision":edited.revision,"lifecycle":"retired"})).unwrap();
    assert!(service.update_branch(invalid, &caller()).is_err());
    let wid = linked_row.worktree_id.clone();
    let select = |scope| worktree_page(&service, &product.project.project_id, &caller(), scope);
    let visible = select(serde_json::json!({}));
    let rows = visible["worktrees"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(visible["next_worktree_id"].is_null());
    assert_eq!(rows.iter().filter(|r| r["primary"] == true).count(), 1);
    let primary = rows.iter().find(|r| r["primary"] == true).unwrap();
    assert_eq!(primary["repository_id"], "project-alpha");
    assert_eq!(primary["branch_name"], "main");
    let filtered = select(serde_json::json!({"query":"EaTuR"}));
    assert_eq!(
        filtered["worktrees"],
        serde_json::json!([{
            "repository_id":"project-alpha","worktree_id":wid,
            "branch_name":"feature","primary":false,"access_role":"administrator"
        }])
    );
    assert_eq!(filtered, select(serde_json::json!({"worktree_id":wid})));
    let clone_page = select(serde_json::json!({"query":"PHYSICAL-CLONE"}));
    assert_eq!(
        clone_page["worktrees"],
        serde_json::json!([{
            "repository_id":"physical-clone","worktree_id":"clone-checkout",
            "branch_name":"main","primary":false,"access_role":"administrator"
        }])
    );
    for selector in [
        serde_json::json!({"query":"%"}),
        serde_json::json!({"worktree_id":"second-checkout"}),
        serde_json::json!({"project_id":other.project.project_id}),
        serde_json::json!({"worktree_id":"unknown"}),
    ] {
        assert_eq!(select(selector)["worktrees"], serde_json::json!([]));
    }
    fs::remove_dir_all(&linked).unwrap();
    drain(&service, &status.project.project_id, "missing");
    assert_eq!(
        select(serde_json::json!({"worktree_id":wid}))["worktrees"],
        serde_json::json!([])
    );
    let recreated = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = recreated
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    assert_eq!(
        status
            .branches
            .iter()
            .find(|b| b.branch_id == edited.branch_id)
            .unwrap()
            .intent
            .as_deref(),
        Some("Finish user workflow")
    );
    assert!(
        status
            .branches
            .iter()
            .find(|b| b.branch_id == edited.branch_id)
            .unwrap()
            .worktree_ids
            .is_empty(),
        "a missing checkout remains in history but is not an actionable local copy"
    );
    assert_eq!(
        status
            .checkouts
            .iter()
            .find(|c| c.worktree_id == wid)
            .unwrap()
            .exists,
        Some(false)
    );
    assert!(
        service
            .status(reference(&other.project.project_id), &caller())
            .unwrap()
            .branches
            .is_empty()
    );
    let first = service
        .branches(page(&status.project.project_id, 1), &caller())
        .unwrap();
    assert!(first.next_cursor.is_some());
    let mut next = page(&status.project.project_id, 1);
    next.cursor = first.next_cursor.clone();
    assert_ne!(
        first.branches[0].branch_id,
        service.branches(next.clone(), &caller()).unwrap().branches[0].branch_id
    );
    next.project_id = other.project.project_id.clone();
    assert!(service.branches(next, &caller()).is_err());
    let context = service
        .context(
            api::Context {
                repository_ids: vec!["physical-clone".into()],
                include_worktrees: false,
                after_worktree_id: None,
                worktree_scope: None,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(context.memberships[0].source_repository_id, "project-alpha");
    assert!(context.repositories.is_empty());
    assert!(
        serde_json::to_value(&context)
            .unwrap()
            .get("worktree_page")
            .is_none()
    );
    for invalid in [
        serde_json::json!({"repository_ids":["physical-clone"]}),
        serde_json::json!({"repository_ids":["project-alpha","physical-clone"]}),
        serde_json::json!({"include_worktrees":true}),
        serde_json::json!({"after_worktree_id":"first"}),
        serde_json::json!({"worktree_scope":{"project_id":"p","repository_id":"project-alpha","worktree_id":"i","after_worktree_id":"a"}}),
        serde_json::json!({"worktree_scope":{"project_id":"p","repository_id":"project-alpha","worktree_id":"i","query":"x"}}),
        serde_json::json!({"worktree_scope":{"project_id":"p","repository_id":"project-alpha","query":"a".repeat(201)}}),
        serde_json::json!({"worktree_scope":{"project_id":"p","repository_id":"project-alpha","worktree_id":"../path"}}),
    ] {
        let mut input = serde_json::json!({"repository_ids":["project-alpha"], "worktree_scope":{"project_id":"p","repository_id":"project-alpha"}});
        input
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        let request = serde_json::from_value(input).unwrap();
        assert_eq!(
            service.context(request, &caller()).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }
    let invalid_cursor: api::Context = serde_json::from_value(serde_json::json!({
        "repository_ids":["physical-clone","project-alpha"],"include_worktrees":true,"after_worktree_id":"clone-checkout"
    })).unwrap();
    assert!(service.context(invalid_cursor, &caller()).is_err());
    let lookup = |id: &str, after: Option<&str>| {
        let request = serde_json::from_value(serde_json::json!({
            "repository_ids":[id], "include_worktrees":true, "after_worktree_id":after
        }))
        .unwrap();
        let context = service.context(request, &caller()).unwrap();
        serde_json::to_value(context).unwrap()["repositories"][0].clone()
    };
    let child = lookup("physical-clone", None);
    assert_eq!(child["parent_repository_id"], "project-alpha");
    assert_eq!(child["worktree_ids"], serde_json::json!(["clone-checkout"]));
    assert_eq!(child["access_role"], "administrator");
    assert!(lookup("project-alpha", None)["parent_repository_id"].is_null());
    // A deployment snapshot can appear in the same Git worktree inventory
    // while remaining unreadable to this source's registered owner. Retain
    // that copy as unavailable without losing readable branches or intent.
    let unavailable = fixture._temporary.path().join("unavailable-snapshot");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "snapshot",
            unavailable.to_str().unwrap(),
        ],
    );
    git(&fixture.repository, &["branch", "new-readable-branch"]);
    assert!(
        git(
            &fixture.repository,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        )
        .contains("new-readable-branch")
    );
    use std::os::unix::fs::PermissionsExt;
    let permissions = fs::metadata(&unavailable).unwrap().permissions();
    fs::set_permissions(&unavailable, fs::Permissions::from_mode(0o0)).unwrap();
    let unavailable_job = drain_refresh(&service, &status.project.project_id, "unavailable-copy");
    fs::set_permissions(&unavailable, permissions).unwrap();
    assert_eq!(unavailable_job.state, "partial");
    let reason = unavailable_job.error.as_deref().unwrap();
    assert!(
        reason.contains("project-alpha") && reason.contains("checkout"),
        "{reason}"
    );
    assert!(
        reason.contains("retry") && !reason.contains("unavailable-snapshot"),
        "{reason}"
    );
    let partial = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    assert!(
        partial
            .branches
            .iter()
            .any(|b| b.branch_name == "new-readable-branch")
    );
    assert_eq!(
        partial
            .branches
            .iter()
            .find(|b| b.branch_id == edited.branch_id)
            .unwrap()
            .intent
            .as_deref(),
        Some("Finish user workflow")
    );
    let unavailable_copy = partial
        .checkouts
        .iter()
        .find(|c| c.absolute_path.as_deref() == unavailable.to_str())
        .unwrap();
    assert_eq!(unavailable_copy.registration_state, "unregistered");
    assert_eq!(
        select(serde_json::json!({"worktree_id":unavailable_copy.worktree_id}))["worktrees"],
        serde_json::json!([])
    );
    assert_eq!(unavailable_copy.dirty, None);
    assert_eq!(unavailable_copy.local_bytes, None);
    assert!(partial.storage.unmeasured_count > 0);
    let healthy = partial
        .repositories
        .iter()
        .find(|s| s.repository_id == "source-second")
        .unwrap();
    assert!(healthy.error.is_none());
    assert!(healthy.last_success.is_some());
    let incomplete = partial
        .repositories
        .iter()
        .find(|s| s.repository_id == "project-alpha")
        .unwrap();
    assert!(incomplete.error.is_some());
    assert_eq!(
        incomplete.last_success,
        status
            .repositories
            .iter()
            .find(|s| s.repository_id == "project-alpha")
            .unwrap()
            .last_success
    );
    assert!(!unavailable_copy.can_remove);
    assert!(
        unavailable_copy
            .protection_reasons
            .iter()
            .any(|r| r == "checkout inspection unavailable")
    );
    // Registration can finish between an inventory read and an operator editing the roots.
    let registration = service
        .registry
        .register(&unavailable, caller().uid, caller().gid)
        .unwrap();
    let project = &partial.project;
    service
        .configure(
            api::Configure {
                project_id: Some(project.project_id.clone()),
                expected_revision: project.revision,
                name: project.name.clone(),
                slug: project.slug.clone(),
                roots: vec![api::RootInput {
                    kind: "source".into(),
                    label: "Sources".into(),
                    path: fixture._temporary.path().to_string_lossy().into_owned(),
                }],
                repositories: vec![
                    source("project-alpha", &["project-alpha", "physical-clone"]),
                    source("source-second", &["source-second"]),
                ],
                bare_worktrees: vec![],
            },
            &caller(),
        )
        .unwrap();
    let alias = service
        .checkout(
            api::CheckoutItem {
                project_id: project.project_id.clone(),
                worktree_id: unavailable_copy.worktree_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(alias.worktree_id, registration.worktree_id);
    drain(&service, &status.project.project_id, "available-copy");
    let recovered = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    let available_copy = recovered
        .checkouts
        .iter()
        .find(|c| {
            c.worktree_id == unavailable_copy.worktree_id
                || c.absolute_path == unavailable_copy.absolute_path
        })
        .unwrap();
    assert_eq!(available_copy.registration_state, "registered");
    let restored = select(serde_json::json!({"worktree_id":registration.worktree_id}));
    assert_eq!(restored["worktrees"][0]["branch_name"], "snapshot");
    assert_eq!(
        select(serde_json::json!({"worktree_id":unavailable_copy.worktree_id}))["worktrees"],
        serde_json::json!([])
    );
    let before_paging = select(serde_json::json!({}));
    // The primary, approved clone and restored registration survive. The
    // removed linked worktree and the earlier alias are not selections.
    assert_eq!(before_paging["worktrees"].as_array().unwrap().len(), 3);
    assert_eq!(available_copy.dirty, Some(false));
    assert!(
        !available_copy
            .protection_reasons
            .iter()
            .any(|r| r == "checkout inspection unavailable")
    );
    // Removing Git metadata proves the normal read paths use only persisted data.
    fs::rename(
        fixture.repository.join(".git"),
        fixture.repository.join(".git.offline"),
    )
    .unwrap();
    assert_eq!(
        service
            .status(reference(&status.project.project_id), &caller())
            .unwrap()
            .project
            .project_id,
        status.project.project_id
    );
    assert_eq!(
        service
            .list(api::List::default(), &caller())
            .unwrap()
            .projects
            .len(),
        2
    );
    // Historical claims can refer to the same parent from multiple
    // projects. Different parents cannot be resolved by order or path.
    fixture.database.transaction(|c| {
        c.execute("INSERT INTO project_sources(project_id,repository_id,name) VALUES($1,'project-alpha','Shared')", [&other.project.project_id])?;
        c.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES($1,'project-alpha','physical-clone')", [&other.project.project_id])?;
        c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) SELECT 'page-'||i,'physical-clone','/fixture/page-'||i,'t','t' FROM generate_series(1,35) i", [])?;
        Ok(())
    }).unwrap();
    let page = lookup("physical-clone", None);
    assert_eq!(page["parent_repository_id"], "project-alpha");
    let first = page["worktree_ids"].as_array().unwrap();
    let cursor = page["next_worktree_id"].as_str().unwrap();
    assert_eq!(first.last().unwrap(), cursor);
    let next = lookup("physical-clone", Some(cursor));
    assert!(next["next_worktree_id"].is_null());
    let all: BTreeSet<_> = first
        .iter()
        .chain(next["worktree_ids"].as_array().unwrap())
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(all.len(), 36);
    // Registrations made between refreshes must still appear. The child
    // shares one ordered page with its source, including for a search.
    for (query, expected) in [(None, 38), (Some("PAGE-"), 35)] {
        let first = select(serde_json::json!({"query":query}));
        let cursor = first["next_worktree_id"].as_str().unwrap();
        let entries = first["worktrees"].as_array().unwrap();
        assert_eq!(entries.len(), 32);
        assert_eq!(entries.last().unwrap()["worktree_id"], cursor);
        let second = select(serde_json::json!({"query":query,"after_worktree_id":cursor}));
        assert!(second["next_worktree_id"].is_null());
        let rows: Vec<_> = entries
            .iter()
            .chain(second["worktrees"].as_array().unwrap())
            .collect();
        assert_eq!(rows.len(), expected);
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["worktree_id"].as_str() < pair[1]["worktree_id"].as_str())
        );
        for row in rows
            .iter()
            .filter(|row| row["worktree_id"].as_str().unwrap().starts_with("page-"))
        {
            assert!(row["branch_name"].is_null());
            assert_eq!(row["primary"], false);
        }
        let last = rows.last().unwrap();
        let exact = select(serde_json::json!({"worktree_id":last["worktree_id"]}));
        assert_eq!(exact["worktrees"], serde_json::json!([last]));
        assert!(exact["next_worktree_id"].is_null());
        assert!(!first.to_string().contains("/fixture/"));
    }
    let child_page = || select(serde_json::json!({"worktree_id":"clone-checkout"}));
    fixture.database.transaction(|c| {
        c.execute("UPDATE project_branch_observations SET local_present=false WHERE project_id=$1 AND physical_repository_id='physical-clone'", [&product.project.project_id])?;
        Ok(())
    }).unwrap();
    assert!(child_page()["worktrees"][0]["branch_name"].is_null());
    assert!(
        select(serde_json::json!({"query":"main"}))["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["repository_id"] == "project-alpha")
    );
    for id in ["physical-clone", "project-alpha"] {
        fixture
            .database
            .transaction(|c| {
                c.execute(
                    "UPDATE repositories SET archived_at='t' WHERE repository_id=$1",
                    [id],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(child_page()["worktrees"], serde_json::json!([]));
        fixture
            .database
            .transaction(|c| {
                c.execute(
                    "UPDATE repositories SET archived_at=NULL WHERE repository_id=$1",
                    [id],
                )?;
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(
        child_page()["worktrees"][0]["worktree_id"],
        "clone-checkout"
    );
    fixture.database.transaction(|c| {
        c.execute("UPDATE project_repository_memberships SET repository_id='source-unrelated' WHERE project_id=$1 AND physical_repository_id='physical-clone'", [&other.project.project_id])?;
        Ok(())
    }).unwrap();
    assert!(lookup("physical-clone", None)["parent_repository_id"].is_null());
    assert_eq!(child_page()["worktrees"], serde_json::json!([]));
}

#[test]
fn remote_pages_persist_and_keep_source_failures_independent() {
    use super::github::tests::{Fixture as HttpFixture, Step};
    use serde_json::json;
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1 WHERE repository_id='project-alpha'",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    for index in 0..100 {
        git(
            &fixture.repository,
            &["branch", &format!("feature/{index}")],
        );
    }
    let missing = fixture._temporary.path().join("missing-historical-source");
    seed(&fixture, "missing-historical", &missing, "missing-checkout");
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let mut remote_source = source("project-alpha", &["project-alpha"]);
    remote_source.github_url = Some("https://github.com/fixture-owner/fixture-project".into());
    let configured = configure(
        &service,
        &fixture,
        "Remote",
        vec![
            remote_source,
            source("missing-historical", &["missing-historical"]),
        ],
    );
    let project = &configured.project.project_id;
    assert_eq!(
        drain_refresh(&service, project, "local-before-remote").state,
        "partial"
    );
    let local = all_branches(&service, project);
    assert_eq!(local.len(), 101);
    let edited = service
        .update_branch(
            serde_json::from_value(json!({
                "project_id": project, "branch_id": local[0].branch_id,
                "expected_revision": local[0].revision, "intent":"Keep this feature intent"
            }))
            .unwrap(),
            &caller(),
        )
        .unwrap();
    let rows = local
        .iter()
        .map(|branch| {
            json!({
                "name":branch.branch_name,"commit":{"sha":branch.head},"protected":false
            })
        })
        .collect::<Vec<_>>();
    let root = "/repos/fixture-owner/fixture-project";
    let repository = json!({"owner":{"login":"fixture-owner"},"name":"fixture-project","default_branch":"main","node_id":"R_fixture"});
    let response_started = Arc::new(tokio::sync::Notify::new());
    let response_release = Arc::new(tokio::sync::Notify::new());
    let mut steps = vec![
        Step::get(root, repository.clone()).gated(response_started.clone(), response_release.clone()),
        Step::get(format!("{root}/branches?per_page=100&page=1"), json!(&rows[..100]))
            .header("Link", "<{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"next\", <{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"last\""),
        Step::get(format!("{root}/branches?per_page=100&page=2"), json!(&rows[100..]))
            .header("Link", "<{origin}/repositories/42/branches?per_page=100&page=1>; rel=\"prev\""),
        Step::get(format!("{root}/branches?per_page=100&page=1"), json!(&rows[..100]))
            .header("Link", "<{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"next\", <{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"last\""),
        Step::get(format!("{root}/branches?per_page=100&page=2"), json!(&rows[100..]))
            .header("Link", "<{origin}/repositories/42/branches?per_page=100&page=1>; rel=\"prev\""),
    ];
    // The persisted branch IDs determine refresh order; retain exact HTTP
    // request matching in the shared adapter fixture, including every head.
    for branch in &local {
        let mut url = reqwest::Url::parse(&format!("http://fixture.invalid{root}/pulls")).unwrap();
        url.query_pairs_mut().extend_pairs([
            ("per_page", "100"),
            ("page", "1"),
            ("state", "all"),
            ("head", &format!("fixture-owner:{}", branch.branch_name)),
            ("sort", "updated"),
            ("direction", "desc"),
        ]);
        steps.push(Step::get(
            format!("{}?{}", url.path(), url.query().unwrap()),
            json!([]),
        ));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let snapshot = fixture._temporary.path().join("owner-unavailable-snapshot");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            snapshot.to_str().unwrap(),
        ],
    );
    use std::os::unix::fs::PermissionsExt;
    let permissions = fs::metadata(&snapshot).unwrap().permissions();
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o0)).unwrap();
    let remote = runtime.block_on(HttpFixture::start(steps));
    let service = service.with_github(remote.client());
    let worker = {
        let service = service.clone();
        let project = project.clone();
        std::thread::spawn(move || drain_refresh_kind(&service, &project, "remote-complete", true))
    };
    let entered = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), response_started.notified()).await
    });
    let shared = entered.is_ok().then(|| {
        service.refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: "during-remote-read".into(),
                include_remote: true,
            },
            &caller(),
        )
    });
    response_release.notify_one();
    let finished = worker.join();
    fs::set_permissions(&snapshot, permissions).unwrap();
    if entered.is_err() {
        drop(remote);
        panic!("remote worker did not reach the gated HTTP boundary: {finished:?}");
    }
    let job = finished.unwrap();
    runtime.block_on(remote.finish());
    let during_remote = shared.unwrap().unwrap();
    assert_eq!(during_remote.job_id, job.job_id);
    assert!(during_remote.error.is_none());
    let progress = during_remote.refresh_progress.unwrap();
    assert_eq!(progress.phase, api::RefreshPhase::GithubBranches);
    assert!(progress.incomplete && progress.last_progress_at.is_some());
    let done = job.refresh_progress.as_ref().unwrap();
    assert_eq!(done.phase, api::RefreshPhase::Complete);
    assert_eq!(done.remote_branch_pages, 4);
    assert!(
        done.failures
            .iter()
            .any(|f| f.physical_repository_id.as_deref() == Some("missing-historical"))
    );
    assert!(
        done.failures.iter().any(
            |f| f.physical_repository_id.as_deref() == Some("project-alpha")
                && f.worktree_id.is_some()
        )
    );
    assert_ne!(done.last_progress_at, progress.last_progress_at);
    assert_eq!(
        service
            .refresh(
                api::Refresh {
                    project_id: project.clone(),
                    idempotency_key: "during-remote-read".into(),
                    include_remote: true
                },
                &caller()
            )
            .unwrap()
            .job_id,
        job.job_id,
        "worker persistence must retain an alias admitted during HTTP"
    );
    assert_eq!(
        job.state, "partial",
        "the separate missing source stays unavailable"
    );
    let observed = service.status(reference(project), &caller()).unwrap();
    let healthy = observed
        .repositories
        .iter()
        .find(|s| s.repository_id == "project-alpha")
        .unwrap();
    assert_eq!(healthy.refresh_state, "failed");
    assert!(healthy.error.is_some(), "local coverage remains incomplete");
    assert!(healthy.last_success.is_some());
    let github = healthy.github_observation.as_ref().unwrap();
    assert_eq!(github.job_id, job.job_id);
    assert_eq!(github.state, "fresh");
    assert!(github.last_success.is_some());
    // A later local failure must not replace the independently observed
    // GitHub receipt with a job that never contacted the remote.
    let restored_permissions = fs::metadata(&snapshot).unwrap().permissions();
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o000)).unwrap();
    let local_attempt = drain_refresh(&service, project, "local-after-remote");
    fs::set_permissions(&snapshot, restored_permissions).unwrap();
    assert_eq!(local_attempt.state, "partial");
    let local_status = service.status(reference(project), &caller()).unwrap();
    let source = local_status
        .repositories
        .iter()
        .find(|row| row.repository_id == "project-alpha")
        .unwrap();
    assert!(
        source
            .error
            .as_deref()
            .is_some_and(|error| error.contains("inspection"))
    );
    assert_eq!(source.github_observation.as_ref(), Some(github));
    let unavailable = observed
        .repositories
        .iter()
        .find(|s| s.repository_id == "missing-historical")
        .unwrap();
    assert_eq!(unavailable.refresh_state, "failed");
    assert!(unavailable.last_success.is_none());
    let branches = all_branches(&service, project);
    assert_eq!(branches.len(), 101);
    assert!(
        branches
            .iter()
            .all(|branch| branch.remote_present == Some(true))
    );

    let pending = service
        .refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: "remote-unavailable".into(),
                include_remote: true,
            },
            &caller(),
        )
        .unwrap();
    let queued = service.status(reference(project), &caller()).unwrap();
    let queued_github = queued
        .repositories
        .iter()
        .find(|row| row.repository_id == "project-alpha")
        .unwrap()
        .github_observation
        .as_ref()
        .unwrap();
    assert!(queued.refreshing);
    assert_eq!(
        queued_github.job_id, github.job_id,
        "a copied queue seed is not a new receipt"
    );
    assert_eq!(queued_github.state, "fresh");
    assert_eq!(queued_github.last_success, github.last_success);
    // Existing deployments may already contain queued/running null cursors.
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE project_jobs SET cursor=NULL,state='running' WHERE job_id=$1",
                [&pending.job_id],
            )?;
            Ok(())
        })
        .unwrap();
    let legacy = service.status(reference(project), &caller()).unwrap();
    assert_eq!(
        legacy
            .repositories
            .iter()
            .find(|row| row.repository_id == "project-alpha")
            .unwrap()
            .github_observation
            .as_ref()
            .unwrap()
            .job_id,
        github.job_id
    );
    service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    let started = service.status(reference(project), &caller()).unwrap();
    let attempt = started
        .repositories
        .iter()
        .find(|row| row.repository_id == "project-alpha")
        .unwrap()
        .github_observation
        .as_ref()
        .unwrap();
    assert_eq!(attempt.job_id, pending.job_id);
    assert_eq!(attempt.state, "refreshing");
    assert_eq!(
        attempt.last_success, github.last_success,
        "an attempt retains historical success without renewing it"
    );
    assert_eq!(
        branches
            .iter()
            .find(|b| b.branch_id == edited.branch_id)
            .unwrap()
            .intent
            .as_deref(),
        Some("Keep this feature intent")
    );

    // A later incomplete remote observation cannot infer that the other
    // hundred refs disappeared or erase the healthy source's last success.
    let remote = runtime.block_on(HttpFixture::start(vec![
        Step::get(root, repository),
        Step::get(
            format!("{root}/branches?per_page=100&page=1"),
            json!(&rows[..1]),
        )
        .header(
            "Link",
            "<{origin}/repositories/42/commits?per_page=100&page=2>; rel=\"next\"",
        ),
    ]));
    let service = service.with_github(remote.client());
    assert_eq!(
        drain_refresh_kind(&service, project, "remote-unavailable", true).state,
        "partial"
    );
    runtime.block_on(remote.finish());
    let stale = service.status(reference(project), &caller()).unwrap();
    let stale_source = stale
        .repositories
        .iter()
        .find(|s| s.repository_id == "project-alpha")
        .unwrap();
    assert!(stale_source.error.is_some());
    assert_eq!(stale_source.last_success, healthy.last_success);
    let stale_github = stale_source.github_observation.as_ref().unwrap();
    assert_eq!(stale_github.state, "failed");
    assert_ne!(stale_github.job_id, github.job_id);
    assert_eq!(stale_github.last_success, github.last_success);
    assert!(
        all_branches(&service, project)
            .iter()
            .all(|b| b.remote_present == Some(true))
    );
    let expired = "2000-01-01T00:00:00Z";
    let actual_receipt = stale_github.job_id.clone();
    fixture.database.transaction(|c| {
        c.execute("UPDATE project_jobs SET cursor=jsonb_set(cursor::jsonb,ARRAY['remote_branch_observations','project-alpha','last_success'],to_jsonb($2::text))::text WHERE job_id=$1",params![actual_receipt,expired])?;
        c.execute("UPDATE project_sources SET github_observation_job_id=$3,github_observation_state='failed',github_observation_last_success=$2,github_observation_url='https://github.com/fixture-owner/fixture-project' WHERE project_id=$1 AND repository_id='project-alpha'",params![project,expired,actual_receipt])?;
        for (index,state) in ["queued","running","queued"].into_iter().enumerate() {
            c.execute("INSERT INTO project_jobs(job_id,project_id,kind,idempotency_key,state,include_remote,authorized_repositories,cursor,queued_at,actor) SELECT $1,project_id,'refresh',$2,$3,true,authorized_repositories,NULL,'2999-01-01T00:00:00Z',actor FROM project_jobs WHERE job_id=$4",params![format!("legacy-pending-{index}"),format!("legacy-key-{index}"),state,actual_receipt])?;
        }
        Ok(())
    }).unwrap();
    let shared = service
        .refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: "legacy-share".into(),
                include_remote: true,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(
        shared.job_id, "legacy-pending-1",
        "reuse an equivalent running job before queued placeholders"
    );
    let preserved = service.status(reference(project), &caller()).unwrap();
    let observed = preserved
        .repositories
        .iter()
        .find(|row| row.repository_id == "project-alpha")
        .unwrap()
        .github_observation
        .as_ref()
        .unwrap();
    assert_eq!(observed.job_id, actual_receipt);
    assert_eq!(observed.state, "failed");
    assert_eq!(
        observed.last_success.as_deref(),
        Some(expired),
        "admission must not renew expired evidence"
    );
    fixture.database.transaction(|c| {
        c.execute("UPDATE project_sources SET github_url='https://github.com/fixture-owner/different-project' WHERE project_id=$1 AND repository_id='project-alpha'",[project])?;
        Ok(())
    }).unwrap();
    let changed = service.status(reference(project), &caller()).unwrap();
    assert!(
        changed
            .repositories
            .iter()
            .find(|row| row.repository_id == "project-alpha")
            .unwrap()
            .github_observation
            .is_none(),
        "another remote cannot inherit this receipt"
    );
}

#[test]
fn commit_pages_keep_root_parents_and_continue_beyond_two_hundred() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    for index in 0..204 {
        git(
            &fixture.repository,
            &["commit", "--allow-empty", "-qm", &format!("commit {index}")],
        );
    }
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = configure(
        &service,
        &fixture,
        "History",
        vec![source("project-alpha", &["project-alpha"])],
    );
    drain(&service, &status.project.project_id, "inventory");
    let status = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    let branch = &status.branches[0];
    let request = api::BranchReference {
        project_id: status.project.project_id.clone(),
        branch_id: branch.branch_id.clone(),
        cursor: None,
        limit: 100,
    };
    assert!(
        service
            .commits(request.clone(), &caller())
            .unwrap()
            .refresh_required
    );
    let job = service
        .refresh_commits_page(
            api::CommitRefresh {
                project_id: status.project.project_id.clone(),
                branch_id: branch.branch_id.clone(),
                idempotency_key: "history-first".into(),
                cursor: None,
            },
            &caller(),
        )
        .unwrap();
    service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    assert_eq!(
        service
            .job(
                api::JobReference {
                    project_id: status.project.project_id.clone(),
                    job_id: job.job_id
                },
                &caller()
            )
            .unwrap()
            .state,
        "succeeded"
    );
    let first = service.commits(request.clone(), &caller()).unwrap();
    assert_eq!(first.commits.len(), 100);
    assert!(!first.refresh_required);
    assert_eq!(first.commits[0].parents.len(), 1);
    let mut second = request.clone();
    second.cursor = first.next_cursor;
    let second = service.commits(second, &caller()).unwrap();
    assert_eq!(second.commits.len(), 100);
    let mut third = request;
    third.cursor = second.next_cursor;
    assert!(
        service
            .commits(third.clone(), &caller())
            .unwrap()
            .refresh_required
    );
    service
        .refresh_commits_page(
            api::CommitRefresh {
                project_id: third.project_id.clone(),
                branch_id: third.branch_id.clone(),
                idempotency_key: "history-next".into(),
                cursor: third.cursor.clone(),
            },
            &caller(),
        )
        .unwrap();
    service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    let end = service.commits(third, &caller()).unwrap();
    assert_eq!(end.commits.len(), 5);
    assert!(end.next_cursor.is_none());
    assert!(end.commits.last().unwrap().parents.is_empty());

    // A cached branch head remains a valid commit even after the local
    // branch advances. Do not report the old history as newly refreshed.
    git(
        &fixture.repository,
        &["commit", "--allow-empty", "-qm", "advance"],
    );
    let stale = service
        .refresh_commits_page(
            api::CommitRefresh {
                project_id: status.project.project_id.clone(),
                branch_id: branch.branch_id.clone(),
                idempotency_key: "history-stale".into(),
                cursor: None,
            },
            &caller(),
        )
        .unwrap();
    service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    let failed = service
        .job(
            api::JobReference {
                project_id: status.project.project_id.clone(),
                job_id: stale.job_id,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(failed.state, "failed");
    assert!(failed.error.as_deref().unwrap().contains("project.refresh"));
    drain(&service, &status.project.project_id, "inventory-updated");
    let advanced = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    let head = git(&fixture.repository, &["rev-parse", "HEAD"]);
    assert_eq!(advanced.branches[0].head.as_deref(), Some(head.as_str()));
    assert_eq!(advanced.checkouts[0].head.as_deref(), Some(head.as_str()));
}

#[test]
fn viewer_operator_admin_and_clone_isolation_apply_to_every_cached_projection() {
    let mut fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture.config.edge_uid = Some(caller().uid);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let clone = fixture._temporary.path().join("private-clone");
    git(
        fixture._temporary.path(),
        &[
            "clone",
            "-q",
            fixture.repository.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["branch", "private-only"]);
    seed(&fixture, "private-clone", &clone, "private-checkout");
    fixture.database.transaction(|c|{c.execute_batch("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES('viewer','viewer@example.invalid',0,'t','fixture'),('operator','operator@example.invalid',0,'t','fixture'),('admin','admin@example.invalid',1,'t','fixture');
      INSERT INTO observed_deployments(observed_deployment_id,repository_id,name,native_project,state,health,source,evidence_json,observed_at,imported_at) VALUES('public-deployment','project-alpha','Public','public','running','healthy','compose','{}','t','t'),('private-deployment','private-clone','Private','private','running','healthy','compose','{}','t','t');
      INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('viewer','public-deployment','viewer','t','fixture'),('operator','public-deployment','operator','t','fixture');")?;Ok(())}).unwrap();
    let publisher: Arc<dyn crate::access::RoutePublisher> =
        Arc::new(|_: &crate::access::RouteAccessSection| Ok(()));
    let access = Access::new(&fixture.config, fixture.database.clone(), publisher).unwrap();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    )
    .with_access(access.clone());
    let product = configure(
        &service,
        &fixture,
        "Scoped",
        vec![source("project-alpha", &["project-alpha", "private-clone"])],
    );
    // Both clients request a copy outside the source root. The second parent
    // points at a managed build directory, so Git records that physical path.
    let client = tempfile::tempdir().unwrap();
    let external = client.path().join("unmanaged-parent/copy");
    fs::create_dir(external.parent().unwrap()).unwrap();
    let build = fixture._temporary.path().join("build");
    fs::create_dir_all(build.join("managed-parent")).unwrap();
    let alias = client.path().join("alias");
    std::os::unix::fs::symlink(build.join("managed-parent"), &alias).unwrap();
    for path in [&external, &alias.join("copy")] {
        git(
            &fixture.repository,
            &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
        );
    }
    let project = &product.project.project_id;
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path)
                 VALUES($1,'build-root','build','Build',$2)",
                params![project, build.to_string_lossy().into_owned()],
            )?;
            Ok(())
        })
        .unwrap();
    drain(&service, &product.project.project_id, "scope-snapshot");
    // Refresh must persist the distinction. Reproduce the original cached
    // label and verify subsequent reads correct it without a second refresh.
    let external_id = fixture
        .database
        .transaction(|c| {
            let (id, kind, relative) = c.query_row(
                "SELECT worktree_id,record_json->>'root_kind',record_json->>'relative_path'
                 FROM project_checkouts WHERE project_id=$1 AND absolute_path=$2",
                params![project, external.to_string_lossy().into_owned()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )?;
            assert_eq!(kind, "outside");
            assert_eq!(relative, "copy");
            c.execute(
                "UPDATE project_checkouts
                 SET record_json=(record_json - 'absolute_path') || '{\"root_kind\":\"source\"}'::jsonb
                 WHERE project_id=$1 AND worktree_id=$2",
                params![project, id],
            )?;
            Ok(id)
        })
        .unwrap();
    let public = |who: &str| Caller {
        via_edge: true,
        client_kind: ClientKind::Edge,
        identity: Some(format!("{who}@example.invalid")),
        ..caller()
    };
    let viewer = public("viewer");
    let scope = |caller: &Caller| {
        let request = serde_json::from_value(serde_json::json!({
            "repository_ids":["project-alpha","private-clone"], "include_worktrees":true
        }))
        .unwrap();
        let reply = service.context(request, caller).unwrap();
        serde_json::to_value(reply).unwrap()["repositories"].clone()
    };
    let visible = scope(&viewer);
    assert_eq!(visible.as_array().unwrap().len(), 1);
    assert_eq!(visible[0]["repository_id"], "project-alpha");
    assert_eq!(visible[0]["access_role"], "viewer");
    assert!(!visible.to_string().contains("private-checkout"));
    assert!(
        !visible
            .to_string()
            .contains(fixture._temporary.path().to_str().unwrap())
    );
    assert_eq!(scope(&public("operator"))[0]["access_role"], "operator");
    assert_eq!(scope(&public("admin")).as_array().unwrap().len(), 2);
    let operator = public("operator");
    let admin = public("admin");
    let select = |who, selector| worktree_page(&service, project, who, selector);
    for (who, role) in [(&viewer, "viewer"), (&operator, "operator")] {
        let page = select(who, serde_json::json!({}));
        let rows = page["worktrees"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|row| row["repository_id"] == "project-alpha" && row["access_role"] == role)
        );
        assert!(!page.to_string().contains("private"));
        assert!(!page.to_string().contains("unmanaged-parent"));
        assert_eq!(
            select(who, serde_json::json!({"worktree_id":"private-checkout"}))["worktrees"],
            serde_json::json!([])
        );
        assert_eq!(
            select(who, serde_json::json!({"query":"private"}))["worktrees"],
            serde_json::json!([])
        );
        let detached = select(who, serde_json::json!({"worktree_id":external_id}));
        assert_eq!(detached["worktrees"][0]["worktree_id"], external_id);
        assert!(detached["worktrees"][0]["branch_name"].is_null());
    }
    assert_eq!(
        select(
            &admin,
            serde_json::json!({"worktree_id":"private-checkout"})
        )["worktrees"][0]["access_role"],
        "administrator"
    );
    // The source is visible through a child grant, but its primary and other
    // checkouts need their own physical grants. Roles cannot flow either way.
    fixture.database.transaction(|c| {
        c.execute_batch("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES
            ('child','child@example.invalid',0,'t','fixture'),('mixed','mixed@example.invalid',0,'t','fixture');
            INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES
            ('child','private-deployment','viewer','t','fixture'),
            ('mixed','public-deployment','operator','t','fixture'),
            ('mixed','private-deployment','viewer','t','fixture');")?;
        Ok(())
    }).unwrap();
    let child = public("child");
    assert_eq!(
        select(&child, serde_json::json!({}))["worktrees"],
        serde_json::json!([{"repository_id":"private-clone","worktree_id":"private-checkout",
            "branch_name":"main","primary":false,"access_role":"viewer"}])
    );
    let mixed = public("mixed");
    let combined = select(&mixed, serde_json::json!({}));
    let rows = combined["worktrees"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for row in rows {
        let expected = if row["repository_id"] == "private-clone" {
            "viewer"
        } else {
            "operator"
        };
        assert_eq!(row["access_role"], expected);
    }
    let status = service
        .status(reference(&product.project.project_id), &viewer)
        .unwrap();
    assert_eq!(status.checkouts.len(), 3);
    assert_eq!(status.project.checkout_count, 3);
    assert_eq!(status.project.branch_count, 1);
    assert!(
        status
            .branches
            .iter()
            .all(|b| b.branch_name != "private-only")
    );
    assert!(status.checkouts.iter().all(|c| c.absolute_path.is_none()));
    assert!(
        status
            .checkouts
            .iter()
            .any(|c| c.root_kind == "build" && c.relative_path == "managed-parent/copy")
    );
    let checkout = status
        .checkouts
        .iter()
        .find(|c| c.worktree_id == external_id)
        .unwrap();
    assert_eq!(checkout.root_kind, "outside");
    assert_eq!(checkout.relative_path, "copy");
    assert_eq!(checkout.registration_state, "registered");
    let listed = service.checkouts(page(project, 10), &viewer).unwrap();
    assert!(listed.checkouts.iter().any(|c| c.worktree_id == external_id
        && c.root_kind == "outside"
        && c.absolute_path.is_none()));
    let detail = service
        .checkout(
            api::CheckoutItem {
                project_id: project.clone(),
                worktree_id: external_id.clone(),
            },
            &operator,
        )
        .unwrap();
    assert_eq!(detail.root_kind, "outside");
    assert!(detail.absolute_path.is_none());
    assert!(!status.permissions.edit);
    assert!(!status.checkouts[0].permissions.edit);
    let operator_status = service
        .status(reference(&product.project.project_id), &operator)
        .unwrap();
    assert!(!operator_status.repositories[0].permissions.edit);
    assert!(operator_status.checkouts[0].permissions.edit);
    assert!(operator_status.checkouts[0].permissions.cleanup);
    let serialized = serde_json::to_string(&status).unwrap();
    assert!(!serialized.contains("unmanaged-parent"));
    assert!(!serialized.contains(fixture._temporary.path().to_str().unwrap()));
    assert!(!serialized.contains("private-checkout"));
    assert!(
        service
            .context(
                api::Context {
                    repository_ids: vec!["private-clone".into()],
                    include_worktrees: false,
                    after_worktree_id: None,
                    worktree_scope: None,
                },
                &viewer
            )
            .unwrap()
            .memberships
            .is_empty()
    );
    let patch = |revision| {
        serde_json::from_value::<api::CheckoutUpdate>(serde_json::json!({"project_id":product.project.project_id,"worktree_id":checkout.worktree_id,"expected_revision":revision,"intent":"Resume source"})).unwrap()
    };
    assert_eq!(
        service
            .update_checkout(patch(checkout.revision), &viewer)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    let edited = service
        .update_checkout(patch(checkout.revision), &operator)
        .unwrap();
    assert_eq!(edited.intent.as_deref(), Some("Resume source"));
    assert_eq!(edited.root_kind, "outside");
    assert!(edited.permissions.edit);
    assert!(edited.absolute_path.is_none());
    // A source-wide branch edit requires operator authority for all physical
    // members; one visible clone cannot modify another clone's shared intent.
    let branch = &status.branches[0];
    let patch:api::BranchUpdate=serde_json::from_value(serde_json::json!({"project_id":product.project.project_id,"branch_id":branch.branch_id,"expected_revision":branch.revision,"intent":"Shared intent"})).unwrap();
    assert_eq!(
        service.update_branch(patch, &operator).unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let full = service
        .status(reference(&product.project.project_id), &admin)
        .unwrap();
    assert_eq!(full.checkouts.len(), 4);
    assert!(
        full.checkouts.iter().any(
            |c| c.worktree_id == external_id && c.absolute_path.as_deref() == external.to_str()
        )
    );
    assert!(
        full.branches
            .iter()
            .any(|b| b.branch_name == "private-only")
    );
    assert!(full.permissions.admin);
    assert!(full.checkouts.iter().all(|c| c.absolute_path.is_some()));
    let public_checkout = full
        .checkouts
        .iter()
        .find(|row| row.absolute_path.as_deref() == fixture.repository.to_str())
        .unwrap();
    assert_eq!(public_checkout.root_kind, "source");
    let public_output = fixture._temporary.path().join("public-output");
    let private_output = fixture._temporary.path().join("private-output");
    save_project_artifact(&fixture, &public_output, "public-artifact", "project-alpha");
    save_project_artifact(
        &fixture,
        &private_output,
        "private-artifact",
        "private-clone",
    );
    let adopt = api::artifacts::Adopt {
        project_id: product.project.project_id.clone(),
        worktree_id: public_checkout.worktree_id.clone(),
        artifact_id: "public-artifact".into(),
        expected_checkout_revision: public_checkout.revision,
        expected_artifact_revision: 1,
        expected_revision: 0,
        ownership: "shared".into(),
        idempotency_key: "operator-artifact".into(),
    };
    assert_eq!(
        service
            .adopt_artifact(adopt.clone(), &viewer)
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        service
            .adopt_artifact(
                api::artifacts::Adopt {
                    artifact_id: "private-artifact".into(),
                    idempotency_key: "private-artifact-denied".into(),
                    ..adopt.clone()
                },
                &operator
            )
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    service.adopt_artifact(adopt, &operator).unwrap();
    let input = serde_json::json!({"project_id":product.project.project_id});
    assert!(access.authorize("project.status", &input, &viewer).is_ok());
    assert_eq!(
        access
            .authorize(
                "repository.status",
                &serde_json::json!({"path":fixture.repository}),
                &viewer
            )
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    let refresh_request = |key: &str| api::Refresh {
        project_id: product.project.project_id.clone(),
        idempotency_key: key.into(),
        include_remote: false,
    };
    let viewer_job = service
        .refresh(refresh_request("viewer-refresh"), &viewer)
        .unwrap();
    let operator_job = service
        .refresh(refresh_request("operator-refresh"), &operator)
        .unwrap();
    assert_eq!(
        operator_job.job_id, viewer_job.job_id,
        "equivalent authorized sources share work without replacing the owner"
    );
    assert!(
        service
            .refresh(refresh_request("viewer-refresh"), &operator)
            .is_err(),
        "a visible scope does not transfer another actor's primary key"
    );
    assert!(
        service
            .refresh(refresh_request("operator-refresh"), &viewer)
            .is_err(),
        "the job owner does not own another actor's alias key"
    );
    let admin_job = service
        .refresh(refresh_request("admin-refresh"), &admin)
        .unwrap();
    assert_ne!(
        admin_job.job_id, viewer_job.job_id,
        "a broader scope requires distinct work"
    );
    assert!(
        service
            .refresh(refresh_request("admin-refresh"), &viewer)
            .is_err()
    );
    let (actor, raw) = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT actor,cursor FROM project_jobs WHERE job_id=$1",
                [&viewer_job.job_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(actor, viewer.actor());
    let aliases: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        aliases["refresh_request_aliases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|alias| alias["key"] == "operator-refresh" && alias["actor"] == operator.actor())
    );
    fixture.database.transaction(|c| {
        c.execute("DELETE FROM grants WHERE user_id='viewer'",[])?;
        c.execute_batch("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('viewer','private-deployment','viewer','t','fixture');")?;
        Ok(())
    }).unwrap();
    assert!(
        service
            .refresh(refresh_request("viewer-refresh"), &viewer)
            .is_err(),
        "changed visibility cannot replay the old source scope"
    );
    let private_job = service
        .refresh(refresh_request("viewer-private"), &viewer)
        .unwrap();
    assert_ne!(private_job.job_id, viewer_job.job_id);
    assert_ne!(private_job.job_id, admin_job.job_id);
    fixture.database.transaction(|c| {
        c.execute("DELETE FROM grants WHERE user_id='viewer'",[])?;
        c.execute_batch("INSERT INTO grants(user_id,deployment_id,role,granted_at,granted_by) VALUES('viewer','public-deployment','viewer','t','fixture');")?;
        Ok(())
    }).unwrap();
    assert_eq!(
        service
            .refresh(refresh_request("viewer-refresh"), &viewer)
            .unwrap()
            .job_id,
        viewer_job.job_id
    );
    check_retired_inventory(&fixture, &service, project, &viewer, &admin);
    fixture
        .database
        .transaction(|c| {
            c.execute("DELETE FROM grants WHERE user_id='viewer'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(
        service
            .status(reference(&product.project.project_id), &viewer)
            .is_err()
    );
    assert!(
        service
            .list(api::List::default(), &viewer)
            .unwrap()
            .projects
            .is_empty()
    );
    assert!(service.branches(page(project, 50), &viewer).is_err());
    assert!(service.checkouts(page(project, 50), &viewer).is_err());
    assert!(service.history(page(project, 20), &viewer).is_err());
}

// Exercise the real read paths against a project with much more history than
// the first page shows. Retired entries remain in the registry indefinitely.
fn check_retired_inventory(
    fixture: &Fixture,
    service: &ProjectService,
    project: &str,
    viewer: &Caller,
    admin: &Caller,
) {
    let restricted = service.status(reference(project), viewer).unwrap();
    let complete = service.status(reference(project), admin).unwrap();
    let branch = empty_branch("template", "project-alpha", "template");
    let copy = empty_checkout(
        "template",
        "project-alpha",
        "",
        String::new(),
        "source".into(),
        "worktree",
    );
    fixture.database.transaction(|c| {
        c.execute(
            "INSERT INTO project_branches(project_id,branch_id,repository_id,branch_name,head,record_json,updated_at,updated_by)
             SELECT $1,'archive-'||n,'project-alpha','feature-'||n,'head-'||n,
                    $2::jsonb||jsonb_build_object('branch_id','archive-'||n,'branch_name','feature-'||n),'t','fixture'
             FROM generate_series(0,63) n",
            params![project, json(&branch)?],
        )?;
        c.execute(
            "INSERT INTO project_branch_observations(project_id,branch_id,physical_repository_id,head,local_present,observed_at)
             SELECT $1,'archive-'||n,'project-alpha','head-'||n,false,'t' FROM generate_series(0,63) n",
            [project],
        )?;
        c.execute(
            "INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,
                    branch_id,branch_name,head,exists_on_disk,lifecycle,record_json,updated_at,updated_by)
             SELECT $1,'gone-'||n,'project-alpha',CASE WHEN n>320 THEN 'private-clone' ELSE 'project-alpha' END,
                    '/gone/'||n,'worktree','archive-'||(n%64),'feature-'||(n%64),'head-'||(n%64),false,'retired',
                    $2::jsonb||jsonb_build_object('worktree_id','gone-'||n,'exists',false,'lifecycle','retired'),
                    't','storage:job-'||n FROM generate_series(1,384) n",
            params![project, json(&copy)?],
        )?;
        c.execute_batch(
            "INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms)
             SELECT 'job-'||n,'cleanup','succeeded','key-'||n,'fixture','fixture',1,'{}','{}',1
             FROM generate_series(1,384) n;
             INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,removed_at_ms,record_json,updated_at_ms)
             SELECT 'artifact-'||n,physical,'worktree',1,5,
                    jsonb_build_object('locator',jsonb_build_object('path',CASE WHEN n=1 THEN '/other' ELSE '/gone/'||n END),
                        'artifact',jsonb_build_object('repository_id',CASE WHEN n=2 THEN 'private-clone' ELSE physical END)),5
             FROM (SELECT n,CASE WHEN n>320 THEN 'private-clone' ELSE 'project-alpha' END physical
                   FROM generate_series(1,384) n) copies;
             INSERT INTO storage_item_receipts(job_id,artifact_id,step,receipt_json)
             SELECT 'job-'||n,'artifact-'||n,1,jsonb_build_object(
                    'status', CASE WHEN n=3 THEN 'blocked' ELSE 'removed' END,
                    'code', CASE WHEN n=4 THEN 'invalid' END,
                    'removed_at_ms', CASE WHEN n IN (5,321) THEN 4 ELSE 5 END)
             FROM generate_series(1,384) n;"
        )?;
        c.execute(
            "INSERT INTO project_events(project_id,repository_id,physical_repository_id,target_id,kind,summary,actor,at)
             SELECT $1,'project-alpha',CASE WHEN n=6 OR n>320 THEN 'private-clone' ELSE 'project-alpha' END,
                    'gone-'||n,'checkout_removed','Removed',CASE WHEN n=7 THEN 'storage:job-8' ELSE 'storage:job-'||n END,'t'
             FROM generate_series(1,384) n ORDER BY n",
            [project],
        )?;
        // A second matching receipt cannot double count an allocation or
        // mask a mismatched one. Ordinary project history also shares the table.
        c.execute_batch(
            "INSERT INTO storage_item_receipts(job_id,artifact_id,step,receipt_json)
             SELECT job_id,artifact_id,2,receipt_json FROM storage_item_receipts WHERE job_id='job-64';"
        )?;
        c.execute(
            "INSERT INTO project_events(project_id,kind,summary,actor,at)
             SELECT $1,'refresh','Refreshed','fixture','t' FROM generate_series(1,8192)",
            [project],
        )?;
        Ok(())
    }).unwrap();
    for (who, before, extra, unknown, newest) in [
        (viewer, restricted, 320, 7, 320),
        (admin, complete, 384, 8, 384),
    ] {
        let started = std::time::Instant::now();
        let loaded = service.status(reference(project), who).unwrap();
        let status_time = started.elapsed();
        let listed = service.list(api::List::default(), who).unwrap();
        let list_time = started.elapsed() - status_time;
        let branches = service.branches(page(project, 50), who).unwrap();
        let checkouts = service.checkouts(page(project, 50), who).unwrap();
        service.history(page(project, 20), who).unwrap();
        eprintln!(
            "project read with {extra} retired checkouts: status {status_time:?}, list {list_time:?}, pages {:?}",
            started.elapsed() - status_time - list_time
        );
        assert!(listed.projects.contains(&loaded.project));
        assert_eq!(
            loaded.project.checkout_count,
            before.project.checkout_count + extra
        );
        assert_eq!(
            loaded.project.branch_count,
            before.project.branch_count + 64
        );
        assert_eq!(
            loaded.project.unmeasured_count,
            before.storage.unmeasured_count + unknown
        );
        assert_eq!(
            loaded.storage.unmeasured_count,
            loaded.project.unmeasured_count
        );
        assert_eq!(loaded.storage.allocated_bytes, None);
        assert_eq!(loaded.storage.source_bytes, None);
        assert_eq!(loaded.inventory_revision, branches.inventory_revision);
        assert_eq!(loaded.inventory_revision, checkouts.inventory_revision);
        let row = branches
            .branches
            .iter()
            .find(|b| b.branch_id == "archive-0")
            .unwrap();
        assert_eq!(row.head.as_deref(), Some("head-0"));
        assert!(!row.local_present && row.worktree_ids.is_empty());
        assert_eq!(
            row.cleanup_receipt,
            Some(api::CleanupReceiptCandidate {
                job_id: format!("job-{newest}"),
                worktree_id: format!("gone-{newest}"),
            })
        );
    }
}

#[test]
fn refreshing_facts_does_not_reject_or_overwrite_concurrent_intent_edits() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let linked = fixture._temporary.path().join("feature-copy");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = configure(
        &service,
        &fixture,
        "Concurrent",
        vec![source("project-alpha", &["project-alpha"])],
    );
    let configured_revision = status.project.revision;
    // More than four unregistered copies exceed a single adoption step.
    // A separate, pre-registered worktree must become visible in the same
    // job while every deferred registration acquires its permanent ID.
    for index in 0..6 {
        let copy = fixture._temporary.path().join(format!("copy-{index}"));
        git(
            &fixture.repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("copy-{index}"),
                copy.to_str().unwrap(),
            ],
        );
    }
    let registered = service
        .registry
        .register(&linked, caller().uid, caller().gid)
        .unwrap();
    drain(&service, &status.project.project_id, "initial");
    let status = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    assert_eq!(
        status.project.revision, configured_revision,
        "initial discovery changes observations, not project metadata"
    );
    assert!(status.refreshed_at.is_some());
    let snapshot = status
        .branches
        .iter()
        .find(|b| b.branch_name == "feature")
        .unwrap()
        .clone();
    let checkout = status
        .checkouts
        .iter()
        .find(|c| c.branch_name.as_deref() == Some("feature"))
        .unwrap()
        .clone();
    assert_eq!(checkout.worktree_id, registered.worktree_id);
    assert_eq!(status.checkouts.len(), 8);
    assert!(
        status
            .checkouts
            .iter()
            .all(|c| c.registration_state == "registered" && c.dirty == Some(false))
    );
    assert_eq!(snapshot.lifecycle, "unreviewed");
    let job = service
        .refresh(
            api::Refresh {
                project_id: status.project.project_id.clone(),
                idempotency_key: "while-editing".into(),
                include_remote: false,
            },
            &caller(),
        )
        .unwrap();
    // The inventory step observes the same refs while an editor holds the old
    // revision. Its metadata save must remain valid during the remaining steps.
    service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    assert_eq!(
        service
            .status(reference(&status.project.project_id), &caller())
            .unwrap()
            .project
            .revision,
        status.project.revision,
        "an inventory chunk must preserve the page's project metadata revision"
    );
    let edited=service.update_branch(serde_json::from_value(serde_json::json!({"project_id":status.project.project_id,"branch_id":snapshot.branch_id,"expected_revision":snapshot.revision,"intent":"Keep the newer user intent","owner":"Owner","outcome":"Accepted result","lifecycle":"paused"})).unwrap(),&caller()).unwrap();
    let edited_checkout=service.update_checkout(serde_json::from_value(serde_json::json!({"project_id":status.project.project_id,"worktree_id":checkout.worktree_id,"expected_revision":checkout.revision,"intent":"Preserve checkout intent","role":"scratch"})).unwrap(),&caller()).unwrap();
    let edited_revision = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap()
        .project
        .revision;
    assert_eq!(
        edited_revision,
        status.project.revision + 2,
        "each real metadata edit must invalidate the earlier project revision"
    );
    // A slow remote observation may have loaded its row before either save.
    // Apply that actual persistence path against the old captured rows.
    fixture
        .database
        .transaction(|c| {
            super::refresh::persist_branch(
                c,
                &status.project.project_id,
                &snapshot,
                &timestamp(),
                "delayed-remote-observation",
            )?;
            service.persist_checkout(
                c,
                &status.project.project_id,
                "project-alpha",
                &checkout,
                false,
                &timestamp(),
                "delayed-filesystem-observation",
            )?;
            Ok(())
        })
        .unwrap();
    let mut finished = false;
    for _ in 0..30 {
        service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
        assert_eq!(
            service
                .status(reference(&status.project.project_id), &caller())
                .unwrap()
                .project
                .revision,
            edited_revision,
            "background facts must preserve the newer metadata revision in every chunk"
        );
        if service
            .job(
                api::JobReference {
                    project_id: status.project.project_id.clone(),
                    job_id: job.job_id.clone(),
                },
                &caller(),
            )
            .unwrap()
            .state
            == "succeeded"
        {
            finished = true;
            break;
        }
    }
    assert!(finished, "the complete observation refresh must finish");
    let refreshed = service
        .status(reference(&status.project.project_id), &caller())
        .unwrap();
    assert!(refreshed.refreshed_at.is_some());
    assert!(
        refreshed
            .activity
            .iter()
            .any(|event| event.kind == "project.refreshed")
    );
    let branch = service
        .branch(
            api::BranchItem {
                project_id: status.project.project_id.clone(),
                branch_id: snapshot.branch_id,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(branch.intent, edited.intent);
    assert_eq!(branch.owner, edited.owner);
    assert_eq!(branch.outcome, edited.outcome);
    assert_eq!(branch.lifecycle, "paused");
    assert_eq!(branch.revision, edited.revision);
    let checkout = service
        .checkout(
            api::CheckoutItem {
                project_id: status.project.project_id.clone(),
                worktree_id: checkout.worktree_id,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(checkout.intent, edited_checkout.intent);
    assert_eq!(checkout.role, "scratch");
    assert_eq!(checkout.revision, edited_checkout.revision);
    let configured = api::Configure {
        project_id: Some(status.project.project_id.clone()),
        expected_revision: edited_revision,
        name: "Updated Concurrent".into(),
        slug: "concurrent".into(),
        roots: vec![api::RootInput {
            kind: "source".into(),
            label: "Sources".into(),
            path: fixture._temporary.path().to_string_lossy().into_owned(),
        }],
        repositories: vec![source("project-alpha", &["project-alpha"])],
        bare_worktrees: vec![],
    };
    let updated = service.configure(configured.clone(), &caller()).unwrap();
    assert_eq!(updated.project.revision, edited_revision + 1);
    assert_eq!(
        service.configure(configured, &caller()).unwrap_err().code,
        ErrorCode::ConfigurationConflict,
        "a real configuration edit must still refuse the old revision"
    );
}

#[test]
fn large_project_metadata_retains_bounded_pages_and_full_point_details() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = configure(
        &service,
        &fixture,
        "Large",
        vec![source("project-alpha", &["project-alpha"])],
    );
    let configured_root = status.roots[0].absolute_path.clone().unwrap();
    let project = status.project.project_id;
    let long = "A long accepted description. ".repeat(70);
    let long = long[..2000].to_string();
    fixture.database.transaction(|c|{
        for index in 0..70 {
            let name=format!("feature-{index:03}");let mut branch=empty_branch(&format!("branch-{index:03}"),"project-alpha",&name);branch.intent=Some(long.clone());branch.outcome=Some(long.clone());branch.owner=Some(long.clone());branch.next_action=Some(long.clone());branch.task_id=Some("spec".into());
            c.execute("INSERT INTO project_branches(project_id,branch_id,repository_id,branch_name,intent,outcome,owner,next_action,task_id,record_json,updated_at,updated_by) VALUES($1,$2,'project-alpha',$3,$4,$4,$4,$4,'spec',$5::jsonb,'t','fixture')",params![project,branch.branch_id,name,long,json(&branch)?])?;
            c.execute("INSERT INTO project_branch_observations(project_id,branch_id,physical_repository_id,local_present,observed_at) VALUES($1,$2,'project-alpha',true,'t')",params![project,branch.branch_id])?;
            let path=fixture._temporary.path().join(format!("copy-{index:03}"));let mut checkout=empty_checkout(&format!("checkout-{index:03}"),"project-alpha",path.to_str().unwrap(),format!("copy-{index:03}"),"source".into(),"worktree");checkout.branch_id=Some(branch.branch_id);checkout.branch_name=Some(name);checkout.intent=Some(long.clone());checkout.outcome=Some(long.clone());checkout.owner=Some(long.clone());checkout.next_action=Some(long.clone());checkout.task_id=Some("spec".into());
            c.execute("INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,branch_id,branch_name,intent,outcome,owner,next_action,task_id,record_json,updated_at,updated_by) VALUES($1,$2,'project-alpha','project-alpha',$3,'worktree',$4,$5,$6,$6,$6,$6,'spec',$7::jsonb,'t','fixture')",params![project,checkout.worktree_id,path.to_string_lossy().into_owned(),checkout.branch_id,checkout.branch_name,long,json(&checkout)?])?;
        }Ok(())
    }).unwrap();
    let status = service.status(reference(&project), &caller()).unwrap();
    assert!(encoded_len(&status) < 192 * 1024);
    assert_eq!(
        status.roots[0].absolute_path.as_ref(),
        Some(&configured_root)
    );
    assert!(!status.branches.is_empty());
    assert!(!status.checkouts.is_empty());
    assert!(status.next_branch_cursor.is_some());
    assert!(status.next_checkout_cursor.is_some());
    assert!(status.branches[0].details_omitted);
    let branch = service
        .branch(
            api::BranchItem {
                project_id: project.clone(),
                branch_id: status.branches[0].branch_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(branch.intent.as_deref(), Some(long.as_str()));
    assert!(!branch.details_omitted);
    let checkout = service
        .checkout(
            api::CheckoutItem {
                project_id: project.clone(),
                worktree_id: "checkout-000".into(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(checkout.outcome.as_deref(), Some(long.as_str()));
    assert!(!checkout.details_omitted);
    let mut query = page(&project, 100);
    let mut seen = BTreeSet::new();
    loop {
        let result = service.branches(query.clone(), &caller()).unwrap();
        assert!(encoded_len(&result) < 192 * 1024);
        for branch in result.branches {
            assert!(seen.insert(branch.branch_id));
        }
        let Some(cursor) = result.next_cursor else {
            break;
        };
        query.cursor = Some(cursor);
    }
    assert_eq!(seen.len(), 70);
    let checkouts = service.checkouts(page(&project, 100), &caller()).unwrap();
    assert!(encoded_len(&checkouts) < 192 * 1024);
    assert!(!checkouts.checkouts.is_empty());

    // A complete, valid ref inventory can be much larger than the normal
    // command output preview, while still within the branch count limit.
    let component = "z".repeat(220);
    for index in 0..140 {
        git(
            &fixture.repository,
            &["branch", &format!("{component}/{component}-{index:03}")],
        );
    }
    drain(&service, &project, "many-refs");
    let count = fixture.database.read(|c| c.query_row("SELECT count(*) FROM project_branch_observations WHERE project_id=$1 AND local_present",[&project],|r|r.get::<_,i64>(0)).map_err(DatabaseError::from)).unwrap();
    assert_eq!(count, 141);
}

#[test]
fn refresh_rejects_a_foreign_repository_reusing_a_registered_path() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    git(&fixture.repository, &["branch", "original-feature"]);
    let linked = fixture._temporary.path().join("identity-linked");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-feature",
            linked.to_str().unwrap(),
        ],
    );
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = configure(
        &service,
        &fixture,
        "Identity",
        vec![source("project-alpha", &["project-alpha"])],
    );
    let project = status.project.project_id;
    drain(&service, &project, "bind-native");
    let old = service.status(reference(&project), &caller()).unwrap();
    let linked_old = fixture._temporary.path().join("kept-linked");
    fs::rename(&linked, &linked_old).unwrap();
    initialize(&linked);
    git(&linked, &["branch", "foreign-linked"]);
    let linked_job = service
        .refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: "reject-linked-replacement".into(),
                include_remote: false,
            },
            &caller(),
        )
        .unwrap();
    for _ in 0..10 {
        service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    }
    assert_eq!(
        service
            .job(
                api::JobReference {
                    project_id: project.clone(),
                    job_id: linked_job.job_id
                },
                &caller()
            )
            .unwrap()
            .state,
        "partial"
    );
    assert!(
        service
            .status(reference(&project), &caller())
            .unwrap()
            .branches
            .iter()
            .all(|b| b.branch_name != "foreign-linked")
    );
    let kept = fixture._temporary.path().join("kept-original");
    fs::rename(&fixture.repository, &kept).unwrap();
    initialize(&fixture.repository);
    git(&fixture.repository, &["branch", "private-foreign"]);
    let job = service
        .refresh(
            api::Refresh {
                project_id: project.clone(),
                idempotency_key: "reject-replacement".into(),
                include_remote: false,
            },
            &caller(),
        )
        .unwrap();
    for _ in 0..5 {
        service.refresh_step(&mut Budget::new(Duration::from_secs(10), 256, 1024 * 1024));
    }
    let job = service
        .job(
            api::JobReference {
                project_id: project.clone(),
                job_id: job.job_id,
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(job.state, "partial");
    let status = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(status.repositories[0].refresh_state, "failed");
    assert!(
        status
            .branches
            .iter()
            .all(|b| b.branch_name != "private-foreign")
    );
    assert!(
        status
            .branches
            .iter()
            .any(|b| b.branch_name == "original-feature")
    );
    assert_eq!(
        status
            .branches
            .iter()
            .map(|b| &b.branch_id)
            .collect::<BTreeSet<_>>(),
        old.branches
            .iter()
            .map(|b| &b.branch_id)
            .collect::<BTreeSet<_>>()
    );
    assert!(kept.join("source.txt").is_file());
}

#[test]
fn measured_source_allocations_exclude_shared_git_and_declared_unmeasured_builds() {
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let linked = fixture._temporary.path().join("measured-feature");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    fs::write(linked.join("local.bin"), vec![1u8; 16 * 1024]).unwrap();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let status = configure(
        &service,
        &fixture,
        "Measured",
        vec![source("project-alpha", &["project-alpha"])],
    );
    let project = status.project.project_id;
    drain(&service, &project, "measure-real");
    let status = service.status(reference(&project), &caller()).unwrap();
    let shared = crate::storage::fs::measure(&fixture.repository.join(".git"))
        .unwrap()
        .bytes;
    let whole = crate::storage::fs::measure(&fixture.repository)
        .unwrap()
        .bytes
        + crate::storage::fs::measure(&linked).unwrap().bytes;
    assert_eq!(status.storage.shared_bytes, Some(shared));
    assert_eq!(status.storage.allocated_bytes, Some(whole));
    assert_eq!(status.storage.source_bytes, Some(whole - shared));
    assert_eq!(status.storage.unmeasured_count, 0);
    assert!(status.storage.measured_at.is_some());
    assert_eq!(
        status
            .checkouts
            .iter()
            .map(|c| c.local_bytes.unwrap())
            .sum::<u64>(),
        whole - shared
    );
    let buckets = fixture
        .database
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM project_storage WHERE project_id=$1 AND kind='shared'",
                [&project],
                |r| r.get::<_, u32>(0),
            )?)
        })
        .unwrap();
    assert_eq!(buckets, 1);
    let build = fixture._temporary.path().join("declared-build");
    fs::create_dir(&build).unwrap();
    fixture.database.transaction(|c|{c.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES($1,'build-root','build','Build',$2)",params![project,build.to_string_lossy().into_owned()])?;Ok(())}).unwrap();
    let declared = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(declared.storage.allocated_bytes, None);
    assert_eq!(declared.storage.build_bytes, None);
    assert!(declared.storage.unmeasured_count > 0);
    let current = fixture._temporary.path().join("immutable-current");
    let rollback = fixture._temporary.path().join("immutable-rollback");
    for path in [&current, &rollback] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("app.bin"), vec![7u8; 8192]).unwrap();
    }
    let current_bytes = crate::storage::fs::measure(&current).unwrap().bytes;
    let rollback_bytes = crate::storage::fs::measure(&rollback).unwrap().bytes;
    let primary = status
        .checkouts
        .iter()
        .find(|row| row.role == "primary")
        .unwrap();
    fixture.database.transaction(|c|{
        c.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,current_generation,previous_generation,created_at,created_by_uid,client,updated_at) VALUES('measured-deployment','project-alpha',$1,'Web','checkout','fixture','{}','stopped',2,1,'t',$2,'fixture','t')",params![primary.worktree_id,caller().uid])?;
        for (number,path) in [(2,&current),(1,&rollback)]{c.execute("INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES('measured-deployment',$1,'fixture',0,$2,'fixture','t','current')",params![number,path.to_string_lossy().into_owned()])?;}
        Ok(())
    }).unwrap();
    drain(&service, &project, "measure-generations");
    let measured = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(
        measured.storage.build_bytes,
        Some(current_bytes + rollback_bytes)
    );
    assert_eq!(
        measured.storage.allocated_bytes,
        Some(whole + current_bytes + rollback_bytes)
    );
    let generations: Vec<_> = measured
        .checkouts
        .iter()
        .filter(|row| row.immutable_generation)
        .collect();
    assert_eq!(generations.len(), 2);
    for row in generations {
        assert_eq!(row.registration_state, "unregistered");
        assert_eq!(row.locations.len(), 1);
        assert_eq!(row.locations[0].kind, "generation");
        assert!(row.locations[0].allocated_bytes.is_some());
        assert!(!row.can_remove);
    }
    fs::remove_dir_all(&rollback).unwrap();
    drain(&service, &project, "measure-disappeared-generation");
    let missing = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(missing.storage.build_bytes, Some(current_bytes));
    assert_eq!(missing.storage.allocated_bytes, Some(whole + current_bytes));
    let gone = missing
        .checkouts
        .iter()
        .find(|row| row.absolute_path.as_deref() == rollback.to_str())
        .unwrap();
    assert_eq!(gone.exists, Some(false));
    assert_eq!(gone.local_bytes, Some(0));
    // A real source can disappear without a cleanup receipt. A refresh
    // which no longer sees its path cannot certify zero occupied bytes.
    let copy = missing
        .checkouts
        .iter()
        .find(|row| row.absolute_path.as_deref() == linked.to_str())
        .unwrap();
    fixture.database.transaction(|c| {
        c.execute("UPDATE project_checkouts SET exists_on_disk=false WHERE project_id=$1 AND worktree_id=$2", params![project,copy.worktree_id])?;
        c.execute("DELETE FROM project_storage WHERE project_id=$1 AND worktree_id=$2 AND kind='source'", params![project,copy.worktree_id])?;
        Ok(())
    }).unwrap();
    let unseen = service.status(reference(&project), &caller()).unwrap();
    assert!(unseen.storage.source_bytes.is_none());
    assert!(unseen.storage.allocated_bytes.is_none());
    assert_eq!(unseen.storage.shared_bytes, Some(shared));
    assert_eq!(unseen.storage.unmeasured_count, 1);
}

fn save_project_artifact(
    fixture: &Fixture,
    path: &Path,
    id: &str,
    repository: &str,
) -> crate::storage::model::Record {
    use crate::storage::model::{Locator, Record};
    use devcoordinator2_api::storage::{Artifact, Effect, Kind, Safety};
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("output.bin"), vec![3u8; 16384]).unwrap();
    let measured = crate::storage::fs::measure(path).unwrap();
    let record = Record {
        update_sequence: 1,
        artifact: Artifact {
            artifact_id: id.into(),
            revision: 1,
            repository_id: Some(repository.into()),
            repository_name: None,
            group_id: None,
            group_name: None,
            accounting_id: format!("allocation-{id}"),
            name: id.into(),
            kind: Kind::BuildOutput,
            effect: Effect::Rebuildable,
            ownership: "explicit".into(),
            filesystem_id: None,
            allocated_bytes: Some(measured.bytes),
            last_used_at_ms: None,
            observed_since_ms: 1,
            verified_at_ms: Some(1),
            eligible_at_ms: None,
            safety: Safety::NeedsReview,
            reasons: vec![],
            protected: false,
            deletable: false,
            automatic_eligible: false,
            dependencies: vec![],
            aliases: vec![],
            removed_at_ms: None,
        },
        locator: Locator::Directory {
            path: path.into(),
            device: measured.device,
            inode: measured.inode,
            root: fixture._temporary.path().into(),
            git_root: None,
        },
        resource_key: format!("fs:{}:{}", measured.device, measured.inode),
        ancestor_keys: vec![],
        fingerprint: "fixture".into(),
        owner_deployment: None,
        last_activity_signature: "fixture".into(),
        discovered_effect: Effect::Rebuildable,
        disposal_approved: false,
        disposal_reason: None,
        blockers: vec![],
        recovery_lineage: None,
        recovery_verified: false,
        recovery_created_at_ms: None,
        private_aliases: vec![],
        retention_eligible: false,
        ignored_review: None,
        next_output_baseline: None,
        configured_checkout: None,
        worktree_baseline: None,
        directory_baseline: None,
        cargo_build: None,
    };
    fixture.database.transaction(|c|{c.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms) VALUES($1,$2,'build_output',1,$3::jsonb,1)",params![id,repository,json(&record)?])?;Ok(())}).unwrap();
    record
}

#[test]
fn artifact_associations_bind_retry_intent_ownership_and_real_external_bytes() {
    use api::artifacts::{Adopt, Detach, List};
    let fixture = Fixture::new();
    initialize(&fixture.repository);
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE repositories SET registered_by_uid=$1",
                [caller().uid],
            )?;
            Ok(())
        })
        .unwrap();
    let linked = fixture._temporary.path().join("artifact-feature");
    git(
        &fixture.repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let initial = configure(
        &service,
        &fixture,
        "Artifacts",
        vec![source("project-alpha", &["project-alpha"])],
    );
    let project = initial.project.project_id;
    drain(&service, &project, "artifact-inventory");
    let snapshot = service.status(reference(&project), &caller()).unwrap();
    let primary = snapshot
        .checkouts
        .iter()
        .find(|row| row.role == "primary")
        .unwrap()
        .clone();
    let feature = snapshot
        .checkouts
        .iter()
        .find(|row| row.absolute_path.as_deref() == linked.to_str())
        .unwrap()
        .clone();
    let output = fixture._temporary.path().join("external-output");
    let record = save_project_artifact(&fixture, &output, "external-artifact", "project-alpha");
    let request = Adopt {
        project_id: project.clone(),
        worktree_id: primary.worktree_id.clone(),
        artifact_id: record.artifact.artifact_id.clone(),
        expected_checkout_revision: primary.revision,
        expected_artifact_revision: 1,
        expected_revision: 0,
        ownership: "exclusive".into(),
        idempotency_key: "adopt-first".into(),
    };
    let first = service.adopt_artifact(request.clone(), &caller()).unwrap();
    assert!(first.identity_valid);
    let mut changed = request.clone();
    changed.ownership = "shared".into();
    assert_eq!(
        service.adopt_artifact(changed, &caller()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    let other = Adopt {
        worktree_id: feature.worktree_id.clone(),
        expected_checkout_revision: feature.revision,
        idempotency_key: "adopt-other".into(),
        ownership: "shared".into(),
        ..request.clone()
    };
    assert!(service.adopt_artifact(other.clone(), &caller()).is_err());
    let shared = service
        .adopt_artifact(
            Adopt {
                expected_checkout_revision: primary.revision + 1,
                expected_revision: first.revision,
                ownership: "shared".into(),
                idempotency_key: "make-shared".into(),
                ..request.clone()
            },
            &caller(),
        )
        .unwrap();
    let second = service.adopt_artifact(other, &caller()).unwrap();
    assert!(second.has_other_owners);
    assert_eq!(second.other_checkout_count, 1);
    assert!(
        service
            .adopt_artifact(
                Adopt {
                    expected_checkout_revision: primary.revision + 2,
                    expected_revision: shared.revision,
                    idempotency_key: "reject-exclusive-update".into(),
                    ..request.clone()
                },
                &caller()
            )
            .is_err()
    );
    let nested = linked.join("target");
    save_project_artifact(&fixture, &nested, "nested-artifact", "project-alpha");
    let reserved_plan = serde_json::json!({"checkout_removal":{"targets":[{"binding":{"project_id":project,"worktree_id":feature.worktree_id,"physical_repository_id":"project-alpha","path":linked}}]},"records":[]});
    fixture.database.transaction(|c|{
        c.execute("INSERT INTO storage_plans(plan_id,plan_json,created_at_ms,actor) VALUES('ownership-plan',$1::jsonb,1,'fixture')",[reserved_plan.to_string()])?;
        c.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms) VALUES('ownership-cleanup','cleanup','queued','ownership-cleanup','fixture','fixture',$1,$2::jsonb,'{}',1)",params![caller().uid,serde_json::json!({"plan_id":"ownership-plan"}).to_string()])?;
        Ok(())
    }).unwrap();
    assert_eq!(
        service
            .adopt_artifact(
                Adopt {
                    expected_checkout_revision: primary.revision + 2,
                    artifact_id: "nested-artifact".into(),
                    ownership: "shared".into(),
                    idempotency_key: "queued-nested-owner".into(),
                    ..request.clone()
                },
                &caller()
            )
            .unwrap_err()
            .code,
        ErrorCode::Busy,
        "an accepted removal reserves nested output even when adoption targets another checkout"
    );
    assert_eq!(
        service
            .detach_artifact(
                Detach {
                    project_id: project.clone(),
                    worktree_id: feature.worktree_id.clone(),
                    association_id: second.association_id.clone(),
                    expected_revision: second.revision,
                    idempotency_key: "queued-detach".into()
                },
                &caller()
            )
            .unwrap_err()
            .code,
        ErrorCode::Busy
    );
    fixture
        .database
        .transaction(|c| {
            c.execute(
                "UPDATE storage_jobs SET state='cancelled' WHERE job_id='ownership-cleanup'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    // The unlinked nested target disappears while its inventory row
    // remains live. This refusal must survive the maintenance handoff.
    let records = || {
        fixture.database.read(|c| {
            artifacts::checkout_records(c, &project, &feature.worktree_id, "project-alpha", &linked)
        })
    };
    assert!(
        records()
            .unwrap()
            .iter()
            .any(|r| r.artifact.artifact_id == "nested-artifact")
    );
    fs::remove_dir_all(&nested).unwrap();
    assert!(matches!(
        records(), Err(DatabaseError::Domain(error)) if error.message == "checkout_nested_artifact_changed"
    ));
    let detach = Detach {
        project_id: project.clone(),
        worktree_id: feature.worktree_id.clone(),
        association_id: second.association_id,
        expected_revision: second.revision,
        idempotency_key: "detach-other".into(),
    };
    let detached = service.detach_artifact(detach.clone(), &caller()).unwrap();
    assert!(!detached.active);
    assert_eq!(
        service.detach_artifact(detach, &caller()).unwrap().revision,
        detached.revision
    );
    // Native storage can retain distinct locator records for one allocation.
    // Keep their raw per-artifact accounting IDs different, just as production
    // candidates do before the storage read projection normalizes them.
    let alias = save_project_artifact(
        &fixture,
        &output,
        "external-artifact-alias",
        "project-alpha",
    );
    assert_eq!(alias.resource_key, record.resource_key);
    assert_ne!(alias.artifact.accounting_id, record.artifact.accounting_id);
    let feature_current = service
        .checkout(
            api::CheckoutItem {
                project_id: project.clone(),
                worktree_id: feature.worktree_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    let alias_owner = service
        .adopt_artifact(
            Adopt {
                project_id: project.clone(),
                worktree_id: feature.worktree_id.clone(),
                artifact_id: alias.artifact.artifact_id,
                expected_checkout_revision: feature_current.revision,
                expected_artifact_revision: 1,
                expected_revision: 0,
                ownership: "shared".into(),
                idempotency_key: "adopt-shared-allocation-alias".into(),
            },
            &caller(),
        )
        .unwrap();
    assert!(alias_owner.has_other_owners);
    // A project may have many other outputs under the same registered
    // repository. A similarly named sibling is outside both checkouts,
    // while an explicitly linked external allocation must still be counted.
    fixture.database.transaction(|c| {
        c.execute(
            "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
             SELECT 'other-'||n,repository_id,kind,revision,
                jsonb_set(jsonb_set(jsonb_set(record_json,
                  '{artifact,artifact_id}',to_jsonb('other-'||n)),
                  '{resource_key}',to_jsonb('other-key-'||n)),
                  '{locator,path}',to_jsonb($1::text||'-sibling/'||n)),1
             FROM storage_artifacts CROSS JOIN generate_series(1,4097) AS n
             WHERE artifact_id='external-artifact'",
            [fixture.repository.to_str().unwrap()],
        )?;
        Ok(())
    }).unwrap();
    drain(&service, &project, "artifact-accounting");
    assert_eq!(
        service
            .adopt_artifact(request.clone(), &caller())
            .unwrap()
            .association_id,
        first.association_id,
        "an exact retry survives checkout observation revisions"
    );
    let measured = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(
        measured.storage.build_bytes, record.artifact.allocated_bytes,
        "different records for the same native allocation must contribute bytes once"
    );
    assert_eq!(
        fixture
            .database
            .read(|c| Ok(c.query_row(
                "SELECT count(*) FROM project_storage WHERE project_id=$1 AND kind='build'",
                [&project],
                |row| row.get::<_, u32>(0)
            )?))
            .unwrap(),
        1
    );
    let shared_feature = measured
        .checkouts
        .iter()
        .find(|row| row.worktree_id == feature.worktree_id)
        .unwrap();
    assert_eq!(
        shared_feature.build_bytes, record.artifact.allocated_bytes,
        "each owner still displays its linked output"
    );
    service
        .detach_artifact(
            Detach {
                project_id: project.clone(),
                worktree_id: feature.worktree_id.clone(),
                association_id: alias_owner.association_id,
                expected_revision: alias_owner.revision,
                idempotency_key: "detach-allocation-alias".into(),
            },
            &caller(),
        )
        .unwrap();
    let primary = measured
        .checkouts
        .iter()
        .find(|row| row.worktree_id == primary.worktree_id)
        .unwrap();
    assert_eq!(primary.build_bytes, record.artifact.allocated_bytes);
    assert!(
        primary
            .locations
            .iter()
            .any(|location| location.artifact_id.as_deref() == Some("external-artifact"))
    );
    let moved = fixture._temporary.path().join("retained-old-output");
    fs::rename(&output, &moved).unwrap();
    fs::create_dir(&output).unwrap();
    let associations = service
        .artifact_associations(
            List {
                project_id: project.clone(),
                worktree_id: primary.worktree_id.clone(),
                cursor: None,
                limit: 50,
            },
            &caller(),
        )
        .unwrap();
    assert!(!associations.associations[0].identity_valid);
    assert_eq!(associations.associations[0].location.allocated_bytes, None);
    assert!(matches!(
        fixture.database.read(|c| artifacts::active_records(c, &project, &primary.worktree_id)),
        Err(DatabaseError::Domain(error)) if error.message == "checkout_artifact_identity_unverified"
    ));
    drain(&service, &project, "replacement-output");
    let stale = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(stale.storage.build_bytes, None);
    assert!(stale.storage.unmeasured_count > 0);
    let detached = service
        .detach_artifact(
            Detach {
                project_id: project.clone(),
                worktree_id: primary.worktree_id.clone(),
                association_id: first.association_id,
                expected_revision: shared.revision,
                idempotency_key: "detach-stale".into(),
            },
            &caller(),
        )
        .unwrap();
    assert!(
        !detached.active,
        "stale ownership can be detached without treating the replacement as owned"
    );
    drain(&service, &project, "remove-stale-accounting");
    assert_eq!(
        fixture
            .database
            .read(|c| Ok(c.query_row(
                "SELECT count(*) FROM project_storage WHERE project_id=$1 AND kind='build'",
                [&project],
                |r| r.get::<_, u32>(0)
            )?))
            .unwrap(),
        0
    );
    let race_output = fixture._temporary.path().join("racing-output");
    save_project_artifact(&fixture, &race_output, "racing-artifact", "project-alpha");
    let current = service.status(reference(&project), &caller()).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = current
        .checkouts
        .iter()
        .take(2)
        .enumerate()
        .map(|(index, checkout)| {
            let service = service.clone();
            let barrier = barrier.clone();
            let request = Adopt {
                project_id: project.clone(),
                worktree_id: checkout.worktree_id.clone(),
                artifact_id: "racing-artifact".into(),
                expected_checkout_revision: checkout.revision,
                expected_artifact_revision: 1,
                expected_revision: 0,
                ownership: "exclusive".into(),
                idempotency_key: format!("racing-owner-{index}"),
            };
            std::thread::spawn(move || {
                barrier.wait();
                service.adopt_artifact(request, &caller())
            })
        })
        .collect();
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(
                |result| matches!(result,Err(error) if error.code==ErrorCode::ConfigurationConflict)
            )
            .count(),
        1
    );
    let concurrent_output = fixture._temporary.path().join("refresh-concurrent-output");
    save_project_artifact(
        &fixture,
        &concurrent_output,
        "refresh-concurrent-artifact",
        "project-alpha",
    );
    let current = service.status(reference(&project), &caller()).unwrap();
    let target = &current.checkouts[0];
    let concurrent = Adopt {
        project_id: project.clone(),
        worktree_id: target.worktree_id.clone(),
        artifact_id: "refresh-concurrent-artifact".into(),
        expected_checkout_revision: target.revision,
        expected_artifact_revision: 1,
        expected_revision: 0,
        ownership: "exclusive".into(),
        idempotency_key: "refresh-concurrent-adoption".into(),
    };
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let refresh_thread = {
        let service = service.clone();
        let project = project.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            drain(&service, &project, "refresh-with-association-edit")
        })
    };
    barrier.wait();
    let adopted = service.adopt_artifact(concurrent.clone(), &caller());
    refresh_thread.join().unwrap();
    if let Err(error) = adopted {
        assert_eq!(
            error.code,
            ErrorCode::ConfigurationConflict,
            "a refreshed observation may require a newer revision; a lock-order failure is not a valid conflict"
        );
        let current = service.status(reference(&project), &caller()).unwrap();
        let target = current
            .checkouts
            .iter()
            .find(|row| row.worktree_id == concurrent.worktree_id)
            .unwrap();
        service
            .adopt_artifact(
                Adopt {
                    expected_checkout_revision: target.revision,
                    ..concurrent.clone()
                },
                &caller(),
            )
            .unwrap();
    }
    drain(&service, &project, "concurrent-association-accounted");
    let current = service.status(reference(&project), &caller()).unwrap();
    assert!(
        current
            .checkouts
            .iter()
            .find(|row| row.worktree_id == concurrent.worktree_id)
            .unwrap()
            .artifact_ids
            .iter()
            .any(|id| id == "refresh-concurrent-artifact")
    );
    // Keep the bound for a single genuinely oversized target. It comes
    // before the primary in path order and must not hide that later status.
    fixture.database.call(|c| {
        c.execute(
            "UPDATE storage_artifacts SET record_json=jsonb_set(record_json,
             '{locator,path}',to_jsonb($1::text||'/'||artifact_id)) WHERE artifact_id LIKE 'other-%'",
            [linked.to_str().unwrap()],
        )?;
        Ok(())
    }).unwrap();
    fs::write(fixture.repository.join("new-local-file"), "present").unwrap();
    let failed = drain_refresh(&service, &project, "one-oversized-target");
    assert_eq!(failed.state, "partial");
    let error = failed.error.unwrap();
    assert!(
        error.contains(&feature.worktree_id) && error.contains("storage"),
        "{error}"
    );
    let latest = service.status(reference(&project), &caller()).unwrap();
    let affected = latest
        .checkouts
        .iter()
        .find(|row| row.worktree_id == feature.worktree_id)
        .unwrap();
    assert!(!affected.can_remove);
    assert!(affected.local_bytes.is_none());
    assert!(
        latest
            .checkouts
            .iter()
            .any(|row| row.role == "primary" && row.dirty == Some(true))
    );
}
