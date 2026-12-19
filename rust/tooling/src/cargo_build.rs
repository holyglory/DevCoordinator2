//! Keep the build lease bound to the same target from registration to Cargo exit.
use clap::Args;
use devcoordinator2_api::storage::{BuildAction, BuildPurpose, BuildRequest};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::{ffi::OsStrExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Args)]
pub(super) struct Options {
    #[arg(long)]
    repository_id: String,
    /// Direct child of the project's builds directory. Defaults to CARGO_TARGET_DIR.
    #[arg(long)]
    target_dir: Option<PathBuf>,
    /// Use one_off only when no required output will remain in the target after Cargo exits.
    #[arg(long, default_value = "reusable", value_parser = purpose)]
    purpose: BuildPurpose,
    /// Retire a superseded release target without launching Cargo. Requires --purpose release.
    #[arg(long, conflicts_with = "args")]
    supersede: bool,
    /// Cargo subcommand and arguments, e.g. -- test --locked
    #[arg(last = true, required_unless_present = "supersede")]
    args: Vec<OsString>,
}

fn purpose(value: &str) -> Result<BuildPurpose, &'static str> {
    match value {
        "one_off" => Ok(BuildPurpose::OneOff),
        "reusable" => Ok(BuildPurpose::Reusable),
        "release" => Ok(BuildPurpose::Release),
        _ => Err("expected one_off, reusable or release"),
    }
}

fn target(options: &Options, env_target: Option<PathBuf>) -> Result<PathBuf, String> {
    if options.supersede && options.purpose != BuildPurpose::Release {
        return Err("--supersede requires --purpose release".into());
    }
    let mut supplied = Vec::new();
    supplied.extend(options.target_dir.as_deref());
    supplied.extend(env_target.as_deref());
    // After Cargo's own separator, even --target-dir belongs to the test or executable.
    let mut args = options.args.iter().take_while(|a| *a != "--");
    while let Some(arg) = args.next() {
        if arg == "--target-dir" {
            supplied.push(Path::new(
                args.next().ok_or("missing Cargo target directory")?,
            ));
        } else if let Some(value) = arg.as_bytes().strip_prefix(b"--target-dir=") {
            supplied.push(Path::new(OsStr::from_bytes(value)));
        } else if arg == "--config" || arg.as_bytes().starts_with(b"--config=") {
            return Err("inline Cargo configuration can redirect managed output".into());
        }
    }
    let mut resolved = None;
    for path in supplied {
        if path.as_os_str().is_empty() || path.to_str().is_none() {
            return Err("expected a nonempty UTF-8 Cargo target directory".into());
        }
        let path =
            std::path::absolute(path).map_err(|_| "cannot resolve Cargo target directory")?;
        if path.parent().and_then(Path::file_name) != Some(OsStr::new("builds"))
            || path.file_name().is_none()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err("expected a direct child of the project's builds directory".into());
        }
        if resolved.is_some_and(|other| other != path) {
            return Err("conflicting Cargo target directories".into());
        }
        resolved = Some(path);
    }
    let path = resolved.ok_or("set --target-dir or CARGO_TARGET_DIR for a managed build")?;
    let parent = path.parent().expect("checked target parent");
    if parent.canonicalize().as_deref().ok() != Some(parent) {
        return Err("expected an existing builds directory without symlinks".into());
    }
    if !options.supersede
        && let Err(error) = std::fs::create_dir(&path)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err("cannot create Cargo target directory".into());
    }
    if !path.is_dir() || path.canonicalize().as_deref().ok() != Some(&path) {
        return Err("expected a Cargo target directory without symlinks".into());
    }
    Ok(path)
}

#[derive(Debug)]
enum Failure {
    Local(String),
    Coordinator(serde_json::Value),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Local(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Local(message.into())
    }
}

impl Failure {
    fn report(self) -> ExitCode {
        match self {
            Self::Local(message) => super::tooling_error(&message, 2),
            Self::Coordinator(error) => {
                eprintln!("{}", serde_json::json!({"ok":false, "error":error}));
                ExitCode::from(2)
            }
        }
    }

    fn refused(action: BuildAction, error: &devcoordinator2_api::ErrorBody) -> Self {
        use devcoordinator2_api::{ErrorCode, OperationId, recovery::Action};
        // Never echo raw messages, detail, guidance, paths or client stderr.
        let reason = match error.message.as_str() {
            "artifact_revalidation_in_progress"
            | "artifact_cleanup_in_progress"
            | "artifact_storage_claimed"
            | "storage_database_unavailable"
            | "build_run_changed"
            | "build_owner_changed"
            | "build_scope_changed"
            | "build_identity_changed"
            | "build_not_managed"
            | "build_already_tracked"
            | "new_build_requires_empty_target"
            | "invalid_build_run"
            | "invalid_storage_path"
            | "outside_project_build_root"
            | "ownership_unknown"
            | "active_lease"
            | "identity_changed"
            | "cargo_layout_changed" => Some(error.message.as_str()),
            _ => None,
        };
        let recovery = error.recovery.as_deref();
        let job = recovery
            .filter(|r| r.waitable && error.code == ErrorCode::Busy)
            .and_then(|r| {
                r.options.iter().find_map(|option| {
                    let id = option.target.as_deref()?;
                    (option.action == Action::Wait
                        && option.operation.as_deref()
                            == Some(OperationId::StorageJobStatus.name())
                        && id.len() == 26
                        && id.starts_with("sj")
                        && id[2..]
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
                    .then_some(id)
                })
            });
        let message = match action {
            BuildAction::Begin => "The Coordinator refused to start the build. Cargo did not run.",
            BuildAction::Renew => "The Coordinator could not renew the running build's lease.",
            BuildAction::Succeeded => {
                "Cargo succeeded. The Coordinator did not confirm the result."
            }
            BuildAction::Failed => "The Coordinator did not record the build failure.",
            BuildAction::Superseded => "The Coordinator refused to retire the release target.",
        };
        let mut safe = serde_json::json!({
            "code":error.code, "action":action, "message":message,
            "reason":reason,
            "retryable":recovery.is_some_and(|r| r.retryable),
            "waitable":recovery.is_some_and(|r| r.waitable),
        });
        if let Some(id) = job {
            safe["job_id"] = serde_json::json!(id);
            safe["operation"] = serde_json::json!(OperationId::StorageJobStatus.name());
            safe["message"] = serde_json::json!(format!(
                "{message} Follow {id} with storage.job.status until it finishes. Verify the target before retrying."
            ));
        }
        Self::Coordinator(safe)
    }
}

fn notify(client: &Path, request: &BuildRequest) -> Result<String, Failure> {
    let mut child = Command::new(client)
        .args(["call", "storage.build", "--params-file", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "cannot start the Coordinator client")?;
    let sent = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(&serde_json::to_vec(request).expect("serializable build request"));
    let response = child
        .wait_with_output()
        .map_err(|_| "cannot read Coordinator result")?;
    use devcoordinator2_api::{PROTOCOL_VERSION, ResponseEnvelope};
    if sent.is_err() {
        return Err("could not send the Coordinator build request".into());
    }
    let result: ResponseEnvelope = serde_json::from_slice(&response.stdout)
        .map_err(|_| "invalid Coordinator build response")?;
    match result {
        ResponseEnvelope::Failure {
            protocol: PROTOCOL_VERSION,
            error,
            ..
        } => Err(Failure::refused(request.action, &error)),
        ResponseEnvelope::Success {
            protocol: PROTOCOL_VERSION,
            data,
            ..
        } if response.status.success() => data["artifact_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "Coordinator did not confirm the build artifact".into()),
        _ => Err("invalid Coordinator build response".into()),
    }
}

pub(super) fn run(options: Options) -> ExitCode {
    execute(
        options,
        std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from),
        Path::new("devcoordinator2"),
        Path::new("cargo"),
        Duration::from_secs(240),
    )
    .unwrap_or_else(Failure::report)
}

fn execute(
    options: Options,
    env_target: Option<PathBuf>,
    client: &Path,
    cargo: &Path,
    renewal: Duration,
) -> Result<ExitCode, Failure> {
    let path = target(&options, env_target)?;
    let mut request = BuildRequest {
        repository_id: options.repository_id,
        path: path.to_str().expect("checked UTF-8 target").to_owned(),
        run_id: super::random_run_id()?,
        purpose: options.purpose,
        action: if options.supersede {
            BuildAction::Superseded
        } else {
            BuildAction::Begin
        },
    };
    let artifact = notify(client, &request)?;
    if options.supersede {
        return Ok(ExitCode::SUCCESS);
    }
    let mut update = |action| {
        request.action = action;
        if notify(client, &request)? != artifact {
            return Err(Failure::from("Coordinator build artifact changed"));
        }
        Ok(())
    };
    let mut child = match Command::new(cargo)
        .args(options.args)
        .env("CARGO_TARGET_DIR", &path)
        .env("CARGO_BUILD_TARGET_DIR", &path)
        .env("CARGO_BUILD_BUILD_DIR", &path)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            update(BuildAction::Failed)?;
            return Err("could not launch Cargo".into());
        }
    };
    // Never claim completion on a wait error. A lost wrapper falls back to the
    // interrupted-build retention period and the daemon's live-use checks.
    let mut next = Instant::now() + renewal;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| "could not confirm Cargo exit")?
        {
            break status;
        }
        if Instant::now() >= next {
            next = match update(BuildAction::Renew) {
                Ok(()) => Instant::now() + renewal,
                Err(error) => {
                    error.report();
                    eprintln!("Retrying the build lease renewal in 30 seconds.");
                    Instant::now() + Duration::from_secs(30)
                }
            };
        }
        std::thread::sleep(
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(200)),
        );
    };
    if status.success() {
        update(BuildAction::Succeeded)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Err(error) = update(BuildAction::Failed) {
        error.report();
        eprintln!("Coordinator could not confirm the failed build. The lease will expire.");
    }
    Ok(ExitCode::from(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        fs::create_dir(base.join("builds")).unwrap();
        let client = base.join("client");
        script(
            &client,
            r#"
            test "$*" = 'call storage.build --params-file -'
            cat >> "$0.requests"
            echo >> "$0.requests"
            echo '{"protocol":3,"id":"fixture","ok":true,"data":{"artifact_id":"fixture"}}'
        "#,
        );
        (temp, client, base.join("builds/run"))
    }

    fn options(args: &[&str]) -> Options {
        let cli = crate::Cli::try_parse_from(
            [
                "devcoordinator2-tooling",
                "cargo",
                "--repository-id",
                "repo",
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
        .unwrap();
        let crate::Command::Cargo(options) = cli.command else {
            panic!()
        };
        options
    }

    fn requests(client: &Path) -> Vec<BuildRequest> {
        fs::read_to_string(client.with_extension("requests"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn runs_real_cargo_in_the_registered_target_and_confirms_success() {
        let (temp, client, path) = fixture();
        let manifest = temp.path().join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname='build_fixture'\nversion='0.1.0'\nedition='2024'\n[workspace]\n",
        )
        .unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
        let args = options(&[
            "--",
            "build",
            "--quiet",
            "--offline",
            "--manifest-path",
            manifest.to_str().unwrap(),
        ]);
        let status = execute(
            args,
            Some(path.clone()),
            &client,
            Path::new(env!("CARGO")),
            Duration::from_secs(240),
        )
        .unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
        assert!(path.join("debug/build_fixture").is_file());
        let events = requests(&client);
        assert_eq!(events[0].action, BuildAction::Begin);
        assert_eq!(events[0].purpose, BuildPurpose::Reusable);
        assert_eq!(events[0].path, path.to_str().unwrap());
        assert_eq!(events[0].repository_id, "repo");
        assert_eq!(events[0].run_id.len(), 32);
        assert_eq!(events[1].run_id, events[0].run_id);
        assert_eq!(events[1].action, BuildAction::Succeeded);
    }

    #[test]
    fn renews_one_off_while_running_and_preserves_cargo_failure_code() {
        let (temp, client, path) = fixture();
        let cargo = temp.path().join("cargo");
        script(
            &cargo,
            r#"
            test -s "$(dirname "$0")/client.requests"
            test "$3" = "$CARGO_TARGET_DIR"
            sleep 0.15
            exit 101
        "#,
        );
        let args = options(&[
            "--purpose",
            "one_off",
            "--",
            "test",
            "--target-dir",
            path.to_str().unwrap(),
            "--",
            "--target-dir=application-argument",
        ]);
        assert_eq!(
            execute(args, None, &client, &cargo, Duration::from_millis(20)).unwrap(),
            ExitCode::from(101)
        );
        let events = requests(&client);
        assert_eq!(events[0].action, BuildAction::Begin);
        assert_eq!(events[1].action, BuildAction::Renew);
        assert_eq!(events.last().unwrap().action, BuildAction::Failed);
        assert!(
            events
                .iter()
                .all(|e| e.run_id == events[0].run_id && e.purpose == BuildPurpose::OneOff)
        );
    }

    #[test]
    fn rejects_conflicts_symlinks_and_failed_registration_before_cargo() {
        let (temp, client, path) = fixture();
        let cargo = temp.path().join("cargo");
        script(&cargo, "touch \"$0.started\"");
        let opt = options(&["--target-dir", path.to_str().unwrap(), "--", "check"]);
        assert!(target(&opt, Some(path.with_file_name("other"))).is_err());
        let shadow = options(&["--", "build", "--config", "build.target-dir='elsewhere'"]);
        assert!(target(&shadow, Some(path.clone())).is_err());
        let mut malformed = options(&["--", "check"]);
        malformed
            .args
            .push(OsStr::from_bytes(b"--target-dir=\xff").to_owned());
        assert!(target(&malformed, Some(path.clone())).is_err());
        assert!(!path.exists());
        std::os::unix::fs::symlink(temp.path(), &path).unwrap();
        assert!(target(&opt, None).is_err());
        fs::remove_file(&path).unwrap();
        script(&client, r#"echo '{"ok":false}'"#);
        assert!(execute(opt, None, &client, &cargo, Duration::from_secs(240)).is_err());
        assert!(!cargo.with_extension("started").exists());
    }

    #[test]
    fn missing_cargo_executable_releases_the_lease_as_failed() {
        let (temp, client, path) = fixture();
        let opt = options(&["--", "check"]);
        let missing = temp.path().join("missing");
        assert!(execute(opt, Some(path), &client, &missing, Duration::from_secs(240)).is_err());
        let events = requests(&client);
        assert_eq!(events[0].action, BuildAction::Begin);
        assert_eq!(events[1].action, BuildAction::Failed);
    }

    #[test]
    fn supersedes_only_explicit_release_without_spawning() {
        let (_temp, client, path) = fixture();
        fs::create_dir(&path).unwrap();
        assert!(target(&options(&["--supersede"]), Some(path.clone())).is_err());
        let opt = options(&["--purpose", "release", "--supersede"]);
        let status = execute(
            opt,
            Some(path),
            &client,
            Path::new("absent"),
            Duration::from_secs(240),
        )
        .unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
        let events = requests(&client);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, BuildAction::Superseded);
    }
}
