//! Physical copy/adoption persistence is covered by relocation/tests/copied.
//! This isolated discovery boundary covers root changes and false ID reuse;
//! extending the unrelated host-wide evidence-retention journey would not
//! express this directory-candidate contract more directly.
use super::*;

#[test]
fn committed_directory_relocation_survives_scan_root_changes_without_reusing_replacements() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("copied");
    std::fs::create_dir(&directory).unwrap();
    let (device, inode) = fs::identity(&directory).unwrap();
    let retained = Locator::Directory {
        path: directory.clone(),
        device,
        inode,
        root: directory.clone(),
        git_root: Some(directory.clone()),
    };
    let mut context = Context::default();
    context.relocated_artifact_ids.insert(
        crate::storage::model::relocated_locator_key(&retained)
            .unwrap()
            .unwrap(),
        "sa-preserved".into(),
    );
    let discovered = Locator::Directory {
        path: directory.clone(),
        device,
        inode,
        root: temporary.path().to_owned(),
        git_root: None,
    };
    let original = candidate(
        api::Kind::BuildOutput,
        api::Effect::Rebuildable,
        "copied".into(),
        discovered.clone(),
        &context,
    )
    .unwrap();
    assert_eq!(original.artifact.artifact_id, "sa-preserved");
    assert_eq!(original.artifact.accounting_id, hash(b"sa-preserved"));
    let key = crate::storage::model::relocated_locator_key(&retained)
        .unwrap()
        .unwrap();
    context.relocated_artifact_ids.remove(&key);
    context.relocated_identity_conflicts.insert(key);
    assert!(
        candidate(
            api::Kind::BuildOutput,
            api::Effect::Rebuildable,
            "ambiguous".into(),
            discovered.clone(),
            &context
        )
        .unwrap_err()
        .message
        .contains("relocated_storage_identity_ambiguous")
    );
    let displaced = temporary.path().join("original");
    std::fs::rename(&directory, &displaced).unwrap();
    std::fs::create_dir(&directory).unwrap();
    let (new_device, new_inode) = fs::identity(&directory).unwrap();
    let replacement = Locator::Directory {
        path: directory.clone(),
        device: new_device,
        inode: new_inode,
        root: temporary.path().to_owned(),
        git_root: None,
    };
    assert_ne!(
        candidate(
            api::Kind::BuildOutput,
            api::Effect::Rebuildable,
            "replacement".into(),
            replacement,
            &context
        )
        .unwrap()
        .artifact
        .artifact_id,
        "sa-preserved"
    );
    let uncommitted = candidate(
        api::Kind::BuildOutput,
        api::Effect::Rebuildable,
        "uncommitted".into(),
        discovered,
        &Context::default(),
    )
    .unwrap();
    assert_ne!(uncommitted.artifact.artifact_id, "sa-preserved");
}
