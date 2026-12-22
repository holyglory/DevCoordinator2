//! Actual native sibling roots and real StorageService lock claims. The current
//! public relocation and storage admission boundaries must agree on overlap.
use super::*;
use crate::{access::Caller, project::ProjectService, repository::Registry};
use devcoordinator2_api::{ClientKind, project, project::relocation};
use std::{os::unix::fs::MetadataExt, path::Path, process::Command};

pub(super) fn principal() -> Caller {
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")
        .unwrap()
        .parse()
        .unwrap();
    let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(uid, 0);
    Caller {
        via_edge: false,
        pid: std::process::id(),
        uid,
        gid,
        client_kind: ClientKind::Codex,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    }
}

pub(super) fn git(path: &Path, args: &[&str], caller: &Caller) {
    let output = Command::new("/usr/bin/setpriv")
        .args([
            format!("--reuid={}", caller.uid),
            format!("--regid={}", caller.gid),
        ])
        .args([
            "--init-groups",
            "--reset-env",
            "--",
            "/usr/bin/git",
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=Lock scope fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-C",
        ])
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "isolated native Git setup failed");
}

fn key(path: &Path) -> String {
    let m = std::fs::metadata(path).unwrap();
    format!("fs:{}:{}", m.dev(), m.ino())
}

fn directory_record(path: &Path, root: &Path, id: &str, owner: Option<&str>) -> Record {
    let mut r = super::record(id, 1_000_000);
    r.artifact.repository_id = owner.map(str::to_owned);
    let m = std::fs::metadata(path).unwrap();
    r.locator = Locator::Directory {
        path: path.to_owned(),
        root: root.to_owned(),
        git_root: None,
        device: m.dev(),
        inode: m.ino(),
    };
    r.resource_key = key(path);
    r.ancestor_keys = path.ancestors().skip(1).map(key).collect();
    r
}

#[test]
#[ignore = "root native Git/PostgreSQL, real configured independent siblings and StorageService claims"]
fn native_shared_ancestor_claims_agree_with_storage_admission_and_preserve_real_overlaps() {
    let mut failures = Vec::new();
    for (case, expected) in [
        ("sibling", false),
        ("shared-parent-catalog", false),
        ("shared-parent-owner", false),
        ("exact", true),
        ("ancestor", true),
        ("descendant", true),
        ("descendant-record-missing", true),
        ("exact-records-missing", true),
        ("ancestor-records-missing", true),
        ("descendant-records-missing", true),
        ("hardlink-alias", true),
    ] {
        let f = Fixture::new();
        let caller = principal();
        std::os::unix::fs::chown(f._temporary.path(), Some(caller.uid), Some(caller.gid)).unwrap();
        let home = f._temporary.path().join("home");
        let left = home.join("project-a");
        let right = home.join("project-b");
        let old = left.join("source");
        let new = left.join("moved");
        let source_b = right.join("source");
        let cache = right.join("cache");
        for p in [&home, &left, &right, &old, &source_b, &cache] {
            std::fs::create_dir(p).unwrap();
            std::os::unix::fs::chown(p, Some(caller.uid), Some(caller.gid)).unwrap();
        }
        for p in [&old, &source_b] {
            git(p, &["init", "-q", "-b", "main"], &caller);
            let tracked = p.join("tracked");
            std::fs::write(&tracked, "native source\n").unwrap();
            std::os::unix::fs::chown(&tracked, Some(caller.uid), Some(caller.gid)).unwrap();
            git(p, &["add", "tracked"], &caller);
            git(p, &["commit", "-qm", "native fixture"], &caller);
        }
        let registry = Registry::new(f.database.clone());
        let a = registry.register(&old, caller.uid, caller.gid).unwrap();
        let b = registry
            .register(&source_b, caller.uid, caller.gid)
            .unwrap();
        let projects = ProjectService::new(f.database.clone(), registry.clone());
        let mut project_a = String::new();
        for (name, root, r) in [("Project A", &left, &a), ("Project B", &right, &b)] {
            let value = projects
                .configure(
                    project::Configure {
                        project_id: None,
                        expected_revision: 0,
                        name: name.into(),
                        slug: name.to_ascii_lowercase().replace(' ', "-"),
                        roots: vec![project::RootInput {
                            kind: "source".into(),
                            label: name.into(),
                            path: root.to_string_lossy().into_owned(),
                        }],
                        bare_worktrees: vec![],
                        repositories: vec![project::RepositoryInput {
                            repository_id: r.repository_id.clone(),
                            name: name.into(),
                            github_url: None,
                            default_branch: Some("main".into()),
                            physical_repository_ids: vec![r.repository_id.clone()],
                        }],
                    },
                    &caller,
                )
                .unwrap();
            if name == "Project A" {
                project_a = value.project.project_id;
            }
        }
        let service = super::service(&f);
        for (id, p) in [("home", &home), ("left", &left), ("right", &right)] {
            service
                .set_root(
                    api::RootSet {
                        root_id: Some(id.into()),
                        repository_id: None,
                        expected_revision: 0,
                        label: id.into(),
                        path: p.to_string_lossy().into_owned(),
                        kind: api::Kind::Unknown,
                    },
                    &caller,
                )
                .unwrap();
        }
        let source = directory_record(&old, &left, "source-a", Some(&a.repository_id));
        let parent = directory_record(&left, &home, "left-parent", None);
        let shared = directory_record(
            &home,
            &home,
            "shared-home",
            (case == "shared-parent-owner").then_some(a.repository_id.as_str()),
        );
        let mut selected = directory_record(&cache, &right, "cleanup-b", Some(&b.repository_id));
        if matches!(case, "exact" | "exact-records-missing") {
            selected = source.clone();
        }
        if matches!(case, "ancestor" | "ancestor-records-missing") {
            selected = parent.clone();
        }
        if matches!(
            case,
            "descendant" | "descendant-record-missing" | "descendant-records-missing"
        ) {
            let child = old.join("generated");
            std::fs::create_dir(&child).unwrap();
            selected = directory_record(&child, &old, "cleanup-child", Some(&a.repository_id));
        }
        if case == "hardlink-alias" {
            let file = cache.join("shared-file");
            let alias = old.join("shared-file");
            std::fs::write(&file, "real shared inode\n").unwrap();
            std::fs::hard_link(&file, &alias).unwrap();
            selected = directory_record(&file, &right, "cleanup-file", Some(&b.repository_id));
            selected.private_aliases.push(alias);
        }
        super::save(&service, &source);
        super::save(&service, &parent);
        super::save(&service, &selected);
        if matches!(case, "shared-parent-catalog" | "shared-parent-owner") {
            super::save(&service, &shared);
        }
        f.database.transaction(|c|{c.execute("INSERT INTO storage_jobs(job_id,kind,state,idempotency_key,request_sha256,actor,caller_uid,job_json,request_json,created_at_ms) VALUES('native-cleanup-job','cleanup','running','native-key','fixture','fixture',1000,'{}','{}',0)",[])?;Ok(())}).unwrap();
        let guard = service
            .lock_resources("native-cleanup-job", std::slice::from_ref(&selected))
            .unwrap();
        f.database.read(|c|{let state:(i64,i64)=c.query_row("SELECT count(*) FILTER(WHERE exclusive=1),count(*) FILTER(WHERE exclusive=0) FROM storage_resource_locks WHERE job_id='native-cleanup-job'",[],|r|Ok((r.get(0)?,r.get(1)?)))?;assert_eq!(state.0,1);assert!(state.1>=3,"real selected resources must retain shared native ancestors");Ok(())}).unwrap();
        if case == "descendant-record-missing" {
            f.database
                .transaction(|c| {
                    c.execute(
                        "DELETE FROM storage_artifacts WHERE artifact_id='cleanup-child'",
                        [],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        if matches!(
            case,
            "exact-records-missing" | "ancestor-records-missing" | "descendant-records-missing"
        ) {
            f.database
                .transaction(|c| {
                    c.execute("DELETE FROM storage_artifacts", [])?;
                    Ok(())
                })
                .unwrap();
        }
        let editable = f.database.transaction(|c| {
            crate::storage::locks::ensure_tree_editable(
                c,
                &source.resource_key,
                &source.ancestor_keys,
                None,
            )
        });
        if editable.is_err() != expected {
            failures.push(format!("{case}: ordinary storage overlap changed"));
        }
        let revision = f
            .database
            .read(|c| {
                c.query_row(
                    "SELECT revision FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2",
                    (&project_a, &a.worktree_id),
                    |r| r.get::<_, u64>(0),
                )
                .map_err(DatabaseError::from)
            })
            .unwrap();
        let request = relocation::Prepare {
            project_id: project_a.clone(),
            repository_id: a.repository_id.clone(),
            worktree_id: a.worktree_id.clone(),
            old_path: old.to_string_lossy().into_owned(),
            new_path: new.to_string_lossy().into_owned(),
            expected_checkout_revision: revision,
            idempotency_key: format!("native-lock-{case}"),
            allow_stopped_compose_rebind: false,
            preserve_idle_test_fifos: false,
            linked_private_submodule: None,
            preserve_external_environment_reads: false,
            preserve_stopped_source_environment: false,
            retained_cwd_reader: None,
            additional_cwd_readers: Vec::new(),
            terminal_git_fixtures: None,
            retained_git_input_manifest: None,
            preserve_inactive_finite_compose: false,
            retained_project_directory: None,
            module_member_moves: None,
        };
        let prepared = registry.relocate_prepare(request, &caller);
        if prepared.is_err() != expected {
            failures.push(format!(
                "{case}: relocation refused={} while storage refused={}",
                prepared.is_err(),
                editable.is_err()
            ));
        }
        if expected && let Err(error) = &prepared {
            let diagnostic: serde_json::Value = serde_json::from_str(&error.detail).unwrap();
            assert_eq!(diagnostic["job_id"], "native-cleanup-job");
            assert!(matches!(
                diagnostic["interest"].as_str(),
                Some("exclusive_lock" | "shared_lock")
            ));
            assert_eq!(diagnostic.as_object().unwrap().len(), 3);
            assert!(
                error.detail.len() <= 512
                    && !error.detail.contains(f._temporary.path().to_str().unwrap())
            );
            if case.ends_with("records-missing") {
                assert!(diagnostic["artifact_id"].is_null());
            }
        }
        if let Ok(receipt) = prepared {
            let reference = relocation::Reference {
                relocation_id: receipt.relocation_id,
                expected_fingerprint: receipt.fingerprint,
            };
            if case == "sibling" {
                let before = std::fs::metadata(&old).unwrap();
                std::fs::rename(&old, &new).unwrap();
                registry
                    .relocate_verify(reference.clone(), &caller)
                    .unwrap();
                registry.relocate_commit(reference, &caller).unwrap();
                let after = std::fs::metadata(&new).unwrap();
                assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
                assert!(!old.exists());
                assert!(cache.exists());
            } else {
                registry.relocate_cancel(reference, &caller).unwrap();
            }
        }
        f.database
            .read(|c| {
                let locks: i64 = c.query_row(
                    "SELECT count(*) FROM storage_resource_locks WHERE job_id='native-cleanup-job'",
                    [],
                    |r| r.get(0),
                )?;
                assert!(
                    locks >= 4,
                    "relocation must never clear another owner's claims"
                );
                Ok(())
            })
            .unwrap();
        drop(guard);
    }
    assert!(
        failures.is_empty(),
        "native storage/relocation mismatch: {failures:?}"
    );
}
