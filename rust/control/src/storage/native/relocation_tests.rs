//! Physical copy/adoption persistence is covered by relocation/tests/copied.
//! This isolated discovery boundary covers root changes and false ID reuse;
//! extending the unrelated host-wide evidence-retention journey would not
//! express this directory-candidate contract more directly.
use super::*;
use crate::automation_test_support::Fixture;
use crate::database::params;

#[test]
fn committed_directory_relocation_survives_scan_root_changes_without_reusing_replacements() {
    let fixture = Fixture::new();
    let temporary = fixture._temporary.path();
    let backend = HostBackend::new(fixture.config.clone(), fixture.database.clone());
    let directory = temporary.join("copied");
    std::fs::create_dir(&directory).unwrap();
    let (device, inode) = fs::identity(&directory).unwrap();
    let retained = Locator::Directory {
        path: directory.clone(),
        device,
        inode,
        root: directory.clone(),
        git_root: Some(directory.clone()),
    };
    let discovered = Locator::Directory {
        path: directory.clone(),
        device,
        inode,
        root: temporary.to_owned(),
        git_root: None,
    };
    let candidate = |locator| {
        backend.candidate(
            api::Kind::BuildOutput,
            api::Effect::Rebuildable,
            "copied".into(),
            locator,
            &Context::default(),
        )
    };
    let template = candidate(discovered.clone()).unwrap();
    let persist = |id: &str, locator: Locator, committed: bool, removed_at_ms: Option<u64>| {
        let mut record = template.clone();
        record.artifact.artifact_id = id.into();
        record.artifact.removed_at_ms = removed_at_ms;
        record.locator = locator;
        fixture.database.transaction(|connection| {
            connection.execute(
                "INSERT INTO storage_artifacts(artifact_id,kind,revision,removed_at_ms,record_json,updated_at_ms)
                 VALUES($1,'build_output',1,$2,$3,1)",
                params![id, removed_at_ms, json(&record).unwrap()],
            )?;
            if committed {
                connection.execute(
                    "INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json)
                     VALUES($1,'source_paths_relocated','fixture',1,'{}')",
                    [id],
                )?;
            }
            Ok(())
        }).unwrap();
    };
    persist("sa-uncommitted", discovered.clone(), false, None);
    persist("sa-retired", discovered.clone(), true, Some(1));
    assert_eq!(
        candidate(discovered.clone()).unwrap().artifact.artifact_id,
        template.artifact.artifact_id
    );
    persist("sa-preserved", retained.clone(), true, None);
    let original = candidate(discovered.clone()).unwrap();
    assert_eq!(original.artifact.artifact_id, "sa-preserved");
    assert_eq!(original.artifact.accounting_id, hash(b"sa-preserved"));
    let relocation_event = |id: &str, actor: &str| {
        fixture
            .database
            .transaction(|connection| {
                connection.execute(
                    "INSERT INTO storage_changes(artifact_id,kind,actor,created_at_ms,change_json)
                 VALUES('sa-preserved','source_paths_relocated',$1,1,$2)",
                    params![actor, serde_json::json!({"relocation_id":id}).to_string()],
                )?;
                Ok(())
            })
            .unwrap();
    };
    let mut stamp = original.clone();
    stamp.fingerprint =
        crate::storage::lifecycle::relocation_fingerprint(&stamp.locator, "move-a").unwrap();
    assert!(!backend.relocation_stamp_matches(&stamp).unwrap());
    relocation_event("move-a", "relocation:move-a");
    assert!(backend.relocation_stamp_matches(&stamp).unwrap());
    let mut other_locator = stamp.clone();
    other_locator.locator = retained.clone();
    assert!(!backend.relocation_stamp_matches(&other_locator).unwrap());
    relocation_event("move-b", "relocation:move-b");
    assert!(!backend.relocation_stamp_matches(&stamp).unwrap());
    stamp.fingerprint =
        crate::storage::lifecycle::relocation_fingerprint(&stamp.locator, "move-b").unwrap();
    assert!(backend.relocation_stamp_matches(&stamp).unwrap());
    relocation_event("move-b", "other");
    assert!(!backend.relocation_stamp_matches(&stamp).unwrap());

    persist(
        "sa-other",
        Locator::Directory {
            path: directory.clone(),
            device,
            inode,
            root: directory.clone(),
            git_root: None,
        },
        true,
        None,
    );
    assert_eq!(
        candidate(discovered).unwrap_err().message,
        "relocated_storage_identity_ambiguous"
    );
    assert_eq!(
        candidate(retained).unwrap().artifact.artifact_id,
        "sa-preserved"
    );
    let displaced = temporary.join("original");
    std::fs::rename(&directory, &displaced).unwrap();
    assert_ne!(
        candidate(Locator::Directory {
            path: displaced,
            device,
            inode,
            root: temporary.to_owned(),
            git_root: None,
        })
        .unwrap()
        .artifact
        .artifact_id,
        "sa-preserved"
    );
    std::fs::create_dir(&directory).unwrap();
    let (new_device, new_inode) = fs::identity(&directory).unwrap();
    let replacement = Locator::Directory {
        path: directory.clone(),
        device: new_device,
        inode: new_inode,
        root: temporary.to_owned(),
        git_root: None,
    };
    assert_ne!(
        candidate(replacement).unwrap().artifact.artifact_id,
        "sa-preserved"
    );

    let evidence = Locator::Evidence {
        worktree: directory,
        run_id: "moved-run".into(),
        leaf: "run".into(),
    };
    persist("sa-moved-run", evidence.clone(), true, None);
    assert_eq!(
        candidate(evidence).unwrap().artifact.artifact_id,
        "sa-moved-run"
    );
    assert_ne!(
        candidate(Locator::Evidence {
            worktree: temporary.to_owned(),
            run_id: "moved-run".into(),
            leaf: "run".into(),
        })
        .unwrap()
        .artifact
        .artifact_id,
        "sa-moved-run"
    );
}
