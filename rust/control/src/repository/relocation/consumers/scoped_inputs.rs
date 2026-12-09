//! Keep proven test-only references separate from application ownership.
//! Complete configuration bytes and declared input identities remain pinned.
use super::*;
use std::os::unix::fs::MetadataExt;

// The same receipt pins a proven unrelated missing argument with no test roots.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct TestReference {
    pub deployment_id: String,
    pub roots: Vec<PathBuf>,
    pub fingerprint: String,
}

pub(super) struct ConfigurationInputs {
    pub application_bound: bool,
    pub pinned_missing_argument: bool,
    pub test_roots: Vec<PathBuf>,
    pub fingerprint: String,
}

pub(super) fn application_bound(
    view: &crate::repository_config::DeploymentInputView,
    root: &Path,
    old: &Path,
    relocated: Option<&Path>,
) -> bool {
    inputs::scoped_reference(
        &serde_json::to_vec(&view.application).expect("configuration is serializable"),
        root,
        old,
        relocated,
    )
    .is_some()
        || view.specification.components.iter().any(|component| {
            inputs::scoped_reference(
                &serde_json::to_vec(component).expect("component is serializable"),
                &root.join(&component.cwd),
                old,
                relocated,
            )
            .is_some()
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configuration_inputs(
    source: &Path,
    generations: &[(u32, PathBuf)],
    required_generations: &[u32],
    specification: &serde_json::Value,
    deployment_id: &str,
    name: &str,
    source_kind: &str,
    old: &Path,
    destination: Option<&Path>,
    relocated: Option<&Path>,
    pin_test_aliases: bool,
    allow_stopped_rebind: bool,
) -> Result<ConfigurationInputs, DatabaseError> {
    let physical_target = relocated.filter(|_| pin_test_aliases);
    let bound = |bytes: &[u8], root: &Path| {
        inputs::scoped_reference(bytes, root, old, physical_target).is_some()
    };
    let mut application_bound = false;
    let mut missing_proofs = Vec::new();
    let mut test_roots = Vec::new();
    let mut snapshots = Vec::new();
    let missing_generation = required_generations
        .iter()
        .any(|required| !generations.iter().any(|(number, _)| number == required));
    let mut missing_source_config = false;
    let mut missing_generation_configs = Vec::new();
    let mut missing_component_input = false;
    for root in inputs::locations(source, generations) {
        let physical = relocated_path(&root, old, relocated);
        let configuration = inputs::read_evidence(&physical.join(".devcoordinator.toml"))?;
        let required = root == source
            || generations
                .iter()
                .any(|(number, path)| path == &root && required_generations.contains(number));
        let Some(configuration) = configuration else {
            missing_source_config |= root == source;
            missing_generation_configs.extend(generations.iter().filter_map(|(number, path)| {
                (path == &root && required_generations.contains(number)).then_some(*number)
            }));
            // Missing TOML cannot hide the recorded Compose/env dependencies.
            // Only a proven parsed test table can narrow the original scan.
            for relative in inputs::files(specification)? {
                if relative != Path::new(".devcoordinator.toml")
                    && let Some(bytes) =
                        inputs::read(&relocated_path(&root.join(relative), old, relocated))?
                    && bound(&bytes, &root)
                {
                    application_bound = true;
                }
            }
            continue;
        };
        let raw_reference =
            inputs::scoped_reference(&configuration.bytes, &root, old, physical_target);
        let raw_bound = raw_reference.is_some();
        let view =
            crate::repository_config::deployment_input_view(&physical, &configuration.bytes, name);
        let mut referenced = inputs::files(specification)?;
        let mut root_test_bound = false;
        match view {
            Ok(view) => {
                if !view
                    .specification
                    .sources
                    .iter()
                    .any(|source| source == source_kind)
                {
                    if raw_bound {
                        return Err(blocked(
                            "deployment input ownership is ambiguous in retained configuration",
                        )
                        .into());
                    }
                } else {
                    referenced.extend(inputs::files(&view.specification.canonical(source_kind))?);
                    application_bound |=
                        self::application_bound(&view, &root, old, physical_target);
                    if raw_bound && !application_bound {
                        if let Some(tests) = &view.tests {
                            let tests =
                                serde_json::to_vec(tests).expect("configuration is serializable");
                            root_test_bound = bound(&tests, &root);
                            if root_test_bound
                                && pin_test_aliases
                                && let Some(alias) = inputs::test_alias_fingerprint(
                                    &tests,
                                    &root,
                                    old,
                                    physical_target.unwrap_or(old),
                                )?
                            {
                                snapshots.push(serde_json::json!([
                                    "resolved_test_aliases",
                                    root,
                                    alias
                                ]));
                            }
                        }
                        // An unclassified token (including an opaque declaration)
                        // keeps the original conservative application guard.
                        if !root_test_bound {
                            application_bound = true;
                        }
                    }
                }
            }
            Err(_) => {
                if let Some(reference) = raw_reference
                    && !allow_stopped_rebind
                {
                    if let inputs::Reference::Unresolved(_) = reference
                        && let Some(destination) = destination
                        && let Some(proof) = inputs::missing_argument_proof(
                            &configuration.bytes,
                            &root,
                            old,
                            destination,
                        )
                    {
                        missing_proofs.push(proof);
                    } else {
                        let location = if root == source {
                            "registered source"
                        } else {
                            "retained generation"
                        };
                        return Err(blocked(&format!(
                        "deployment input ownership cannot be established from its declaration for {deployment_id} ({location})"
                    ))
                    .with_detail(format!(
                        "Deployment {deployment_id}, {location}. {}",
                        reference.diagnostic()
                    ))
                    .into());
                    }
                }
            }
        }
        referenced.sort();
        referenced.dedup();
        let directory = crate::storage::fs::open_directory(&physical)
            .map_err(DatabaseError::Domain)?
            .metadata()
            .map_err(|_| {
                DatabaseError::Domain(blocked("deployment input root identity is unavailable"))
            })?;
        snapshots.push(serde_json::json!([
            root,
            directory.dev(),
            directory.ino(),
            directory.mode(),
            directory.uid(),
            directory.gid()
        ]));
        for relative in referenced {
            let logical = root.join(&relative);
            let evidence = if relative == Path::new(".devcoordinator.toml") {
                Some(&configuration)
            } else {
                None
            };
            let extra = if evidence.is_none() {
                inputs::read_evidence(&relocated_path(&logical, old, relocated))?
            } else {
                None
            };
            let Some(evidence) = evidence.or(extra.as_ref()) else {
                missing_component_input |= required || root_test_bound;
                continue;
            };
            if relative != Path::new(".devcoordinator.toml")
                && (bound(&evidence.bytes, &root)
                    || bound(&evidence.bytes, logical.parent().unwrap()))
            {
                application_bound = true;
            }
            snapshots.push(serde_json::json!([
                logical,
                evidence.identity,
                digest(&serde_json::json!(evidence.bytes))
            ]));
        }
        if root_test_bound {
            test_roots.push(root);
        }
    }
    if !test_roots.is_empty()
        && (missing_generation
            || missing_source_config
            || !missing_generation_configs.is_empty()
            || missing_component_input)
        && !allow_stopped_rebind
    {
        return Err(blocked(
            "test-only reference has missing applied or rollback deployment inputs",
        ).with_detail(format!("Deployment {deployment_id}. Missing generation record: {missing_generation}, registered declaration: {missing_source_config}, generation declarations: {missing_generation_configs:?}, component input: {missing_component_input}."))
        .into());
    }
    if !test_roots.is_empty() {
        if specification
            .get("name")
            .and_then(serde_json::Value::as_str)
            != Some(name)
            || specification
                .get("source")
                .and_then(serde_json::Value::as_str)
                != Some(source_kind)
        {
            return Err(
                blocked("test-only reference has an ambiguous saved deployment identity").into(),
            );
        }
        let raw_components = specification.get("components").ok_or_else(|| {
            DatabaseError::Domain(blocked(
                "test-only reference has no saved component inventory",
            ))
        })?;
        let components = crate::repository_config::decode_saved_components(raw_components)
            .map_err(|_| {
                DatabaseError::Domain(blocked(
                    "test-only reference has an unknown saved component schema",
                ))
            })?;
        let mut names = std::collections::BTreeSet::new();
        for (index, component) in components.iter().enumerate() {
            let known = serde_json::to_value(component).expect("component is serializable");
            let raw = &specification["components"][index];
            if component.order != index
                || !names.insert(&component.name)
                || (raw.get("compose_file").is_none()
                    && raw.as_object().is_none_or(|raw| {
                        raw.keys()
                            .any(|key| key != "allow_new_privileges" && known.get(key).is_none())
                    }))
            {
                return Err(blocked(
                    "test-only reference has ambiguous saved component input ownership",
                )
                .into());
            }
        }
    }
    let pinned_missing_argument = !missing_proofs.is_empty();
    if pinned_missing_argument {
        snapshots.push(serde_json::json!(["absent_argument", missing_proofs]));
    }
    Ok(ConfigurationInputs {
        application_bound,
        pinned_missing_argument,
        test_roots,
        fingerprint: digest(&serde_json::json!({"version":1,"inputs":snapshots})),
    })
}

/// The existing latest-start-wins lifecycle publishes current before launch.
/// Refuse running, malformed, unfinalized or leased input readers, including a
/// terminal summary whose supervisor still owns the private run lease.
pub(super) fn quiet_test_input(root: &Path) -> Result<(), DatabaseError> {
    let fail = || {
        DatabaseError::Domain(blocked(
            "a test still uses the referenced configuration or its state is unknown",
        ))
    };
    let store = crate::test_state::TestRunStore;
    if store.open_current(root).map_err(|_| fail())?.is_none() {
        return Ok(());
    }
    let summary = store
        .read_current_summary(root)
        .map_err(|_| fail())?
        .ok_or_else(fail)?;
    if summary.status == devcoordinator2_api::results::TestStatus::Running
        || summary.finished_at.is_none()
    {
        return Err(fail());
    }
    let path = root
        .join(".devcoordinator/test/logs/runs")
        .join(&summary.run_id);
    let run = match crate::storage::fs::open_directory(&path) {
        Ok(run) => run,
        Err(error)
            if error.code == devcoordinator2_api::ErrorCode::StorageBlocked
                && error.message == "directory_identity_unavailable" =>
        {
            if crate::storage::fs::absent(&path.join("finalization.pending")).map_err(|_| fail())? {
                return Ok(());
            }
            return Err(fail());
        }
        Err(_) => return Err(fail()),
    };
    let finalization_pending = match rustix::fs::statat(
        &run,
        "finalization.pending",
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    ) {
        Err(rustix::io::Errno::NOENT) => false,
        Ok(_) => true,
        Err(_) => return Err(fail()),
    };
    let lease = match rustix::fs::openat(
        &run,
        "active.lock",
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    {
        Ok(lease) => lease,
        Err(rustix::io::Errno::NOENT) if !finalization_pending => return Ok(()),
        Err(_) => return Err(fail()),
    };
    let metadata = lease.metadata().map_err(|_| fail())?;
    if !metadata.is_file()
        || metadata.len() != 0
        || metadata.nlink() != 1
        || metadata.uid() != summary.execution_uid.unwrap_or(summary.caller_uid)
    {
        return Err(fail());
    }
    rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| fail())?;
    // A terminal run can publish its summary before the private log cleanup
    // completes. Once the run lease is demonstrably free, finish that cleanup
    // through the TestRunStore before admitting a source move. The run data
    // remains intact and a held lease still refuses the move above.
    if finalization_pending {
        crate::test_state::TestRunStore
            .finish_log_finalization(root, &summary.run_id)
            .map_err(|_| fail())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_state::{TestRunStore, initial_summary, terminal_status};
    use devcoordinator2_api::results::TestStatus;
    use devcoordinator2_executor_protocol::{ProofKind, ValidationTier};
    use tempfile::tempdir;

    #[test]
    fn retained_test_alias_preserves_the_original_target_after_exchange() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let deployment = base.join("deployment");
        let old = base.join("old");
        let new = base.join("new");
        let installed = base.join("installed-skill");
        std::fs::create_dir(&deployment).unwrap();
        std::fs::create_dir(&old).unwrap();
        for name in ["skill", "different-skill"] {
            std::fs::create_dir(old.join(name)).unwrap();
        }
        std::os::unix::fs::symlink(old.join("skill"), &installed).unwrap();
        let contents = format!(
            "schema=2\n[test.qa]\n[[test.qa.check]]\nname='probe'\ntier='development'\ncommand=['/usr/bin/true','{}']\n[deployment.site]\nsource='worktree'\ncomponents=['web']\n[deployment.site.component.web]\ntype='process'\ncommand=['/usr/bin/true']\n",
            installed.display()
        );
        std::fs::write(deployment.join(".devcoordinator.toml"), &contents).unwrap();
        let view = crate::repository_config::deployment_input_view(
            &deployment,
            contents.as_bytes(),
            "site",
        )
        .unwrap();
        let spec = view.specification.canonical("worktree");
        let observe = |relocated: Option<&Path>, pinned| {
            configuration_inputs(
                &deployment,
                &[],
                &[],
                &spec,
                "d-fixture",
                "site",
                "worktree",
                &old,
                Some(&new),
                relocated,
                pinned,
                false,
            )
            .unwrap()
        };
        let before = observe(None, true);
        assert_eq!(
            before.test_roots.as_slice(),
            std::slice::from_ref(&deployment)
        );
        assert!(!before.application_bound);
        std::fs::rename(&old, &new).unwrap();
        std::os::unix::fs::symlink(&new, &old).unwrap();
        let after = observe(Some(&new), true);
        assert_eq!(before.test_roots, after.test_roots);
        assert_eq!(before.fingerprint, after.fingerprint);
        assert!(!after.application_bound);
        assert!(
            observe(Some(&new), false).test_roots.is_empty(),
            "old receipt interpretation remains available"
        );
        std::fs::remove_file(&installed).unwrap();
        std::os::unix::fs::symlink(old.join("different-skill"), &installed).unwrap();
        let changed = observe(Some(&new), true);
        assert_eq!(before.test_roots, changed.test_roots);
        assert_ne!(
            before.fingerprint, changed.fingerprint,
            "an alias redirected within the same checkout changes the proof"
        );
        std::fs::write(
            deployment.join(".devcoordinator.toml"),
            contents.replace(
                "command=['/usr/bin/true']",
                &format!("command=['/usr/bin/true','{}']", installed.display()),
            ),
        )
        .unwrap();
        assert!(
            observe(Some(&new), true).application_bound,
            "a running component reading the alias retains its application protection"
        );
    }

    #[test]
    fn unrelated_malformed_declaration_distinguishes_impossible_arguments_from_references() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let source = base.join("foreign");
        let moving = base.join("moving");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&moving).unwrap();
        std::fs::write(source.join("README.md"), b"ordinary file").unwrap();
        std::fs::create_dir(source.join("data")).unwrap();
        std::os::unix::fs::symlink(&moving, source.join("alias")).unwrap();
        std::os::unix::fs::symlink("missing", source.join("dangling")).unwrap();
        let check = |argument: &str| {
            let config = format!("schema=999\nargument={argument:?}\n");
            std::fs::write(source.join(".devcoordinator.toml"), config).unwrap();
            configuration_inputs(
                &source,
                &[],
                &[],
                &serde_json::json!({}),
                "diagnostic-fixture",
                "service",
                "worktree",
                &moving,
                None,
                None,
                false,
                false,
            )
        };
        assert!(check("README.md/argument").is_ok());
        let long = "A".repeat(900);
        assert!(check(&format!("data/{long}")).is_ok());
        assert!(check(&format!("alias/{long}")).is_err());
        for (argument, cause) in [
            ("alias", "resolves into the moving checkout"),
            ("dangling", "unresolved ancestor or symbolic link"),
            (moving.to_str().unwrap(), "contains the moving path"),
        ] {
            let Err(DatabaseError::Domain(error)) = check(argument) else {
                panic!("expected an ownership refusal");
            };
            assert!(
                error
                    .detail
                    .contains("diagnostic-fixture, registered source")
            );
            assert!(error.detail.contains(cause), "{}", error.detail);
            assert!(!error.detail.contains(source.to_str().unwrap()));
            assert!(!error.detail.contains(moving.to_str().unwrap()));
        }
    }

    fn terminal_run(root: &Path, run_id: &str) -> PathBuf {
        let store = TestRunStore;
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        let prepared = store.prepare(root, run_id, uid, gid).unwrap();
        let mut summary = initial_summary(
            run_id,
            "all",
            "2026-11-30T00:00:00Z",
            uid,
            "codex",
            ProofKind::Complete,
            Vec::new(),
            None,
            ValidationTier::Development,
        );
        terminal_status(
            &mut summary,
            TestStatus::Passed,
            "2026-11-30T00:00:01Z".into(),
            1.0,
            Some(0),
            None,
        );
        store
            .write_summary(&prepared.current, &summary, uid, gid)
            .unwrap();
        prepared.log_path
    }

    #[test]
    fn quiet_test_input_finishes_stale_terminal_finalization_after_free_lease() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let log_path = terminal_run(&root, "t20261130T000000Z-stale");
        let pending = log_path.join("finalization.pending");
        let retained_log = log_path.join("executor/stdout.log");
        std::fs::write(&retained_log, b"retained evidence\n").unwrap();
        assert!(pending.exists());

        quiet_test_input(&root).unwrap();

        assert!(!pending.exists());
        assert_eq!(std::fs::read(retained_log).unwrap(), b"retained evidence\n");
    }

    #[test]
    fn quiet_test_input_keeps_pending_marker_when_terminal_lease_is_held() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let log_path = terminal_run(&root, "t20261130T000000Z-held");
        let pending = log_path.join("finalization.pending");
        let lease = std::fs::File::open(log_path.join("active.lock")).unwrap();
        rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();

        assert!(quiet_test_input(&root).is_err());
        assert!(pending.exists());
    }

    #[test]
    fn quiet_test_input_accepts_terminal_run_without_lease_or_pending_marker() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let log_path = terminal_run(&root, "t20261130T000000Z-no-lease");
        std::fs::remove_file(log_path.join("finalization.pending")).unwrap();
        std::fs::remove_file(log_path.join("active.lock")).unwrap();

        quiet_test_input(&root).unwrap();
    }

    #[test]
    fn quiet_test_input_accepts_terminal_summary_without_log_run_directory() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let log_path = terminal_run(&root, "t20261130T000000Z-no-log-run");
        std::fs::remove_dir_all(log_path).unwrap();

        quiet_test_input(&root).unwrap();
    }

    #[test]
    fn quiet_test_input_rejects_running_summary_even_with_free_lease() {
        let temporary = tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let store = TestRunStore;
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        let prepared = store
            .prepare(&root, "t20261130T000000Z-running", uid, gid)
            .unwrap();
        let summary = initial_summary(
            "t20261130T000000Z-running",
            "all",
            "2026-11-30T00:00:00Z",
            uid,
            "codex",
            ProofKind::Complete,
            Vec::new(),
            None,
            ValidationTier::Development,
        );
        store
            .write_summary(&prepared.current, &summary, uid, gid)
            .unwrap();

        assert!(quiet_test_input(&root).is_err());
        assert!(prepared.log_path.join("finalization.pending").exists());
    }
}
