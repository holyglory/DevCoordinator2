//! Read-only proof for an already absent, exactly recorded Compose runtime.
//! No Compose recipe, interpolation input, resource mutation or raw native
//! response is needed. Incomplete observations never mean absence.
use super::*;

fn unavailable() -> DockerError {
    DockerError::InvalidOutput("native Compose absence inventory is incomplete".into())
}

fn observe<D: DockerControl + ?Sized>(
    docker: &D,
    arguments: Vec<OsString>,
    deadline: Instant,
) -> Result<String, DockerError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(unavailable());
    }
    let output = docker
        .invoke(DockerInvocation::new(
            arguments,
            remaining.min(Duration::from_secs(5)),
        )?)
        .map_err(|_| unavailable())?;
    if !output.success() || output.stdout_truncated || output.stderr_truncated {
        return Err(unavailable());
    }
    Ok(output.stdout)
}

fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn belongs(value: &str, project: &str) -> bool {
    value == project
        || value
            .strip_prefix(project)
            .is_some_and(|suffix| suffix.starts_with(['-', '_']))
}

fn rows(output: &str, resource: &str) -> Result<Vec<(String, String)>, DockerError> {
    let mut ids = BTreeSet::new();
    let mut result = Vec::new();
    for line in output.lines() {
        let (id, value) = if resource == "volume" {
            (line, line)
        } else {
            line.split_once('\t').ok_or_else(unavailable)?
        };
        if !name(value)
            || (resource != "volume"
                && (id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit())))
            || !ids.insert(id.to_owned())
        {
            return Err(unavailable());
        }
        result.push((id.to_owned(), value.to_owned()));
    }
    Ok(result)
}

fn listing(resource: &str, quiet: bool) -> Vec<OsString> {
    let mut args = if resource == "container" {
        vec!["ps".into(), "--all".into(), "--no-trunc".into()]
    } else {
        let mut args = vec![resource.into(), "ls".into()];
        if resource == "network" {
            args.push("--no-trunc".into());
        }
        args
    };
    if quiet {
        args.push("--quiet".into());
    } else {
        args.extend([
            "--format".into(),
            match resource {
                "container" => "{{.ID}}\t{{.Names}}",
                "network" => "{{.ID}}\t{{.Name}}",
                _ => "{{.Name}}",
            }
            .into(),
        ]);
    }
    args
}

fn clear<D: DockerControl + ?Sized>(
    docker: &D,
    deployment: &str,
    component: &str,
    project: &str,
    deadline: Instant,
    retained: Option<&ExactContainerId>,
) -> Result<bool, DockerError> {
    for resource in ["container", "network", "volume"] {
        let inventory = observe(docker, listing(resource, false), deadline)?;
        if rows(&inventory, resource)?.iter().any(|(id, value)| {
            belongs(value, project)
                && !(resource == "container" && retained.is_some_and(|c| c.as_str() == id))
        }) {
            return Ok(false);
        }
        // Cover renamed labeled objects as well as legacy name-only objects.
        // An unrelated component or a merely similar project name grants no
        // authority over its native objects.
        for labels in [
            vec![format!("com.docker.compose.project={project}")],
            vec![
                format!("devcoordinator2.deployment={deployment}"),
                format!("devcoordinator2.component={component}"),
            ],
        ] {
            let mut args = listing(resource, true);
            for label in labels {
                args.extend(["--filter".into(), format!("label={label}").into()]);
            }
            let output = observe(docker, args, deadline)?;
            let expected_container = resource == "container"
                && retained.is_some_and(|c| output.lines().eq([c.as_str()]));
            if !(output.is_empty() || expected_container) {
                // Even malformed/nonmatching output is not an absence proof.
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn prove<D: DockerControl + ?Sized>(
    docker: &D,
    deployment: &str,
    component: &str,
    project: &str,
) -> Result<bool, DockerError> {
    except_observed(docker, deployment, component, project, None)
}

/// Read-only relocation proof. The caller separately pins the complete
/// inspection and requires the one named, stopped container to remain unchanged.
pub(crate) fn except_observed<D: DockerControl + ?Sized>(
    docker: &D,
    deployment: &str,
    component: &str,
    project: &str,
    retained: Option<&ExactContainerId>,
) -> Result<bool, DockerError> {
    validate_compose_project(project)?;
    if project != compose_project(deployment, component) {
        return Err(DockerError::InvalidTarget(
            "recorded Compose identity differs from its exact deployment component".into(),
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let endpoint = |deadline| {
        let value = observe(
            docker,
            vec!["info".into(), "--format".into(), "{{.ID}}".into()],
            deadline,
        )?;
        let value = value.trim();
        if !name(value) {
            return Err(unavailable());
        }
        Ok(value.to_owned())
    };
    let original = endpoint(deadline)?;
    for _ in 0..2 {
        if !clear(docker, deployment, component, project, deadline, retained)? {
            return Ok(false);
        }
    }
    if endpoint(deadline)? != original {
        return Err(unavailable());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NativeInventory {
        case: &'static str,
        volume_scans: AtomicUsize,
        info_calls: AtomicUsize,
    }
    impl DockerControl for NativeInventory {
        fn invoke(&self, request: DockerInvocation) -> Result<DockerOutput, DockerError> {
            let args = request.args();
            assert!(
                args[0] == "info"
                    || args[0] == "ps"
                    || ((args[0] == "network" || args[0] == "volume") && args[1] == "ls"),
                "an absence proof must never mutate a runtime or read a private recipe"
            );
            let quiet = args.iter().any(|arg| arg == "--quiet");
            let mut output = String::new();
            let mut truncated = false;
            if args[0] == "info" {
                let call = self.info_calls.fetch_add(1, Ordering::SeqCst);
                output = if self.case == "endpoint-changed" && call > 0 {
                    "replacement-native-endpoint\n"
                } else if self.case == "endpoint-missing" {
                    ""
                } else {
                    "original-native-endpoint\n"
                }
                .into();
            } else if self.case == "query-failed" {
                return Err(DockerError::Command(
                    "private diagnostics stay private".into(),
                ));
            } else if self.case == "truncated" {
                truncated = true;
            } else if self.case == "malformed" {
                output = "unrecognized native response\n".into();
            } else if quiet
                && ((self.case == "project-label"
                    && args.iter().any(|arg| {
                        arg.to_str()
                            .is_some_and(|v| v.contains("com.docker.compose.project="))
                    }))
                    || (self.case == "component-label"
                        && args.iter().any(|arg| {
                            arg.to_str()
                                .is_some_and(|v| v.contains("devcoordinator2.component="))
                        })))
            {
                output = format!("{}\n", "a".repeat(64));
            } else if !quiet && args[0] == "volume" {
                let scan = self.volume_scans.fetch_add(1, Ordering::SeqCst);
                output = match self.case {
                    "name-only" => "dc2-d1-stack_data\n",
                    "late-volume" if scan > 0 => "dc2-d1-stack_data\n",
                    "prefix-sibling" => "dc2-d1-stackcopy_data\n",
                    _ => "unrelated-native-volume\n",
                }
                .into();
            }
            Ok(DockerOutput {
                exit_code: 0,
                stdout: output,
                stderr: String::new(),
                stdout_truncated: truncated,
                stderr_truncated: false,
            })
        }
        fn spawn_follow_logs(&self, _: &ExactContainerId) -> Result<LogFollower, DockerError> {
            panic!("absence verification must not create a log follower")
        }
    }

    #[test]
    fn absent_compose_requires_complete_exact_native_identity_and_rechecks_late_resources() {
        // The operational public-stop fixture is in compose_journey. This
        // isolated boundary additionally supplies failures Docker cannot be
        // safely induced to produce on a shared host.
        for case in [
            "empty",
            "prefix-sibling",
            "name-only",
            "late-volume",
            "project-label",
            "component-label",
            "endpoint-changed",
            "endpoint-missing",
            "query-failed",
            "truncated",
            "malformed",
        ] {
            let docker = NativeInventory {
                case,
                volume_scans: AtomicUsize::new(0),
                info_calls: AtomicUsize::new(0),
            };
            let proof = prove(&docker, "d1", "stack", "dc2-d1-stack");
            assert_eq!(
                matches!(proof, Ok(true)),
                matches!(case, "empty" | "prefix-sibling"),
                "{case}"
            );
            if case == "query-failed" {
                assert!(
                    !proof
                        .unwrap_err()
                        .to_string()
                        .contains("private diagnostics")
                );
            }
            assert!(prove(&docker, "d1", "stack", "dc2-foreign-stack").is_err());
        }
    }
}
