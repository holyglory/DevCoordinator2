use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use devcoordinator2_api::results::BugList;
use devcoordinator2_api::{ErrorCode, ProtocolError, ResponseEnvelope};
use devcoordinator2_control::artifact_materialize::{self, MaterializeRequest};
use devcoordinator2_control::bugs;
use devcoordinator2_control::check_event;
use devcoordinator2_control::cli::{Cli, Invocation, OfflineBugAction, OutputFormat};
use devcoordinator2_control::telegram::TelegramEvent;
use devcoordinator2_control::{
    agent_runtime::AgentRuntime, client, config::Config, control_plane::ControlPlane, daemon,
    database::Database, mcp,
};
use tokio::sync::watch;
use tokio::task::JoinSet;

type ServiceResult = (&'static str, Result<(), String>);
type JoinedService = Result<ServiceResult, tokio::task::JoinError>;

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--internal-execution-snapshot"))
    {
        return match devcoordinator2_control::execution::write_snapshot(
            std::env::args().skip(2).collect(),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if source_commit_requested() {
        println!("{}", devcoordinator2_control::SOURCE_COMMIT);
        return ExitCode::SUCCESS;
    }
    if std::env::args_os().skip(1).collect::<Vec<_>>()
        == [std::ffi::OsString::from("--build-identity")]
    {
        println!(
            "{}",
            serde_json::json!({"schema":1,"source_commit":devcoordinator2_control::SOURCE_COMMIT,"protocol_version":devcoordinator2_api::PROTOCOL_VERSION,"root_acceptance":cfg!(feature="root-acceptance")})
        );
        return ExitCode::SUCCESS;
    }
    if let Some(path) = repository_config_validation_requested() {
        return validate_repository_config(&path);
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().skip(1).collect::<Vec<_>>()
        == [std::ffi::OsString::from(
            "--internal-terminal-ipc-unix-dump",
        )]
    {
        return match devcoordinator2_control::repository::native_terminal_ipc_namespace_dump() {
            Ok(value) => {
                println!("{value}");
                ExitCode::SUCCESS
            }
            Err(_) => {
                eprintln!("privileged terminal IPC namespace observation unavailable");
                ExitCode::from(2)
            }
        };
    }
    if std::env::args().nth(1).as_deref() == Some("storage-maintenance") {
        #[derive(clap::Parser)]
        struct Maintenance {
            #[arg(long)]
            job_id: String,
            #[arg(long)]
            artifact_id: String,
        }
        let Ok(arguments) = Maintenance::try_parse_from(std::env::args_os().skip(1)) else {
            return local_error(
                OutputFormat::Json,
                ErrorCode::ParamsInvalid,
                "invalid maintenance arguments",
                "",
                2,
            );
        };
        return match Config::load() {
            Ok(config) => match devcoordinator2_control::storage::run_mount_maintenance(
                &config,
                &arguments.job_id,
                &arguments.artifact_id,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => local_error(OutputFormat::Json, error.code, &error.message, "", 2),
            },
            Err(_) => local_error(
                OutputFormat::Json,
                ErrorCode::ConfigurationInvalid,
                "maintenance configuration is unavailable",
                "",
                2,
            ),
        };
    }
    // Never echo malformed registration arguments or enable generic tracing
    // for a private exchange. Normal help contains only static command text.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if error.use_stderr()
                && std::env::args_os()
                    .skip(1)
                    .any(|arg| arg == "agent-hub-register-private") =>
        {
            return client::private_registration::Outcome::NotSent.report();
        }
        Err(error)
            if error.use_stderr()
                && std::env::args_os()
                    .skip(1)
                    .any(|arg| arg == "telegram-send-file") =>
        {
            return local_error(
                OutputFormat::Json,
                ErrorCode::ParamsInvalid,
                "Use telegram-send-file --params-file - with private JSON on stdin or supply a regular parameters file.",
                "",
                2,
            );
        }
        Err(error) => error.exit(),
    };
    if !cli.uses_private_channel() {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                tracing_subscriber::EnvFilter::from_default_env().add_directive(
                    "devcoordinator2.agent_tool=info"
                        .parse()
                        .expect("agent tool log directive is valid"),
                ),
            )
            .init();
    }
    let format = cli.format;
    // The per-turn private channel has no general service identity or RPC
    // work context. Reading one can register a separate alarm route.
    let context = if cli.uses_private_channel() {
        Default::default()
    } else {
        cli.client_context()
    };
    let invocation = match cli.into_invocation() {
        Ok(invocation) => invocation,
        Err(error) => {
            return local_error(
                format,
                ErrorCode::ParamsInvalid,
                "command-line arguments are invalid",
                &error.to_string(),
                2,
            );
        }
    };
    match invocation {
        Invocation::AgentHubRegisterPrivate(profile) => {
            client::private_registration::register(&profile).await
        }
        Invocation::TelegramSendFile { params_file } => {
            let Ok(config) = Config::load() else {
                return configuration_error(format, "Telegram file delivery is unavailable");
            };
            match client::telegram::send_file(&config.socket_path, &params_file, context).await {
                Ok((receipt, unsuccessful)) => {
                    let code = render_response(receipt, format, Some("telegram-send-file"));
                    if unsuccessful && code == ExitCode::SUCCESS {
                        ExitCode::FAILURE
                    } else {
                        code
                    }
                }
                Err(error) => local_error(format, error.code, &error.message, "", 2),
            }
        }
        Invocation::AgentInbox(value) => {
            match devcoordinator2_control::agent_runtime::channel::request(value).await {
                Ok(response) => {
                    println!("{response}");
                    ExitCode::SUCCESS
                }
                Err(error) => local_error(format, error.code, &error.message, "", 2),
            }
        }
        Invocation::PreflightProject(target) => {
            match devcoordinator2_control::local_project::preflight(&target) {
                Ok(report) => render_response(report, format, Some("local-project preflight")),
                Err(error) => local_error(format, error.code, &error.message, "", 2),
            }
        }
        Invocation::ObserveProject { target, output } => {
            match devcoordinator2_control::local_project::observe(target, output).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => local_error(format, error.code, &error.message, "", 2),
            }
        }
        Invocation::DeliverProject(request) => match Config::load() {
            Ok(config) => match devcoordinator2_control::local_project::deliver(
                &config.socket_path,
                *request,
                context,
            )
            .await
            {
                Ok(response) => render_response(response, format, Some("release.deliver_evidence")),
                Err(error) => local_error(format, error.code, &error.message, "", 2),
            },
            Err(_) => configuration_error(format, "Private project verification is unavailable"),
        },
        Invocation::Inspect(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Invocation::Daemon => match Config::load_for_daemon() {
            Ok(config) => run_daemon(&config).await,
            Err(error) => configuration_error(format, &error.to_string()),
        },
        Invocation::Mcp => match Config::load() {
            Ok(config) => match mcp::run_stdio(config.socket_path).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => local_error(
                    format,
                    ErrorCode::DaemonUnavailable,
                    "MCP server failed",
                    &error.to_string(),
                    2,
                ),
            },
            Err(error) => configuration_error(format, &error.to_string()),
        },
        Invocation::Supervised {
            operation,
            params,
            approval_fd,
        } => match Config::load() {
            Ok(config) => match client::supervised_call(
                &config.socket_path,
                operation.clone(),
                params,
                context,
                approval_fd,
            )
            .await
            {
                Ok(response) => render_response(response, format, Some(&operation)),
                Err(error) => render_response(
                    ResponseEnvelope::failure("", error),
                    format,
                    Some(&operation),
                ),
            },
            Err(_) => configuration_error(format, "Supervised local execution is unavailable"),
        },
        Invocation::Remote { operation, params } => match Config::load() {
            Ok(config) => {
                match client::call(&config.socket_path, operation.clone(), params, context).await {
                    Ok(response) => render_response(response, format, Some(operation.as_str())),
                    Err(error) => {
                        let response = ResponseEnvelope::failure("", error);
                        let _ = devcoordinator2_control::cli::render_response(
                            &response,
                            format,
                            Some(operation.as_str()),
                        );
                        ExitCode::from(2)
                    }
                }
            }
            Err(error) => configuration_error(format, &error.to_string()),
        },
        Invocation::OfflineBug { action } => run_offline_bug(action, format),
        Invocation::TestEvent { status } => match check_event::emit_from_environment(status) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => local_error(
                format,
                ErrorCode::ParamsInvalid,
                "cannot emit governed-check event",
                &error.to_string(),
                2,
            ),
        },
        Invocation::ExecutionDownload { id, destination } => match Config::load() {
            Ok(config) => {
                let rpc = artifact_materialize::ClientV2Call::new(config.socket_path, context);
                match devcoordinator2_control::execution::download(&rpc, &id, &destination).await {
                    Ok(response) => render_response(response, format, Some("execution.result")),
                    Err(error) => local_error(format, error.code, &error.message, &error.detail, 2),
                }
            }
            Err(error) => configuration_error(format, &error.to_string()),
        },
        Invocation::ArtifactMaterialize {
            path,
            run_id,
            check,
            artifacts,
            destination,
        } => match Config::load() {
            Ok(config) => {
                let request = MaterializeRequest {
                    path: path.into(),
                    run_id,
                    check,
                    artifacts,
                    destination,
                };
                match artifact_materialize::materialize_with_client(
                    request,
                    config.socket_path,
                    context,
                )
                .await
                {
                    Ok(receipt) => match ResponseEnvelope::success("materialize", receipt) {
                        Ok(response) => {
                            render_response(response, format, Some("test.artifact.materialize"))
                        }
                        Err(error) => {
                            local_error(format, error.code, &error.message, &error.detail, 2)
                        }
                    },
                    Err(error) => local_error(
                        format,
                        error.code,
                        &error.message,
                        &error.detail,
                        error.exit_code(),
                    ),
                }
            }
            Err(error) => configuration_error(format, &error.to_string()),
        },
    }
}

fn source_commit_requested() -> bool {
    let mut arguments = std::env::args_os().skip(1);
    arguments.next().as_deref() == Some(std::ffi::OsStr::new("--source-commit"))
        && arguments.next().is_none()
}

fn repository_config_validation_requested() -> Option<std::path::PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--validate-repository-config")) {
        return None;
    }
    let path = arguments.next()?;
    arguments.next().is_none().then(|| path.into())
}

fn validate_repository_config(path: &std::path::Path) -> ExitCode {
    let result = (|| {
        let tests = devcoordinator2_control::repository_config::validate_test_config(path)
            .map_err(|error| error.to_string())?;
        let deployments = devcoordinator2_control::repository_config::list_deployment_names(path)
            .map_err(|error| error.to_string())?;
        for name in &deployments {
            devcoordinator2_control::repository_config::load_deployment_spec(path, name)
                .map_err(|error| error.to_string())?;
        }
        Ok::<_, String>(serde_json::json!({
            "schema":2,
            "tests":tests.into_iter().map(|test| test.name).collect::<Vec<_>>(),
            "deployments":deployments,
        }))
    })();
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("repository configuration is not ready for schema 2: {error}");
            ExitCode::from(2)
        }
    }
}

fn configuration_error(format: OutputFormat, detail: &str) -> ExitCode {
    local_error(
        format,
        ErrorCode::ParamsInvalid,
        "configuration failed",
        detail,
        2,
    )
}

fn run_offline_bug(action: OfflineBugAction, format: OutputFormat) -> ExitCode {
    let directory = bugs::bugs_dir();
    let reporter = format!("uid:{}", rustix::process::getuid().as_raw());
    let (operation, result) = match action {
        OfflineBugAction::Report(request) => {
            let result = bugs::report(&directory, &request, &reporter).map(|mut record| {
                record.notified = Some(false);
                serde_json::to_value(record)
            });
            ("bug.report", result)
        }
        OfflineBugAction::List => (
            "bug.list",
            bugs::list_open(&directory).map(|records| {
                serde_json::to_value(BugList {
                    bugs: records,
                    store: None,
                })
            }),
        ),
        OfflineBugAction::Close { bug_id } => {
            let result = bugs::close(&directory, &bug_id).map(|mut closed| {
                closed.notified = Some(false);
                serde_json::to_value(closed)
            });
            ("bug.close", result)
        }
    };
    match result {
        Ok(Ok(data)) => match ResponseEnvelope::success("offline", data) {
            Ok(response) => render_response(response, format, Some(operation)),
            Err(error) => local_error(format, error.code, &error.message, &error.detail, 2),
        },
        Ok(Err(error)) => local_error(
            format,
            ErrorCode::InternalError,
            "cannot encode offline bug result",
            &error.to_string(),
            2,
        ),
        Err(error) => local_error(format, ErrorCode::ParamsInvalid, &error.to_string(), "", 1),
    }
}

async fn run_daemon(config: &Config) -> ExitCode {
    let endpoint = match daemon::DaemonEndpoint::bind(&config.socket_path).await {
        Ok(endpoint) => endpoint,
        Err(error) => {
            eprintln!("daemon endpoint failed: {error}");
            return ExitCode::from(1);
        }
    };
    let pg_config = match config.postgres_config() {
        Ok(value) => value,
        Err(error) => {
            eprintln!("daemon database configuration failed: {error}");
            return ExitCode::from(1);
        }
    };
    let installation_fence = config.socket_path.with_file_name("daemon.pre-cutover.sock");
    let recovery_deferred = installation_fence.try_exists().unwrap_or(true);
    let plane_config = config.clone();
    let initializer = match std::thread::Builder::new()
        .name("devcoordinator2-initialize".to_owned())
        .spawn(move || -> Result<_, String> {
            let database =
                Database::connect(&pg_config).map_err(|_| "PostgreSQL authority unavailable")?;
            devcoordinator2_control::routes::initialize_empty_projection(
                &database,
                &plane_config.routes_path(),
                &plane_config.base_domain,
            )
            .map_err(|_| "initial empty route projection unavailable")?;
            let plane = ControlPlane::new(plane_config, database.clone())
                .map_err(|error| error.to_string())?;
            if recovery_deferred {
                plane.tests().defer_recovery();
            } else if let Err(error) = plane.recover_tests() {
                tracing::error!(code=%error.code,"governed-test recovery incomplete");
            }
            // One controlled observation seeds candidate read-only health checks.
            // Recurring jobs and external deliveries wait for activation commit.
            // Seed the cache before serving. Health reads never run probes themselves.
            if let Err(error) = plane.health().sampler().tick() {
                tracing::warn!(code=%error.code,"initial health sample unavailable");
            }
            let scheduler = Arc::new(devcoordinator2_control::maintenance::Scheduler::new(
                database, 2, 32,
            )?);
            plane
                .storage()
                .set_maintenance_scheduler(Arc::downgrade(&scheduler));
            Ok((plane, scheduler))
        }) {
        Ok(initializer) => initializer,
        Err(error) => {
            eprintln!("daemon initialization thread failed: {error}");
            return ExitCode::from(1);
        }
    };
    let (plane, scheduler) = match initializer.join() {
        Ok(Ok(initialized)) => initialized,
        Ok(Err(error)) => {
            eprintln!("daemon initialization failed: {error}");
            return ExitCode::from(1);
        }
        Err(_) => {
            eprintln!("daemon initialization thread panicked");
            return ExitCode::from(1);
        }
    };
    let app = Arc::new(
        daemon::App::with_executor(config.edge_uid, Arc::new(plane.clone()))
            .with_installation_fence(config.socket_path.clone()),
    );
    let capacity = plane.capacity().clone();
    let metrics = plane.health().sampler().clone();
    let telegram_service = plane.telegram().clone();
    let _ = telegram_service.enqueue_event(&TelegramEvent::new("coordinator.started"));
    let _ = plane
        .events()
        .publish(devcoordinator2_control::events::NewEvent {
            occurred_at: time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .expect("RFC 3339 timestamp"),
            event: devcoordinator2_api::results::OwnedEvent::Other(
                devcoordinator2_api::results::OtherOwnedEvent {
                    review: None,
                    kind: "coordinator.started".to_owned(),
                    repository_id: None,
                    deployment_id: None,
                    subject_kind: "coordinator".to_owned(),
                    subject_id: "daemon".to_owned(),
                },
            ),
            dedupe_key: None,
        });
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let signal_shutdown = shutdown_tx.clone();
    let signal = tokio::spawn(async move {
        if let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = signal_shutdown.send(true);
    });
    let mut services = JoinSet::new();
    let bridge_app = Arc::clone(&app);
    let mut daemon_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        (
            "daemon",
            endpoint
                .serve(&mut daemon_shutdown, app)
                .await
                .map_err(|error| error.to_string()),
        )
    });
    let bridge_directory = config.sandbox_bridge_dir.clone();
    let bridge_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        (
            "sandbox request bridge",
            serve_sandbox_bridge(bridge_app, bridge_directory, bridge_shutdown).await,
        )
    });
    let mut capacity_shutdown = shutdown_rx.clone();
    let capacity_fence = installation_fence.clone();
    services.spawn(async move {
        if !wait_for_activation(&capacity_fence, &mut capacity_shutdown).await {
            return ("capacity broker", Ok(()));
        }
        (
            "capacity broker",
            capacity
                .serve(capacity_shutdown)
                .await
                .map_err(|error| error.to_string()),
        )
    });
    let storage = plane.storage().clone();
    let mut storage_shutdown = shutdown_rx.clone();
    let storage_fence = installation_fence.clone();
    services.spawn(async move {
        if !wait_for_activation(&storage_fence, &mut storage_shutdown).await {
            return ("storage maintenance", Ok(()));
        }
        storage.serve(storage_shutdown).await;
        ("storage maintenance", Ok(()))
    });
    let periodic = devcoordinator2_control::maintenance::jobs::periodic(&plane);
    let periodic_scheduler = scheduler.clone();
    let recovery_plane = plane.clone();
    let delivery_recovery = plane.telegram().clone();
    let maintenance_fence = installation_fence.clone();
    let maintenance_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        let mut shutdown = maintenance_shutdown;
        if !wait_for_activation(&maintenance_fence, &mut shutdown).await {
            return ("maintenance scheduler", Ok(()));
        }
        let interrupted = tokio::task::spawn_blocking(move || {
            devcoordinator2_control::database::maintenance_context(|| {
                delivery_recovery.recover_file_deliveries()
            })
        })
        .await;
        if !matches!(interrupted, Ok(Ok(()))) {
            tracing::error!("Telegram recovery deferred to the next delivery scan");
        }
        if recovery_deferred {
            let recovery = tokio::task::spawn_blocking(move || {
                devcoordinator2_control::database::maintenance_context(|| {
                    recovery_plane.recover_tests()
                })
            })
            .await;
            if !matches!(recovery, Ok(Ok(()))) {
                tracing::error!("deferred governed-test recovery incomplete");
            }
        }
        periodic_scheduler.serve(periodic, shutdown).await;
        ("maintenance scheduler", Ok(()))
    });
    let execution = plane.execution().clone();
    let execution_fence = installation_fence.clone();
    let mut execution_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        if wait_for_activation(&execution_fence, &mut execution_shutdown).await {
            execution.run(execution_shutdown).await;
        }
        ("direct execution hosts", Ok(()))
    });
    let wake_db = plane.database().clone();
    let wake_sources = config.codex_usage_sources.clone();
    let sketch_signal = plane.telegram().sketch_signal();
    let sketch_receipts = plane.telegram().sketch_receipts();
    let wake_fence = installation_fence.clone();
    let mut wake_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        if wait_for_activation(&wake_fence, &mut wake_shutdown).await {
            devcoordinator2_control::sketch_wake::run(
                wake_db,
                wake_sources,
                sketch_signal,
                sketch_receipts,
                wake_shutdown,
            )
            .await;
        }
        ("design reply delivery", Ok(()))
    });
    let agent_runtime = AgentRuntime::new(
        plane.persistent_agent().clone(),
        plane.telegram().clone(),
        plane.agent_hub().clone(),
        &config.socket_path,
    );
    let agent_fence = installation_fence.clone();
    let mut agent_shutdown = shutdown_rx.clone();
    services.spawn(async move {
        if !wait_for_activation(&agent_fence, &mut agent_shutdown).await {
            return ("persistent Telegram agent", Ok(()));
        }
        agent_runtime.run(agent_shutdown).await;
        ("persistent Telegram agent", Ok(()))
    });
    let first = services.join_next().await;
    let _ = shutdown_tx.send(true);
    let mut failure = service_failure(first);
    while let Some(result) = services.join_next().await {
        failure = failure.or_else(|| service_failure(Some(result)));
    }
    // Join accepted maintenance before the final metric flush and process exit.
    let _ = tokio::task::spawn_blocking(move || {
        scheduler.shutdown_and_join();
        let result = devcoordinator2_control::database::maintenance_context(|| metrics.flush());
        drop(plane);
        result
    })
    .await;
    signal.abort();
    match failure {
        None => ExitCode::SUCCESS,
        Some((surface, error)) => {
            eprintln!("{surface} failed: {error}");
            ExitCode::from(1)
        }
    }
}

async fn wait_for_activation(
    fence: &std::path::Path,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        if *shutdown.borrow() {
            return false;
        }
        if !fence.try_exists().unwrap_or(true) {
            return true;
        }
        if shutdown_before_retry(shutdown, Duration::from_millis(250)).await {
            return false;
        }
    }
}

// A timeout only permits another probe. A shutdown request or loss of
// the supervisor interrupts even the longest bridge recovery backoff.
async fn shutdown_before_retry(shutdown: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::time::timeout(delay, shutdown.wait_for(|stopped| *stopped))
        .await
        .is_ok()
}

async fn serve_sandbox_bridge(
    app: Arc<daemon::App>,
    directory: std::path::PathBuf,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), String> {
    let mut retry_delay = Duration::from_secs(1);
    loop {
        match devcoordinator2_control::sandbox_bridge::serve(
            Arc::clone(&app),
            &directory,
            shutdown.clone(),
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(error) => {
                tracing::error!(path = %directory.display(), %error, "sandbox request bridge unavailable");
                if shutdown_before_retry(&mut shutdown, retry_delay).await {
                    return Ok(());
                }
                retry_delay = (retry_delay * 2).min(Duration::from_secs(30));
            }
        }
    }
}

fn service_failure(result: Option<JoinedService>) -> Option<(&'static str, String)> {
    match result {
        Some(Ok((_, Ok(())))) | None => None,
        Some(Ok((surface, Err(error)))) => Some((surface, error)),
        Some(Err(error)) => Some(("daemon service task", error.to_string())),
    }
}

fn render_response(
    response: ResponseEnvelope,
    format: OutputFormat,
    operation: Option<&str>,
) -> ExitCode {
    let ok = response.is_ok();
    if devcoordinator2_control::cli::render_response(&response, format, operation).is_err() {
        return ExitCode::from(2);
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn local_error(
    format: OutputFormat,
    code: ErrorCode,
    message: &str,
    detail: &str,
    exit: u8,
) -> ExitCode {
    let response = ResponseEnvelope::failure(
        "",
        ProtocolError::new(code, message).with_detail(detail.to_owned()),
    );
    let _ = devcoordinator2_control::cli::render_response(&response, format, None);
    ExitCode::from(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test(start_paused = true)]
    async fn deferred_services_require_fence_removal_and_stop_during_activation() {
        let temporary = tempfile::tempdir().unwrap();
        let fence = temporary.path().join("daemon.pre-cutover.sock");
        std::fs::write(&fence, b"held").unwrap();
        let (stop, mut shutdown) = watch::channel(false);
        let mut other = shutdown.clone();
        let activation = wait_for_activation(&fence, &mut shutdown);
        tokio::pin!(activation);
        assert!(
            timeout(Duration::from_secs(1), &mut activation)
                .await
                .is_err()
        );
        std::fs::remove_file(&fence).unwrap();
        assert!(
            timeout(Duration::from_millis(300), activation)
                .await
                .unwrap()
        );

        std::fs::write(&fence, b"held").unwrap();
        let interrupted = wait_for_activation(&fence, &mut other);
        tokio::pin!(interrupted);
        assert!(
            timeout(Duration::from_millis(10), &mut interrupted)
                .await
                .is_err()
        );
        stop.send(true).unwrap();
        assert!(
            !timeout(Duration::from_millis(10), interrupted)
                .await
                .unwrap()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sandbox_bridge_retries_setup_with_backoff_and_interrupts_on_shutdown() {
        let temporary = tempfile::tempdir().unwrap();
        let app = Arc::new(daemon::App::new(&temporary.path().join("daemon.sock")));
        let directory = temporary.path().join("bridge");
        std::fs::write(&directory, b"not a directory").unwrap();
        let (stop, shutdown) = watch::channel(false);
        let serving = serve_sandbox_bridge(app.clone(), directory.clone(), shutdown.clone());
        tokio::pin!(serving);
        // Initial setup and its one-second retry fail. The next attempt
        // is due two seconds later, and must actually acquire the bridge.
        assert!(
            timeout(Duration::from_millis(1500), &mut serving)
                .await
                .is_err()
        );
        std::fs::remove_file(&directory).unwrap();
        assert!(timeout(Duration::from_secs(1), &mut serving).await.is_err());
        assert!(!directory.exists());
        assert!(timeout(Duration::from_secs(1), &mut serving).await.is_err());
        assert!(directory.join("daemon.lock").is_file());

        // A second instance cannot take the lock. Shutdown must interrupt
        // its capped backoff as well as the serving instance.
        let blocked = serve_sandbox_bridge(app, directory, shutdown);
        tokio::pin!(blocked);
        assert!(
            timeout(Duration::from_secs(40), &mut blocked)
                .await
                .is_err()
        );
        stop.send(true).unwrap();
        timeout(Duration::from_millis(10), blocked)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_millis(10), serving)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn duplicate_start_is_rejected_before_opening_or_recovering_state() {
        let temporary = tempfile::tempdir().unwrap();
        let config = Config {
            socket_path: temporary.path().join("daemon.sock"),
            sandbox_bridge_dir: std::path::PathBuf::from("/tmp/devcoordinator2-bridge"),
            state_dir: temporary.path().join("unopened-state"),
            unit_prefix: "isolated-duplicate-test".to_owned(),
            slice_name: "isolated-duplicate-test.slice".to_owned(),
            client_group: "isolated-duplicate-test".to_owned(),
            port_range: (29000, 29100),
            base_domain: "example.test".to_owned(),
            edge_uid: None,
            admin_emails: Vec::new(),
            telegram_token_file: None,
            telegram_api: "http://127.0.0.1:1".to_owned(),
            bugs_dir: temporary.path().join("unopened-bugs"),
            compose_env_allowlist_file: None,
            compose_env_authorizations: Default::default(),
            codex_usage_sources_file: None,
            codex_usage_sources: Vec::new(),
        };
        let endpoint = daemon::DaemonEndpoint::bind(&config.socket_path)
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), run_daemon(&config))
            .await
            .expect("duplicate startup must stop before initialization");
        assert_eq!(result, ExitCode::from(1));
        assert!(!config.state_dir.exists());
        assert!(!config.bugs_dir.exists());
        assert!(
            tokio::net::UnixStream::connect(&config.socket_path)
                .await
                .is_ok()
        );
        drop(endpoint);
    }
}
