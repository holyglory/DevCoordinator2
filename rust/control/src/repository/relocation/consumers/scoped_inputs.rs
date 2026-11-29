//! Keep proven test-only references separate from application ownership.
//! Complete configuration bytes and declared input identities remain pinned.
use super::*;
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct TestReference {
    pub deployment_id: String,
    pub roots: Vec<PathBuf>,
    pub fingerprint: String,
}

pub(super) struct ConfigurationInputs {
    pub application_bound: bool,
    pub test_roots: Vec<PathBuf>,
    pub fingerprint: String,
}

pub(super) fn application_bound(
    view: &crate::repository_config::DeploymentInputView,
    root: &Path,
    old: &Path,
) -> bool {
    inputs::scoped_bound(
        &serde_json::to_vec(&view.application).expect("configuration is serializable"),
        root,
        old,
    ) || view.specification.components.iter().any(|component| {
        inputs::scoped_bound(
            &serde_json::to_vec(component).expect("component is serializable"),
            &root.join(&component.cwd),
            old,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configuration_inputs(
    source: &Path,
    generations: &[(u32, PathBuf)],
    required_generations: &[u32],
    specification: &serde_json::Value,
    name: &str,
    source_kind: &str,
    old: &Path,
    relocated: Option<&Path>,
) -> Result<ConfigurationInputs, DatabaseError> {
    let mut application_bound = false;
    let mut test_roots = Vec::new();
    let mut snapshots = Vec::new();
    let mut missing_required = required_generations
        .iter()
        .any(|required| !generations.iter().any(|(number, _)| number == required));
    for root in inputs::locations(source, generations) {
        let physical = relocated_path(&root, old, relocated);
        let configuration = inputs::read_evidence(&physical.join(".devcoordinator.toml"))?;
        let required = root == source
            || generations
                .iter()
                .any(|(number, path)| path == &root && required_generations.contains(number));
        let Some(configuration) = configuration else {
            missing_required |= required;
            // Missing TOML cannot hide the recorded Compose/env dependencies.
            // Only a proven parsed test table can narrow the original scan.
            for relative in inputs::files(specification)? {
                if relative != Path::new(".devcoordinator.toml")
                    && let Some(bytes) =
                        inputs::read(&relocated_path(&root.join(relative), old, relocated))?
                    && inputs::scoped_bound(&bytes, &root, old)
                {
                    application_bound = true;
                }
            }
            continue;
        };
        let raw_bound = inputs::scoped_bound(&configuration.bytes, &root, old);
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
                    application_bound |= self::application_bound(&view, &root, old);
                    if raw_bound && !application_bound {
                        root_test_bound = view.tests.as_ref().is_some_and(|tests| {
                            inputs::scoped_bound(
                                &serde_json::to_vec(tests).expect("configuration is serializable"),
                                &root,
                                old,
                            )
                        });
                        // An unclassified token (including an opaque declaration)
                        // keeps the original conservative application guard.
                        if !root_test_bound {
                            application_bound = true;
                        }
                    }
                }
            }
            Err(_) if raw_bound => {
                return Err(blocked(
                    "deployment input ownership cannot be established from its declaration",
                )
                .into());
            }
            Err(_) => {}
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
                missing_required |= required || root_test_bound;
                continue;
            };
            if relative != Path::new(".devcoordinator.toml")
                && (inputs::scoped_bound(&evidence.bytes, &root, old)
                    || inputs::scoped_bound(&evidence.bytes, logical.parent().unwrap(), old))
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
    if !test_roots.is_empty() && missing_required {
        return Err(blocked(
            "test-only reference has missing applied or rollback deployment inputs",
        )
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
    Ok(ConfigurationInputs {
        application_bound,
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
    let run = crate::storage::fs::open_directory(&path).map_err(|_| fail())?;
    match rustix::fs::statat(
        &run,
        "finalization.pending",
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    ) {
        Err(rustix::io::Errno::NOENT) => {}
        _ => return Err(fail()),
    }
    let lease = rustix::fs::openat(
        &run,
        "active.lock",
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|_| fail())?;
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
    Ok(())
}
