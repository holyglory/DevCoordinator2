use super::*;
use std::time::Instant;

fn populate_local_heads(root: &Path, range: std::ops::Range<usize>, head: &str) {
    use std::{io::Write, process::Stdio};
    let mut child = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.hooksPath=/dev/null", "update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for index in range {
        writeln!(input, "create refs/heads/feature-{index:05} {head}").unwrap();
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn registered_copy_survives_a_large_local_branch_inventory() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path().join("many");
    initialize(&root);
    let primary = service
        .registry
        .register(&root, caller().uid, caller().gid)
        .unwrap();
    let repo = &primary.repository_id;
    let project = configure(&service, &fixture, "Many", vec![source(repo, &[repo])])
        .project
        .project_id;
    let head = git(&root, &["rev-parse", "HEAD"]);
    // Count main as the first branch. Use complete Git input, not seeded projection rows.
    populate_local_heads(&root, 1..4096, &head);
    let before = Instant::now();
    drain(&service, &project, "limit");
    eprintln!("4096 branches in {} ms", before.elapsed().as_millis());
    let saved = service
        .status(reference(&project), &caller())
        .unwrap()
        .branches[0]
        .clone();
    let changed = service
        .update_branch(
            serde_json::from_value(serde_json::json!({
                "project_id": project, "branch_id": saved.branch_id,
                "expected_revision": saved.revision, "intent":"Keep this", "owner":"Maintainer",
                "lifecycle":"paused"
            }))
            .unwrap(),
            &caller(),
        )
        .unwrap();
    let copy = fixture._temporary.path().join("registered");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "registered",
            copy.to_str().unwrap(),
        ],
    );
    let identity = service
        .registry
        .register(&copy, caller().uid, caller().gid)
        .unwrap();
    let job = drain_refresh(&service, &project, "beyond-limit");
    let row = service.checkout(
        api::CheckoutItem {
            project_id: project.clone(),
            worktree_id: identity.worktree_id.clone(),
        },
        &caller(),
    );
    assert_eq!(
        job.state,
        "succeeded",
        "refresh {job:?}, lookup {:?}",
        row.as_ref().err()
    );
    let row = row.unwrap();
    assert_eq!(row.worktree_id, identity.worktree_id);
    assert_eq!(row.registration_state, "registered");
    assert_eq!(row.head.as_ref(), Some(&head));
    assert_eq!(row.dirty, Some(false));
    let all = all_branches(&service, &project);
    assert_eq!(all.len(), 4097);
    assert_eq!(
        all.iter()
            .map(|b| &b.branch_id)
            .collect::<BTreeSet<_>>()
            .len(),
        4097
    );
    assert!(
        all.iter()
            .all(|b| b.local_present && b.head.as_ref() == Some(&head))
    );
    let kept = all
        .iter()
        .find(|b| b.branch_id == changed.branch_id)
        .unwrap();
    assert_eq!(kept.intent, changed.intent);
    assert_eq!(kept.lifecycle, "paused");
    assert_eq!(kept.owner, changed.owner);
    assert_eq!(kept.revision, changed.revision);

    let saved_head = |name: &str| {
        let mut query = page(&project, 2);
        query.query = Some(name.into());
        let matches = service.branches(query, &caller()).unwrap().branches;
        assert_eq!(matches.len(), 1);
        matches.into_iter().next().unwrap()
    };
    let moved = "feature-04095";
    let removed = "feature-04094";
    let published = service
        .status(reference(&project), &caller())
        .unwrap()
        .refreshed_at;
    let later = git(
        &root,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "next"],
    );
    git(
        &root,
        &["update-ref", &format!("refs/heads/{moved}"), &later],
    );
    git(&root, &["branch", "-D", removed]);
    let interrupted = start(&service, &project, "unreadable-last-page");
    visit_refresh_worker(&fixture);
    let waiting = read(&service, &interrupted);
    assert_eq!(waiting.state, "running");
    let progress = waiting.refresh_progress.unwrap();
    assert_eq!(progress.phase, api::RefreshPhase::Inventory);
    assert_eq!(progress.inventories_processed, 0);
    assert!(progress.last_progress_at.is_some());
    assert_eq!(saved_head(moved).head.as_ref(), Some(&head));
    assert!(saved_head(removed).local_present);
    // Git warns and returns success while omitting the broken ref.
    let broken = root.join(".git/refs/heads/feature-00001");
    fs::write(&broken, "malformed\n").unwrap();
    visit_refresh_worker(&fixture);
    let held = read(&service, &interrupted);
    assert_eq!(held.state, "partial", "{held:?}");
    assert!(
        held.error
            .unwrap()
            .contains("incomplete branch or worktree")
    );
    assert_eq!(saved_head(moved).head.as_ref(), Some(&head));
    assert!(saved_head(removed).local_present);
    assert!(saved_head("feature-00001").local_present);
    let reviewed = || {
        service
            .checkout(
                api::CheckoutItem {
                    project_id: project.clone(),
                    worktree_id: identity.worktree_id.clone(),
                },
                &caller(),
            )
            .unwrap()
    };
    let held_copy = reviewed();
    assert_eq!(held_copy.head, row.head);
    assert!(!held_copy.can_remove);
    assert!(
        held_copy
            .protection_reasons
            .iter()
            .any(|r| r == INCOMPLETE_INVENTORY)
    );
    assert_eq!(
        service
            .status(reference(&project), &caller())
            .unwrap()
            .refreshed_at,
        published
    );
    fs::write(&broken, format!("{head}\n")).unwrap();
    let unstable = start(&service, &project, "unstable");
    visit_refresh_worker(&fixture);
    git(&root, &["update-ref", "refs/heads/feature-00004", &later]);
    visit_refresh_worker(&fixture);
    git(&root, &["update-ref", "refs/heads/feature-00005", &later]);
    visit_refresh_worker(&fixture);
    let partial = read(&service, &unstable);
    assert_eq!(partial.state, "partial", "{partial:?}");
    assert!(partial.error.unwrap().contains("changed repeatedly"));
    assert_eq!(saved_head("feature-00004").head.as_ref(), Some(&head));
    assert_eq!(saved_head("feature-00005").head.as_ref(), Some(&head));
    assert!(saved_head(removed).local_present);
    let changed_again = start(&service, &project, "moving");
    visit_refresh_worker(&fixture);
    let alias = start(&service, &project, "moving-alias");
    assert_eq!(alias.job_id, changed_again.job_id);
    git(&root, &["update-ref", "refs/heads/feature-00003", &later]);
    visit_refresh_worker(&fixture);
    let verifying = read(&service, &changed_again);
    assert_eq!(verifying.refresh_progress.unwrap().inventories_processed, 0);
    assert!(saved_head(removed).local_present);
    let success = drain_refresh(&service, &project, "moving-alias");
    assert_eq!(success.job_id, alias.job_id);
    assert_eq!(success.state, "succeeded", "{success:?}");
    assert!(
        !reviewed()
            .protection_reasons
            .iter()
            .any(|r| r == INCOMPLETE_INVENTORY)
    );
    assert_eq!(saved_head(moved).head.as_ref(), Some(&later));
    assert_eq!(saved_head("feature-00003").head.as_ref(), Some(&later));
    assert!(!saved_head(removed).local_present);

    // The old fixed count rejected this entire otherwise valid inventory.
    // The previous revision's cursor must not skip newly inserted rows.
    let mut stale = page(&project, 2);
    stale.cursor = service
        .branches(stale.clone(), &caller())
        .unwrap()
        .next_cursor;
    let mut old_copies = page(&project, 1);
    old_copies.cursor = service
        .checkouts(old_copies.clone(), &caller())
        .unwrap()
        .next_cursor;
    assert!(stale.cursor.is_some() && old_copies.cursor.is_some());
    for first in (4096..16385).step_by(1024) {
        populate_local_heads(&root, first..(first + 1024).min(16385), &head);
    }
    let complete = drain_refresh(&service, &project, "over-local-limit");
    assert_eq!(complete.state, "succeeded", "{complete:?}");
    let progress = serde_json::to_value(complete.refresh_progress).unwrap();
    assert!(progress["local_branch_pages"].as_u64().unwrap() > 64);
    assert_eq!(saved_head(moved).head.as_ref(), Some(&later));
    assert!(!saved_head(removed).local_present);
    assert_eq!(saved_head("feature-16384").head.as_ref(), Some(&head));
    assert_eq!(
        service.branches(stale, &caller()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    assert_eq!(
        service.checkouts(old_copies, &caller()).unwrap_err().code,
        ErrorCode::ConfigurationConflict
    );
    let mut query = page(&project, 1);
    let initial = service.branches(query.clone(), &caller()).unwrap();
    query.cursor = initial.next_cursor.clone();
    let next = service.branches(query, &caller()).unwrap();
    assert_ne!(initial.branches[0].branch_id, next.branches[0].branch_id);
    let version = |page| serde_json::to_value(page).unwrap()["inventory_revision"].clone();
    assert!(version(&initial).is_string());
    assert_eq!(version(&initial), version(&next));
    assert_eq!(
        service
            .checkout(
                api::CheckoutItem {
                    project_id: project.clone(),
                    worktree_id: identity.worktree_id,
                },
                &caller()
            )
            .unwrap()
            .head
            .as_ref(),
        Some(&head)
    );
}

#[test]
fn remote_absence_requires_a_complete_page_and_covers_all_local_branches() {
    use crate::project::github::tests::{Fixture as HttpFixture, Step};
    use serde_json::json;

    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path().join("sparse-remote");
    initialize(&root);
    let primary = service
        .registry
        .register(&root, caller().uid, caller().gid)
        .unwrap();
    let repo = &primary.repository_id;
    let mut origin = source(repo, &[repo]);
    origin.github_url = Some("https://github.com/fixture-owner/fixture-project".into());
    let project = configure(&service, &fixture, "Sparse", vec![origin])
        .project
        .project_id;
    let head = git(&root, &["rev-parse", "HEAD"]);
    populate_local_heads(&root, 1..4328, &head);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let endpoint = "/repos/fixture-owner/fixture-project";
    let info = json!({"owner":{"login":"fixture-owner"},"name":"fixture-project","default_branch":"main","node_id":"R_fixture"});
    let first = format!("{endpoint}/branches?per_page=100&page=1");
    let branch = json!([{"name":"main","commit":{"sha":head},"protected":false}]);
    let incomplete = runtime.block_on(HttpFixture::start(vec![
        Step::get(endpoint, info.clone()),
        Step::get(&first, branch.clone()).header(
            "Link",
            "<{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"next\"",
        ),
        Step::get(
            format!("{endpoint}/branches?per_page=100&page=2"),
            json!({}),
        ),
    ]));
    let partial = drain_refresh_kind(
        &service.clone().with_github(incomplete.client()),
        &project,
        "incomplete",
        true,
    );
    assert_eq!(partial.state, "partial", "{partial:?}");
    assert!(partial.error.unwrap().contains("GitHub branches"));
    runtime.block_on(incomplete.finish());
    // Both responses are valid, but the branch moved between passes. Do
    // not publish the prefix, create the new branch, or infer any absence.
    let moving = runtime.block_on(HttpFixture::start(vec![
        Step::get(endpoint, info.clone()),
        Step::get(&first, branch.clone()).header(
            "Link",
            "<{origin}/repositories/42/branches?per_page=100&page=2>; rel=\"next\"",
        ),
        Step::get(
            format!("{endpoint}/branches?per_page=100&page=2"),
            json!([{"name":"new-branch","commit":{"sha":head},"protected":false}]),
        ),
        Step::get(
            &first,
            json!([{"name":"main","commit":{"sha":"a".repeat(40)},"protected":false}]),
        ),
    ]));
    let moved = drain_refresh_kind(
        &service.clone().with_github(moving.client()),
        &project,
        "moving",
        true,
    );
    runtime.block_on(moving.finish());
    assert_eq!(moved.state, "partial", "{moved:?}");
    let progress = moved.refresh_progress.unwrap();
    assert_eq!(progress.remote_branch_pages, 2);
    assert_eq!(progress.failures.len(), 1);
    assert_eq!(progress.failures[0].repository_id.as_ref(), Some(repo));
    assert!(
        progress.failures[0]
            .reason
            .contains("changed during inspection")
    );
    let rows = all_branches(&service, &project);
    assert_eq!(rows.len(), 4328);
    for row in &rows {
        assert!(row.local_present && row.head.as_ref() == Some(&head));
        assert_eq!(
            row.remote_present, None,
            "a partial page must not overwrite remote status"
        );
    }

    // Only the branch list succeeds. A later PR failure cannot invalidate
    // it, and local branches beyond the first 4,097 must also be reconciled.
    let first_name = &rows
        .iter()
        .min_by_key(|row| &row.branch_id)
        .unwrap()
        .branch_name;
    let pull = format!(
        "{endpoint}/pulls?per_page=100&page=1&state=all&head=fixture-owner%3A{first_name}&sort=updated&direction=desc"
    );
    // Cross both the former 4,096-name limit and the 256-row publication
    // boundary. The last 231 local names are absent only after both passes.
    let advertised = rows
        .iter()
        .take(4097)
        .map(|row| row.branch_name.clone())
        .collect::<BTreeSet<_>>();
    let names = advertised
        .iter()
        .map(|name| json!({"name":name,"commit":{"sha":head},"protected":false}))
        .collect::<Vec<_>>();
    let mut steps = vec![Step::get(endpoint, info)];
    for _ in 0..2 {
        for (page, entries) in names.chunks(100).enumerate() {
            let current = page + 1;
            let mut step = Step::get(
                format!("{endpoint}/branches?per_page=100&page={current}"),
                json!(entries),
            );
            if current * 100 < names.len() {
                step = step.header(
                    "Link",
                    format!(
                        "<{{origin}}/repositories/42/branches?per_page=100&page={}>; rel=\"next\"",
                        current + 1,
                    ),
                );
            }
            steps.push(step);
        }
    }
    steps.push(Step::get(pull, json!({})));
    let remote = runtime.block_on(HttpFixture::start(steps));
    let result = drain_refresh_kind(
        &service.clone().with_github(remote.client()),
        &project,
        "complete-branches",
        true,
    );
    assert_eq!(result.state, "partial", "{result:?}");
    assert!(result.error.unwrap().contains("GitHub pull requests"));
    assert_eq!(result.refresh_progress.unwrap().remote_branch_pages, 82);
    runtime.block_on(remote.finish());
    let current = all_branches(&service, &project);
    assert_eq!(current.len(), rows.len());
    for (before, row) in rows.iter().zip(current.iter()) {
        assert_eq!(row.branch_id, before.branch_id);
        assert!(row.local_present && row.head.as_ref() == Some(&head));
        assert_eq!(
            row.remote_present,
            Some(advertised.contains(&row.branch_name))
        );
    }
}

#[test]
#[ignore = "full local Git inventory with 911 real checkouts and an isolated PostgreSQL authority"]
fn large_local_inventory_registers_every_copy_across_restarts() {
    let fixture = Fixture::new();
    let fresh = || {
        ProjectService::new(
            fixture.database.clone(),
            Registry::new(fixture.database.clone()),
        )
    };
    let service = fresh();
    let base = fixture._temporary.path();
    let root = base.join("many");
    initialize(&root);
    let primary = service
        .registry
        .register(&root, caller().uid, caller().gid)
        .unwrap();
    let repo = &primary.repository_id;
    let project = configure(&service, &fixture, "Local", vec![source(repo, &[repo])])
        .project
        .project_id;
    drain(&service, &project, "prior");
    let initial = all_branches(&service, &project);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let mut ids = BTreeMap::from([("main".to_string(), primary.worktree_id)]);
    populate_local_heads(&root, 1..4328, &head);
    let began = Instant::now();
    for index in 1..=910 {
        let branch = format!("feature-{index:05}");
        let path = base.join(&branch);
        git(
            &root,
            &["worktree", "add", "-q", path.to_str().unwrap(), &branch],
        );
        let entry = service
            .registry
            .register(&path, caller().uid, caller().gid)
            .unwrap();
        assert_eq!(&entry.repository_id, repo);
        ids.insert(branch, entry.worktree_id);
    }
    assert_eq!(ids.len(), 911);
    eprintln!(
        "registered {} copies in {} ms",
        ids.len(),
        began.elapsed().as_millis()
    );
    let job = start(&service, &project, "all-local");
    let reference = api::CheckoutItem {
        project_id: project.clone(),
        worktree_id: ids["feature-00910"].clone(),
    };
    assert_eq!(
        service
            .checkout(reference.clone(), &caller())
            .unwrap_err()
            .code,
        ErrorCode::RepositoryNotFound
    );
    // There must be two matching complete reads. One deferred timeout may
    // occur on either visit, and must not publish or count an inventory.
    let mut retried = false;
    let mut publish = None;
    for complete_reads in 0..2 {
        let progress = loop {
            visit_refresh_worker(&fixture);
            let current = read(&service, &job);
            assert_eq!(current.state, "running", "{current:?}");
            let progress = current.refresh_progress.unwrap();
            assert!(!progress.incomplete);
            assert_eq!(progress.checkouts_processed, 0);
            if progress.phase != api::RefreshPhase::Retry {
                assert_eq!(progress.inspection_retries, u32::from(retried));
                break progress;
            }
            assert!(!retried);
            retried = true;
            assert_eq!(progress.inspection_retries, 1);
            assert_eq!(progress.inventories_processed, 0);
            assert_eq!(all_branches(&service, &project), initial);
        };
        if complete_reads == 0 {
            assert_eq!(progress.phase, api::RefreshPhase::Inventory);
            assert_eq!(progress.inventories_processed, 0);
            assert_eq!(all_branches(&service, &project), initial);
            publish = Some(Instant::now());
        } else {
            assert_eq!(progress.phase, api::RefreshPhase::Checkouts);
            assert_eq!(progress.inventories_processed, 1);
        }
    }
    let publish = publish.unwrap();
    eprintln!(
        "inventory retries before publication: {}",
        u32::from(retried)
    );
    let row = service.checkout(reference.clone(), &caller()).unwrap();
    assert_eq!(row.head.as_ref(), Some(&head));
    assert_eq!(row.dirty, None);
    assert!(!row.can_remove);
    eprintln!(
        "published 4328 heads and 911 copies in {} ms",
        publish.elapsed().as_millis()
    );
    let mut count = 0;
    let mut finished = false;
    for turn in 1..=1024 {
        let resumed = fresh();
        let mut budget = Budget::new(Duration::from_secs(10), 256, 256 * 1024);
        let step = resumed.refresh_step(&mut budget);
        assert!(matches!(
            step.status,
            crate::maintenance::JobStatus::Complete
        ));
        let current = read(&resumed, &job);
        let progress = current.refresh_progress.as_ref().unwrap();
        assert!(
            progress.checkouts_processed >= count && progress.checkouts_processed <= count + 16
        );
        count = progress.checkouts_processed;
        if turn == 1 {
            assert!(count > 0 && count < 911);
            assert_eq!(start(&resumed, &project, "all-alias").job_id, job.job_id);
        }
        if current.finished_at.is_some() {
            assert_eq!(current.state, "succeeded", "{current:?}");
            assert_eq!(progress.phase, api::RefreshPhase::Complete);
            assert_eq!(start(&resumed, &project, "all-alias"), current);
            eprintln!("verified {count} checkouts in {turn} turns");
            finished = true;
            break;
        }
    }
    assert!(finished);
    assert_eq!(count, 911);
    let result = service.checkout(reference, &caller()).unwrap();
    assert_eq!(result.dirty, Some(false));
    assert_eq!(result.worktree_id, ids["feature-00910"]);
    let mut cached = page(&project, 100);
    let mut branches = BTreeMap::new();
    let mut keys = BTreeSet::new();
    let mut seen = BTreeSet::new();
    loop {
        let response = service.branches(cached.clone(), &caller()).unwrap();
        for row in response.branches {
            assert!(row.local_present && row.head.as_ref() == Some(&head));
            assert_eq!(row.remote_present, None);
            assert!(keys.insert(row.branch_id.clone()));
            assert_eq!(
                row.worktree_ids.as_slice(),
                ids.get(&row.branch_name).cloned().as_slice()
            );
            assert!(branches.insert(row.branch_name, row.branch_id).is_none());
        }
        cached.cursor = response.next_cursor;
        let Some(token) = cached.cursor.as_ref() else {
            break;
        };
        assert!(seen.insert(token.clone()) && seen.len() < 100);
    }
    assert_eq!(branches.len(), 4328);
    assert_eq!(branches["main"], initial[0].branch_id);
    assert!((1..4328).all(|n| branches.contains_key(&format!("feature-{n:05}"))));
    cached = page(&project, 100);
    let mut checkouts = BTreeMap::new();
    loop {
        let response = service.checkouts(cached.clone(), &caller()).unwrap();
        for row in response.checkouts {
            let name = row.branch_name.unwrap();
            assert_eq!(row.branch_id.as_ref(), Some(&branches[&name]));
            assert_eq!(row.head.as_ref(), Some(&head));
            assert_eq!(row.registration_state, "registered");
            assert_eq!(row.dirty, Some(false));
            assert!(checkouts.insert(name, row.worktree_id).is_none());
        }
        cached.cursor = response.next_cursor;
        let Some(token) = cached.cursor.as_ref() else {
            break;
        };
        assert!(seen.insert(token.clone()) && seen.len() < 150);
    }
    assert_eq!(checkouts, ids);
    eprintln!(
        "verified {} head IDs and {} checkout IDs across {} cached pages",
        branches.len(),
        ids.len(),
        seen.len() + 2
    );
}

#[test]
fn each_checkout_reads_its_own_outputs_without_scanning_the_repository() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path().join("alpha");
    initialize(&root);
    seed(&fixture, "alpha", &root, "alpha-main");
    let project = configure(
        &service,
        &fixture,
        "Catalogue",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    save_project_artifact(&fixture, &root.join("target"), "nested", "alpha");
    // Both paths share the entire bounded index key. The full suffix
    // and separator must decide whether the checkout owns the output.
    let deep = root.with_file_name("x".repeat(150)).join("y".repeat(130));
    save_project_artifact(&fixture, &deep.join("target"), "deep", "alpha");
    fixture.database.transaction(|c| {
        c.execute(
            "INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
             SELECT 'other-'||n,repository_id,kind,revision,
                jsonb_set(jsonb_set(jsonb_set(record_json,
                  '{artifact,artifact_id}',to_jsonb('other-'||n)),
                  '{resource_key}',to_jsonb('other-key-'||n)),
                  '{locator,path}',to_jsonb($1::text||'-sibling/'||n)),1
             FROM storage_artifacts CROSS JOIN generate_series(1,5073) AS n
             WHERE artifact_id='nested'",
            [root.to_str().unwrap()],
        )?;
        c.execute_batch("ANALYZE storage_artifacts; ANALYZE project_checkout_artifacts")?;
        Ok(())
    }).unwrap();
    let mut scans = vec![];
    for (path, expected) in [
        (&root, 1),
        (&root.with_file_name("missing"), 0),
        (&deep, 1),
        (&deep.with_file_name("y".repeat(129)), 0),
    ] {
        let report: serde_json::Value = fixture
            .database
            .read(|c| {
                Ok(c.query_row(
                    &format!(
                        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
                        refresh::CHECKOUT_STORAGE
                    ),
                    params!["alpha", project, "alpha-main", path.to_str().unwrap()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let plan = &report[0]["Plan"];
        let blocks = plan["Shared Hit Blocks"].as_u64().unwrap()
            + plan["Shared Read Blocks"].as_u64().unwrap();
        let text = plan.to_string();
        let indexed = text.contains("storage_checkout_path_live");
        eprintln!(
            "unrelated=5073 matches={expected} blocks={blocks} indexed={indexed} execution_ms={}",
            report[0]["Execution Time"]
        );
        assert_eq!(plan["Actual Rows"], expected);
        if !indexed || blocks > 128 {
            scans.push((expected, blocks));
        }
    }
    assert!(
        scans.is_empty(),
        "checkout read unrelated storage: {scans:?}"
    );
}

#[test]
fn observed_and_bound_outputs_follow_the_serialized_owner() {
    use api::artifacts::Adopt;
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path().join("alpha");
    initialize(&root);
    seed(&fixture, "alpha", &root, "alpha-main");
    let project = configure(
        &service,
        &fixture,
        "Outputs",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    save_project_artifact(&fixture, &root.join("target"), "nested", "alpha");
    save_project_artifact(&fixture, &root.join("foreign"), "foreign", "project-alpha");
    // Older writers could leave the original scalar stale in either direction.
    fixture.database.transaction(|c| {
        c.execute_batch("UPDATE storage_artifacts SET repository_id=CASE artifact_id WHEN 'nested' THEN 'project-alpha' ELSE 'alpha' END
        WHERE artifact_id IN ('nested','foreign')")?;
        Ok(())
    }).unwrap();
    drain(&service, &project, "observe");
    let checkout = || {
        service
            .checkout(
                api::CheckoutItem {
                    project_id: project.clone(),
                    worktree_id: "alpha-main".into(),
                },
                &caller(),
            )
            .unwrap()
    };
    let observed = checkout();
    assert_eq!(observed.artifact_ids, ["nested"]);
    save_project_artifact(
        &fixture,
        &fixture._temporary.path().join("external"),
        "external",
        "alpha",
    );
    service
        .adopt_artifact(
            Adopt {
                project_id: project.clone(),
                worktree_id: observed.worktree_id,
                artifact_id: "external".into(),
                expected_checkout_revision: observed.revision,
                expected_artifact_revision: 1,
                expected_revision: 0,
                ownership: "exclusive".into(),
                idempotency_key: "external".into(),
            },
            &caller(),
        )
        .unwrap();
    drain(&service, &project, "linked");
    assert!(checkout().artifact_ids.iter().any(|id| id == "external"));
    fixture.database.transaction(|c| {
        c.execute_batch("UPDATE storage_artifacts SET record_json=jsonb_set(record_json,'{artifact,repository_id}',to_jsonb('project-alpha'::text)) WHERE artifact_id='external'")?;
        Ok(())
    }).unwrap();
    assert!(
        fixture
            .database
            .read(|c| artifacts::active_records(c, &project, "alpha-main"))
            .is_err()
    );
    let partial = drain_refresh(&service, &project, "changed");
    assert_eq!(partial.state, "partial");
    let held = checkout();
    assert!(held.local_bytes.is_none() && !held.can_remove);
}

fn start(service: &ProjectService, project: &str, key: &str) -> api::Job {
    service
        .refresh(
            api::Refresh {
                project_id: project.into(),
                idempotency_key: key.into(),
                include_remote: false,
            },
            &caller(),
        )
        .unwrap()
}

fn read(service: &ProjectService, job: &api::Job) -> api::Job {
    service
        .job(
            api::JobReference {
                project_id: job.project_id.clone(),
                job_id: job.job_id.clone(),
            },
            &caller(),
        )
        .unwrap()
}

#[test]
fn every_head_precedes_inspection_of_retained_copies() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    let sources = ["alpha", "bravo", "charlie"];
    for name in sources {
        let path = root.join(name);
        initialize(&path);
        seed(&fixture, name, &path, &format!("{name}-main"));
    }
    // Historical registrations stay inspectable after their directories go away.
    fixture.database.transaction(|c| {
        c.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at)
                   SELECT 'history-'||n,'alpha',$1::text||'/gone-'||n,'t','t'
                   FROM generate_series(1,96) n", [root.to_str().unwrap()])?;
        Ok(())
    }).unwrap();
    let project = configure(
        &service,
        &fixture,
        "Heads",
        sources.iter().map(|name| source(name, &[name])).collect(),
    )
    .project
    .project_id;
    let began = Instant::now();
    let baseline = drain_refresh(&service, &project, "old");
    assert_eq!(baseline.state, "succeeded");
    eprintln!(
        "retained copies=96 live=3 turns={} elapsed_ms={}",
        (baseline.revision - 1) / 2,
        began.elapsed().as_millis()
    );
    let prior = service.status(reference(&project), &caller()).unwrap();
    // Older refreshes appended a warning on every visit to a missing
    // checkout. Reconcile that history without dropping a distinct hold.
    fixture
        .database
        .transaction(|c| {
            assert_eq!(
                c.execute(
                    r#"UPDATE project_checkouts SET record_json=jsonb_set(
                       record_json,'{protection_reasons}',record_json->'protection_reasons' ||
                       '["checkout is absent from Git inventory","Git worktree is locked",
                         "checkout is absent from Git inventory"]'::jsonb)
                       WHERE project_id=$1 AND worktree_id='history-96'"#,
                    params![project],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let heads = sources.map(|name| {
        let path = root.join(name);
        git(
            &path,
            &["commit", "-qm", &format!("advance {name}"), "--allow-empty"],
        );
        git(&path, &["rev-parse", "HEAD"])
    });
    let job = start(&service, &project, "current");
    let queued = job.refresh_progress.as_ref().unwrap();
    assert_eq!(queued.phase, api::RefreshPhase::Inventory);
    assert_eq!(queued.repositories_total, 3);
    assert!(queued.last_progress_at.is_none());
    let started = Instant::now();
    for i in 1..=3 {
        visit_refresh_worker(&fixture);
        let progress = read(&service, &job).refresh_progress.unwrap();
        assert_eq!(progress.inventories_processed, i);
        assert_eq!(progress.checkouts_processed, 0);
        assert!(progress.last_progress_at.is_some());
        assert!(!progress.incomplete);
    }
    let active = read(&service, &job);
    let status = service.status(reference(&project), &caller()).unwrap();
    assert!(status.refreshing);
    assert_eq!(status.refreshed_at, prior.refreshed_at);
    assert_eq!(active.state, "running");
    assert_eq!(
        active.refresh_progress.unwrap().phase,
        api::RefreshPhase::Checkouts
    );
    for (name, head) in sources.iter().zip(heads) {
        let row = service
            .checkout(
                api::CheckoutItem {
                    project_id: project.clone(),
                    worktree_id: format!("{name}-main"),
                },
                &caller(),
            )
            .unwrap();
        assert_eq!(
            row.head.as_ref(),
            Some(&head),
            "publish {name} before any checkout inspection"
        );
        assert!(
            status
                .branches
                .iter()
                .any(|b| b.head.as_ref() == Some(&head) && b.repository_id == *name)
        );
        assert!(!row.can_remove && row.dirty.is_none());
    }
    eprintln!(
        "three changed heads visible after 3 visits elapsed_ms={}",
        started.elapsed().as_millis()
    );
    let mut budget = Budget::new(Duration::from_secs(10), 1, 256 * 1024);
    service.refresh_step(&mut budget);
    assert_eq!(
        read(&service, &job)
            .refresh_progress
            .unwrap()
            .checkouts_processed,
        1,
        "honor a narrower worker budget"
    );
    assert_eq!(budget.rows(), 1);
    let completed = drain_refresh(&service, &project, "current");
    assert_eq!(completed.state, "succeeded");
    let progress = completed.refresh_progress.as_ref().unwrap();
    assert_eq!(progress.phase, api::RefreshPhase::Complete);
    assert_eq!(progress.checkouts_processed, 99);
    assert_eq!(progress.inspection_retries, 0);
    assert!(!progress.incomplete);
    assert!(
        completed.revision < 96,
        "batch cheap retained rows, revision={}",
        completed.revision
    );
    let gone = service
        .checkout(
            api::CheckoutItem {
                project_id: project.clone(),
                worktree_id: "history-96".into(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(gone.exists, Some(false));
    assert!(!gone.can_remove && gone.dirty.is_none());
    for reason in [
        "checkout is absent from Git inventory",
        "Git worktree is locked",
        "checkout is missing",
    ] {
        assert_eq!(
            gone.protection_reasons
                .iter()
                .filter(|r| *r == reason)
                .count(),
            1,
            "{reason} in {:?}",
            gone.protection_reasons
        );
    }
}

#[test]
fn installer_sources_are_held_without_registering_them_as_developer_worktrees() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = Fixture::new();
    let mut service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    let repo = root.join("alpha");
    initialize(&repo);
    seed(&fixture, "alpha", &repo, "alpha-main");
    let cache = root.join("installer");
    fs::create_dir(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o711)).unwrap();
    service.installer_fixture = Some((cache.clone(), caller().uid));
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let pin = cache.join(&head);
    let admin = repo.join(".git/worktrees").join(&head);
    let pointer = pin.join(".git");
    git(
        &repo,
        &["worktree", "add", "-q", "--detach", pin.to_str().unwrap()],
    );
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o750)).unwrap();
    fs::set_permissions(&pointer, fs::Permissions::from_mode(0o600)).unwrap();
    let project = configure(
        &service,
        &fixture,
        "Private-pins",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    let inspect = |s: &ProjectService, key: &str, state: &str| {
        let job = drain_refresh(s, &project, key);
        assert_eq!(job.state, state, "{key} {:?}", job.error);
        let status = s.status(reference(&project), &caller()).unwrap();
        let primary = status
            .checkouts
            .iter()
            .find(|r| r.role == "primary")
            .unwrap();
        assert_eq!(primary.dirty, Some(false));
        let row = status
            .checkouts
            .iter()
            .find(|r| r.absolute_path.as_deref() == pin.to_str())
            .unwrap();
        assert_eq!(row.registration_state, "unregistered", "{key}");
        assert_eq!(row.exists, (state == "succeeded").then_some(true), "{key}");
        assert!(!row.can_remove && row.dirty.is_none() && row.local_bytes.is_none());
        assert_eq!(row.role, "deployment");
        assert!(!row.immutable_generation);
        let protected = fixture
            .database
            .read(|c| {
                c.query_row(
                    "SELECT protected_role FROM project_checkouts
                     WHERE project_id=$1 AND worktree_id=$2",
                    params![project, row.worktree_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .map_err(DatabaseError::from)
            })
            .unwrap();
        assert_eq!(protected.as_deref(), Some("deployment"));
        let reasons = &row.protection_reasons;
        assert_eq!(reasons.len(), reasons.iter().collect::<BTreeSet<_>>().len());
        assert!(reasons.iter().any(|r| r.contains("installer")));
        assert_eq!(
            reasons.iter().any(|r| r.contains("inspection unavailable")),
            state == "partial"
        );
        assert_eq!(
            fs::read_to_string(pin.join("source.txt")).unwrap(),
            "source\n"
        );
    };
    inspect(&service, "initial", "succeeded");
    let displaced = root.join("displaced-source");
    fs::rename(&pin, &displaced).unwrap();
    symlink(&displaced, &pin).unwrap();
    inspect(&service, "linked-directory", "partial");
    fs::remove_file(&pin).unwrap();
    fs::rename(&displaced, &pin).unwrap();
    // Migration can leave the private pointer referring to an alias of
    // the same physical Git directory.
    let alias = root.join("previous");
    symlink(&repo, &alias).unwrap();
    let original = fs::read_to_string(&pointer).unwrap();
    let aliased = original.replace(repo.to_str().unwrap(), alias.to_str().unwrap());
    fs::write(&pointer, &aliased).unwrap();
    inspect(&service, "alias", "succeeded");
    // The old rollback repair retained a second name for the new pointer.
    // Its owner record and the old pointer both refer to the prior alias.
    let old = cache.join(".metadata-recovery-A1b2c3");
    fs::create_dir(&old).unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o700)).unwrap();
    let saved = old.join("generated.git");
    fs::hard_link(&pointer, &saved).unwrap();
    inspect(&service, "unknown-link", "partial");
    let fresh = admin.with_file_name("fresh");
    fs::rename(&admin, &fresh).unwrap();
    fs::write(
        fresh.join("locked"),
        "Installer rollback source; reviewed installation lifecycle\n",
    )
    .unwrap();
    let replacement = aliased.replace(&head, "fresh");
    fs::write(&pointer, &replacement).unwrap();
    let marker = old.join("owner.json");
    let describe = |prior: &str| {
        fs::write(&marker, serde_json::to_vec(&serde_json::json!({
            "schema": 1, "purpose": "Exact generated-pointer recovery; assets must not be changed",
            "helperSha256": "a".repeat(64),
            "config": {"repository":alias, "cache":pin, "prior":prior, "canonical":"b".repeat(40)}
        })).unwrap()).unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    };
    fs::write(old.join("old.git"), &aliased).unwrap();
    fs::set_permissions(old.join("old.git"), fs::Permissions::from_mode(0o600)).unwrap();
    describe(&head);
    inspect(&service, "recovered-pointer", "succeeded");
    let lock = fresh.join("locked");
    let original_lock = fs::read(&lock).unwrap();
    fs::write(&lock, "different worktree").unwrap();
    inspect(&service, "other-lock", "partial");
    fs::write(&lock, original_lock).unwrap();
    fs::write(old.join("old.git"), "gitdir: /unrelated").unwrap();
    inspect(&service, "different-old-pointer", "partial");
    fs::write(old.join("old.git"), &aliased).unwrap();
    let detached = root.join("saved-admin");
    fs::rename(&fresh, &detached).unwrap();
    inspect(&service, "shared-without-admin", "partial");
    fs::rename(&detached, &fresh).unwrap();
    fs::write(&marker, "{}").unwrap();
    inspect(&service, "incomplete-record", "partial");
    describe(&"c".repeat(40));
    inspect(&service, "different-recovery", "partial");
    describe(&head);
    fs::set_permissions(&old, fs::Permissions::from_mode(0o750)).unwrap();
    inspect(&service, "shared-recovery", "partial");
    fs::set_permissions(&old, fs::Permissions::from_mode(0o700)).unwrap();
    let extra = root.join("extra");
    fs::hard_link(&saved, &extra).unwrap();
    inspect(&service, "extra-link", "partial");
    fs::remove_file(&extra).unwrap();
    fs::rename(&saved, &extra).unwrap();
    fs::write(&saved, &replacement).unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o600)).unwrap();
    inspect(&service, "copy-with-foreign-link", "partial");
    fs::remove_file(&saved).unwrap();
    symlink(&extra, &saved).unwrap();
    inspect(&service, "linked-recovery", "partial");
    fs::remove_file(&saved).unwrap();
    fs::rename(&extra, &saved).unwrap();
    inspect(&service, "recovered-again", "succeeded");
    assert_eq!(fs::read_to_string(&saved).unwrap(), replacement);
    fs::remove_file(&saved).unwrap();
    fs::remove_file(fresh.join("locked")).unwrap();
    fs::rename(&fresh, &admin).unwrap();
    fs::write(&pointer, &aliased).unwrap();
    let previous_head = fs::read(admin.join("HEAD")).unwrap();
    fs::write(admin.join("HEAD"), format!("{}\n", "1".repeat(40))).unwrap();
    inspect(&service, "different-commit", "partial");
    fs::write(admin.join("HEAD"), previous_head).unwrap();
    fs::rename(&pointer, pin.join("original")).unwrap();
    symlink("original", &pointer).unwrap();
    inspect(&service, "symlink", "partial");
    fs::rename(pin.join("original"), &pointer).unwrap();
    fs::write(&pointer, "gitdir: /unrelated/.git/worktrees/wrong\n").unwrap();
    inspect(&service, "wrong-repository", "partial");
    fs::write(&pointer, &aliased).unwrap();
    fs::set_permissions(&pointer, fs::Permissions::from_mode(0o644)).unwrap();
    inspect(&service, "unexpected-mode", "partial");
    fs::set_permissions(&pointer, fs::Permissions::from_mode(0o600)).unwrap();
    let mut foreign = service.clone();
    foreign.installer_fixture = Some((cache.clone(), caller().uid + 1));
    inspect(&foreign, "foreign", "partial");
    let old = fs::read(admin.join("gitdir")).unwrap();
    fs::write(admin.join("gitdir"), "wrong\n").unwrap();
    inspect(&service, "wrong-backlink", "partial");
    fs::write(admin.join("gitdir"), old).unwrap();
    fs::rename(&admin, root.join("archived-admin")).unwrap();
    fs::write(&pointer, aliased.replace(&head, "wrong")).unwrap();
    inspect(&service, "wrong-history", "partial");
    fs::write(&pointer, &aliased).unwrap();
    for key in ["historical", "again", "again-2"] {
        inspect(&service, key, "succeeded");
    }
    // Restore the exact directory and verify normal detached observation.
    fs::rename(root.join("archived-admin"), &admin).unwrap();
    inspect(&service, "restored", "succeeded");
    assert_eq!(fs::read_to_string(pointer).unwrap(), aliased);
}

#[test]
fn running_refresh_and_its_alias_wait_for_terminal_retry_advice() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    for name in ["alpha", "bravo"] {
        let path = root.join(name);
        initialize(&path);
        seed(&fixture, name, &path, &format!("{name}-main"));
    }
    let held = root.join("00-private");
    git(
        &root.join("alpha"),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "unavailable",
            held.to_str().unwrap(),
        ],
    );
    let project = configure(
        &service,
        &fixture,
        "Unavailable",
        vec![source("alpha", &["alpha"]), source("bravo", &["bravo"])],
    )
    .project
    .project_id;
    drain(&service, &project, "prior");
    let prior = service.status(reference(&project), &caller()).unwrap();
    let access = fs::metadata(&held).unwrap().permissions();
    fs::set_permissions(&held, fs::Permissions::from_mode(0o000)).unwrap();
    let job = start(&service, &project, "active");
    let mut running_error = false;
    let mut running_incomplete = false;
    let mut terminal = None;
    for _ in 0..14 {
        visit_refresh_worker(&fixture);
        let current = read(&service, &job);
        let replay = start(&service, &project, "active");
        assert_eq!(replay, current);
        if current.finished_at.is_some() {
            terminal = Some(current);
            break;
        }
        let alias = start(&service, &project, "alias");
        assert_eq!(alias.job_id, job.job_id);
        assert_eq!(current.refresh_progress, alias.refresh_progress);
        running_incomplete |= current.refresh_progress.unwrap().incomplete;
        running_error |= current.error.is_some() || alias.error.is_some();
    }
    fs::set_permissions(&held, access).unwrap();
    let terminal = terminal.unwrap();
    assert_eq!(terminal.state, "partial");
    assert!(running_incomplete);
    let progress = terminal.refresh_progress.as_ref().unwrap();
    assert!(progress.incomplete);
    assert_eq!(
        progress.inspection_retries, 0,
        "permission failures never auto-retry"
    );
    assert_eq!(progress.checkouts_processed, 3);
    let partial = service.status(reference(&project), &caller()).unwrap();
    assert_eq!(partial.refreshed_at, prior.refreshed_at);
    let copy = partial
        .checkouts
        .iter()
        .find(|r| r.absolute_path.as_deref() == held.to_str())
        .unwrap();
    assert!(copy.dirty.is_none() && !copy.can_remove && copy.local_bytes.is_none());
    let proof = serde_json::to_value(progress).unwrap();
    let failures = proof["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["physical_repository_id"], "alpha");
    assert_eq!(failures[0]["worktree_id"], copy.worktree_id);
    assert_eq!(failures[0]["stage"], "inspection");
    assert!(!proof.to_string().contains("00-private"));
    assert!(
        partial
            .repositories
            .iter()
            .any(|r| r.repository_id == "alpha" && r.refresh_state == "failed")
    );
    assert_eq!(start(&service, &project, "alias"), terminal);
    let reason = terminal.error.as_deref().unwrap();
    assert!(
        reason.contains("checkout")
            && reason.contains("new request key")
            && !reason.contains("00-private"),
        "{reason}"
    );
    assert!(
        !running_error,
        "an active refresh must not ask for a new request"
    );
}

#[test]
fn inventory_timeout_preserves_the_snapshot_and_retries_once_on_the_same_job() {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, path::PathBuf};
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path().join("alpha");
    initialize(&root);
    seed(&fixture, "alpha", &root, "alpha-main");
    let linked = fixture._temporary.path().join("linked");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "slow",
            linked.to_str().unwrap(),
        ],
    );
    let project = configure(
        &service,
        &fixture,
        "Inventory",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    drain(&service, &project, "prior");
    let before = all_branches(&service, &project);
    let admin = PathBuf::from(git(&linked, &["rev-parse", "--absolute-git-dir"]));
    let pointer = admin.join("gitdir");
    let saved = admin.join("saved-gitdir");
    let block = || {
        fs::rename(&pointer, &saved).unwrap();
        let raw = CString::new(pointer.as_os_str().as_bytes()).unwrap();
        // SAFETY: the live CString names only this disposable linked checkout's pointer.
        assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    };
    git(&root, &["branch", "added"]);
    let job = start(&service, &project, "slow");
    // Make the actual Git worktree listing stall until its native deadline.
    // A replacement worker must be able to continue with the original job.
    block();
    visit_refresh_worker(&fixture);
    fs::rename(&saved, &pointer).unwrap();
    let pending = read(&service, &job);
    let retry = pending.refresh_progress.as_ref().unwrap();
    assert_eq!(pending.state, "running", "{pending:?}");
    assert_eq!(retry.phase, api::RefreshPhase::Retry);
    assert_eq!(retry.inventories_processed, 0);
    assert_eq!(retry.checkouts_processed, 0);
    assert_eq!(retry.inspection_retries, 1);
    assert!(!retry.incomplete && pending.error.is_none());
    assert_eq!(all_branches(&service, &project), before);
    assert_eq!(start(&service, &project, "alias").job_id, job.job_id);
    visit_refresh_worker(&fixture);
    let resumed = read(&service, &job);
    assert_eq!(
        resumed.refresh_progress.unwrap().phase,
        api::RefreshPhase::Checkouts
    );
    let complete = drain_refresh(&service, &project, "alias");
    assert_eq!(complete.state, "succeeded", "{complete:?}");
    assert_eq!(complete.job_id, job.job_id);
    assert_eq!(complete.queued_at, job.queued_at);
    assert_eq!(complete.started_at, pending.started_at);
    let progress = complete.refresh_progress.unwrap();
    assert_eq!(progress.inspection_retries, 1);
    assert_eq!(progress.inventories_processed, 1);
    assert_eq!(progress.checkouts_processed, 2);
    assert!(!progress.incomplete);
    let after = all_branches(&service, &project);
    assert_eq!(after.len(), before.len() + 1);
    assert!(
        after
            .iter()
            .any(|b| b.branch_name == "added" && b.local_present)
    );

    // A permanently unavailable listing is bounded and cannot imply absence.
    git(&root, &["branch", "-d", "added"]);
    let stuck = start(&service, &project, "stuck");
    block();
    visit_refresh_worker(&fixture);
    visit_refresh_worker(&fixture);
    fs::rename(&saved, &pointer).unwrap();
    let held = read(&service, &stuck);
    assert_eq!(held.state, "partial", "{held:?}");
    let progress = held.refresh_progress.unwrap();
    assert!(progress.incomplete);
    assert_eq!(progress.inspection_retries, 1);
    assert_eq!(progress.inventories_processed, 1);
    assert_eq!(progress.checkouts_processed, 0);
    let error = held.error.unwrap();
    assert!(
        error.contains("inventory") && error.contains("new request key"),
        "{error}"
    );
    assert_eq!(all_branches(&service, &project), after);

    // A timeout between two complete reads must neither discard the first
    // digest nor allow a second change to start another comparison cycle.
    let head = git(&root, &["rev-parse", "HEAD"]);
    populate_local_heads(&root, 1..1025, &head);
    let changing = start(&service, &project, "changing");
    visit_refresh_worker(&fixture);
    assert_eq!(
        read(&service, &changing).refresh_progress.unwrap().phase,
        api::RefreshPhase::Inventory
    );
    block();
    visit_refresh_worker(&fixture);
    fs::rename(&saved, &pointer).unwrap();
    let pending = read(&service, &changing);
    let retry = pending.refresh_progress.unwrap();
    assert_eq!(retry.phase, api::RefreshPhase::Retry);
    assert_eq!(retry.inspection_retries, 1);
    assert_eq!(retry.inventories_processed, 0);
    assert_eq!(all_branches(&service, &project), after);
    for name in ["drift-1", "drift-2"] {
        git(&root, &["branch", name]);
        visit_refresh_worker(&fixture);
        if name == "drift-1" {
            let comparison = read(&service, &changing).refresh_progress.unwrap();
            assert_eq!(comparison.phase, api::RefreshPhase::Inventory);
            assert_eq!(comparison.inventories_processed, 0);
            assert_eq!(comparison.inspection_retries, 1);
        }
    }
    let partial = read(&service, &changing);
    assert_eq!(partial.state, "partial", "{partial:?}");
    assert!(partial.error.unwrap().contains("changed repeatedly"));
    assert_eq!(partial.refresh_progress.unwrap().inspection_retries, 1);
    assert_eq!(all_branches(&service, &project), after);
}

#[test]
fn status_timeout_recovers_on_a_new_worker_without_a_second_request() {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, path::PathBuf};
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    let source_path = root.join("alpha");
    initialize(&source_path);
    seed(&fixture, "alpha", &source_path, "alpha-main");
    let linked = root.join("00-linked");
    git(
        &source_path,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "slow",
            linked.to_str().unwrap(),
        ],
    );
    let project = configure(
        &service,
        &fixture,
        "Timeout",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    drain(&service, &project, "prior");
    let index = PathBuf::from(git(&linked, &["rev-parse", "--absolute-git-dir"])).join("index");
    let backup = index.with_file_name("original-index");
    let job = start(&service, &project, "slow");
    visit_refresh_worker(&fixture);
    // Block the real git status index read. No timer or mocked command
    // controls the result. Only the worker's own native deadline releases it.
    fs::rename(&index, &backup).unwrap();
    let raw = CString::new(index.as_os_str().as_bytes()).unwrap();
    // SAFETY: raw is a live NUL-terminated path in this test's linked Git directory.
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    let began = Instant::now();
    visit_refresh_worker(&fixture);
    fs::rename(&backup, &index).unwrap();
    let deferred = read(&service, &job);
    let awaiting = deferred.refresh_progress.as_ref().unwrap();
    assert_eq!(awaiting.phase, api::RefreshPhase::Retry);
    assert_eq!(awaiting.inspection_retries, 1);
    assert_eq!(awaiting.checkouts_processed, 0);
    assert!(!awaiting.incomplete && deferred.error.is_none());
    let state = service.status(reference(&project), &caller()).unwrap();
    let observed = state
        .checkouts
        .iter()
        .find(|r| r.branch_name.as_deref() == Some("slow"))
        .unwrap();
    assert!(observed.dirty.is_none() && !observed.can_remove);
    eprintln!(
        "first Git timeout elapsed_ms={}",
        began.elapsed().as_millis()
    );
    for _ in 0..5 {
        visit_refresh_worker(&fixture);
        if read(&service, &job).finished_at.is_some() {
            break;
        }
    }
    let complete = read(&service, &job);
    assert_eq!(
        complete.state, "succeeded",
        "a transient timeout should recover in the admitted job"
    );
    assert_eq!(complete.started_at, deferred.started_at);
    let progress = complete.refresh_progress.as_ref().unwrap();
    assert_eq!(progress.inspection_retries, 1);
    assert_eq!(progress.checkouts_processed, 2);
    assert!(!progress.incomplete);
    assert_eq!(complete.queued_at, job.queued_at);
    assert!(complete.error.is_none());
    assert_eq!(start(&service, &project, "slow"), complete);
    let recovered = service
        .checkout(
            api::CheckoutItem {
                project_id: project,
                worktree_id: observed.worktree_id.clone(),
            },
            &caller(),
        )
        .unwrap();
    assert_eq!(recovered.dirty, Some(false));
    // A persistently unavailable index must not monopolize the worker.
    let stuck = start(&service, &job.project_id, "unreadable");
    visit_refresh_worker(&fixture);
    fs::rename(&index, &backup).unwrap();
    // SAFETY: this is the same unique path restored immediately above.
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    visit_refresh_worker(&fixture);
    let began = Instant::now();
    visit_refresh_worker(&fixture);
    eprintln!(
        "single retry timeout elapsed_ms={}",
        began.elapsed().as_millis()
    );
    fs::rename(&backup, &index).unwrap();
    let held = read(&service, &stuck);
    assert!(held.error.is_none());
    assert!(held.refresh_progress.as_ref().unwrap().incomplete);
    let partial = drain_refresh(&service, &job.project_id, "unreadable");
    assert_eq!(partial.state, "partial");
    assert_eq!(partial.refresh_progress.unwrap().inspection_retries, 1);
    assert!(partial.error.unwrap().contains("new request key"));
}

#[test]
fn advancing_checkout_after_inventory_cannot_be_reported_clean_at_its_old_head() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    let repo = root.join("alpha");
    initialize(&repo);
    seed(&fixture, "alpha", &repo, "alpha-main");
    let linked = root.join("linked");
    let switched = root.join("switched");
    for (name, path) in [("before", &linked), ("same-commit", &switched)] {
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
    }
    let project = configure(
        &service,
        &fixture,
        "Late",
        vec![source("alpha", &["alpha"])],
    )
    .project
    .project_id;
    let job = start(&service, &project, "before");
    visit_refresh_worker(&fixture);
    let prior = git(&linked, &["rev-parse", "HEAD"]);
    git(
        &linked,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "advance during inspection",
        ],
    );
    git(&switched, &["switch", "-q", "-c", "another"]);
    let failed = drain_refresh(&service, &project, "before");
    assert_eq!(job.job_id, failed.job_id);
    assert_eq!(
        failed.state, "partial",
        "a changed checkout must not inherit the previous head's clean status"
    );
    let status = service.status(reference(&project), &caller()).unwrap();
    for branch in ["before", "same-commit"] {
        let row = status
            .checkouts
            .iter()
            .find(|r| r.branch_name.as_deref() == Some(branch))
            .unwrap();
        assert_eq!(row.head.as_ref(), Some(&prior));
        assert!(row.dirty.is_none() && !row.can_remove);
    }
    drain(&service, &project, "verified");
    let verified = service.status(reference(&project), &caller()).unwrap();
    let current = git(&linked, &["rev-parse", "HEAD"]);
    assert!(
        verified
            .checkouts
            .iter()
            .any(|r| r.head.as_ref() == Some(&current) && r.dirty == Some(false))
    );
    assert!(
        verified
            .checkouts
            .iter()
            .any(|r| r.branch_name.as_deref() == Some("another") && r.dirty == Some(false))
    );
}

#[test]
fn legacy_status_cursor_resumes_its_saved_path_after_publishing_later_sources() {
    let fixture = Fixture::new();
    let service = ProjectService::new(
        fixture.database.clone(),
        Registry::new(fixture.database.clone()),
    );
    let root = fixture._temporary.path();
    for name in ["alpha", "bravo"] {
        let path = root.join(name);
        initialize(&path);
        seed(&fixture, name, &path, &format!("{name}-main"));
    }
    let project = configure(
        &service,
        &fixture,
        "Old",
        vec![source("alpha", &["alpha"]), source("bravo", &["bravo"])],
    )
    .project
    .project_id;
    let job = start(&service, &project, "old");
    visit_refresh_worker(&fixture);
    let active = read(&service, &job);
    let failure = "alpha checkout alpha-main inspection failed. Check owner access, then retry project.refresh with a new request key";
    fixture.database.transaction(|c|{
        c.execute("UPDATE project_jobs SET error=$2,cursor=((cursor::jsonb-'progress'-'failed_inventories'-'retry_checkout') ||
            jsonb_build_object('physical',0,'stage','status','after',$3::text,'had_error',true,
                               'failed_sources',jsonb_build_array('alpha'),'first_failure',$2::text,
                               'failure_details',jsonb_build_object('alpha','inspection failed')))::text
            WHERE job_id=$1",params![job.job_id,failure,root.join("alpha").to_string_lossy()])?;
        Ok(())
    }).unwrap();
    let legacy = read(&service, &job);
    assert!(legacy.error.is_none() && legacy.refresh_progress.is_none());
    assert_eq!(start(&service, &project, "old"), legacy);
    let alias = start(&service, &project, "resumed");
    assert!(alias.error.is_none());
    visit_refresh_worker(&fixture);
    let progress = read(&service, &job).refresh_progress.unwrap();
    assert_eq!(progress.inventories_processed, 2);
    assert_eq!(progress.checkouts_processed, 0);
    assert!(progress.incomplete);
    let status = service.status(reference(&project), &caller()).unwrap();
    assert!(status.branches.iter().any(|r| r.repository_id == "bravo"));
    let done = drain_refresh(&service, &project, "resumed");
    assert_eq!(done.job_id, job.job_id);
    assert_eq!(done.state, "partial");
    assert_eq!(done.started_at, active.started_at);
    assert_eq!(done.error.as_deref(), Some(failure));
    assert_eq!(
        done.refresh_progress.unwrap().checkouts_processed,
        1,
        "do not replay a previously checked path"
    );
}
