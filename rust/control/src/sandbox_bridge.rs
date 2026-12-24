//! File-backed transport for clients running where socket syscalls are denied.
//!
//! The normal local API remains the Unix socket. This bridge is deliberately a
//! transport adapter only: it carries the same protocol envelope, never adds
//! authorization or scheduling, and derives the local caller from the request
//! file owner. The default directory is a root-owned sticky directory in the
//! host temporary filesystem, which is writable by sandboxed callers without
//! requiring a network namespace or socket syscall.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use devcoordinator2_api::{
    ErrorCode, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, ProtocolError, ResponseEnvelope,
    encode_response, parse_request,
};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::sleep;
use tracing::{error, info};

use crate::daemon::{App, InstallationWatchError, PeerCredentials};

pub const DEFAULT_DIR: &str = "/tmp/devcoordinator2-bridge";
pub const DEFAULT_SOCKET: &str = "/run/devcoordinator2/daemon.sock";
const MAX_IN_FLIGHT: usize = 64;
const RESPONSE_TTL: Duration = Duration::from_secs(15 * 60);
const MIN_POLL: Duration = Duration::from_millis(25);
const MAX_POLL: Duration = Duration::from_millis(500);

pub fn default_directory(socket_path: &Path) -> PathBuf {
    if socket_path == Path::new(DEFAULT_SOCKET) {
        PathBuf::from(DEFAULT_DIR)
    } else {
        socket_path.with_file_name("sandbox-bridge")
    }
}

pub async fn serve(
    app: std::sync::Arc<App>,
    directory: &Path,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_with_owner(app, directory, shutdown, unsafe { libc::geteuid() }).await
}

async fn serve_with_owner(
    app: std::sync::Arc<App>,
    directory: &Path,
    mut shutdown: watch::Receiver<bool>,
    expected_owner: u32,
) -> io::Result<()> {
    prepare_directory(directory, expected_owner)?;
    let lock = acquire_lock(directory, expected_owner)?;
    recover_processing(directory)?;
    info!(path = %directory.display(), "serving sandbox request bridge");
    #[cfg(test)]
    crate::daemon::signal_fixture_ready();
    let mut work = JoinSet::new();
    let mut poll = MIN_POLL;
    loop {
        while work.try_join_next().is_some() {}
        let claimed = scan_requests(directory, &app, &mut work, &shutdown)?;
        if claimed > 0 {
            poll = MIN_POLL;
        } else {
            poll = (poll * 2).min(MAX_POLL);
        }
        cleanup_responses(directory);
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            () = sleep(poll) => {}
        }
    }
    while work.join_next().await.is_some() {}
    drop(lock);
    Ok(())
}

fn acquire_lock(directory: &Path, expected_owner: u32) -> io::Result<std::fs::File> {
    let path = directory.join("daemon.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.uid() != expected_owner || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "sandbox bridge lock has an unexpected owner",
        ));
    }
    let result = unsafe {
        libc::flock(
            std::os::unix::io::AsRawFd::as_raw_fd(&file),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    };
    if result != 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "another daemon owns the sandbox bridge",
        ));
    }
    Ok(file)
}

fn prepare_directory(directory: &Path, expected_owner: u32) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.uid() != expected_owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "sandbox bridge directory must be owned by the daemon",
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o1777 != 0o1777 || mode & 0o6000 != 0 {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o1777))?;
    }
    Ok(())
}

fn scan_requests(
    directory: &Path,
    app: &std::sync::Arc<App>,
    work: &mut JoinSet<()>,
    shutdown: &watch::Receiver<bool>,
) -> io::Result<usize> {
    let mut claimed = 0;
    for entry in fs::read_dir(directory)? {
        if work.len() >= MAX_IN_FLIGHT {
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("request") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        let processing = directory.join(format!("{id}.processing"));
        if fs::rename(&path, &processing).is_err() {
            continue;
        }
        claimed += 1;
        let app = std::sync::Arc::clone(app);
        let directory = directory.to_owned();
        let id = id.to_owned();
        let shutdown = shutdown.clone();
        work.spawn(async move {
            if let Err(error) = process_claimed(&directory, &id, &processing, app, shutdown).await {
                error!(request = %id, %error, "sandbox request bridge failed");
            }
        });
    }
    Ok(claimed)
}

fn watcher_failure_cause(failure: &InstallationWatchError) -> String {
    // Linux reuses these codes for inotify limits. Do not apply those
    // meanings to marker inspection, signal reads or response persistence.
    #[cfg(target_os = "linux")]
    if let InstallationWatchError::Setup(error) = failure {
        match error.raw_os_error() {
            Some(code @ libc::EMFILE) => {
                return format!(
                    "watcher instance or open file descriptor limit reached, OS error {code}"
                );
            }
            Some(code @ libc::ENOSPC) => {
                return format!(
                    "watch limit reached or kernel resources unavailable, OS error {code}"
                );
            }
            _ => {}
        }
    }
    // Preserve the OS cause without forwarding paths or arbitrary text.
    let (InstallationWatchError::Setup(error) | InstallationWatchError::Observation(error)) =
        failure;
    error.raw_os_error().map_or_else(
        || error.kind().to_string(),
        |code| io::Error::from_raw_os_error(code).to_string(),
    )
}

async fn process_claimed(
    directory: &Path,
    id: &str,
    processing: &Path,
    app: std::sync::Arc<App>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let (owner, raw, submitted) = match read_claimed(processing) {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_file(processing);
            return Err(error);
        }
    };
    let peer = PeerCredentials {
        pid: 0,
        uid: owner.0,
        gid: owner.1,
    };
    let response = match parse_request(&raw) {
        Ok(request) if request.id == id => {
            let passive_wait = crate::client::is_passive_wait_operation(&request.operation);
            let reconnect_request = request.clone();
            if passive_wait {
                tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|stopped| *stopped) => {
                        ResponseEnvelope::failure(
                            id,
                            crate::client::reconnectable_wait_error(
                                &reconnect_request,
                                "coordinator is restarting; reconnect the same wait using its original identity",
                            ),
                        )
                    }
                    observed = app.wait_for_installation_fence() => {
                        let error = match observed {
                            Ok(()) => crate::daemon::installation_wait_error(&reconnect_request),
                            Err(error) => {
                                let cause = watcher_failure_cause(&error);
                                crate::client::reconnectable_wait_error(
                                    &reconnect_request,
                                    &format!("The installation watcher is unavailable ({cause}). When it recovers, reconnect the same wait using its original identity and deadline."),
                                )
                            }
                        };
                        ResponseEnvelope::failure(id, error)
                    }
                    response = app.dispatch(request, peer) => response,
                }
            } else {
                // Never give an old queued registration a new mutation window.
                // Missing or future timestamps cannot prove a fresh request.
                let age = submitted
                    .and_then(|at| at.elapsed().ok())
                    .unwrap_or(Duration::MAX);
                app.dispatch_after(request, peer, age).await
            }
        }
        Ok(_) => ResponseEnvelope::failure(
            id,
            ProtocolError::new(
                ErrorCode::ProtocolInvalid,
                "bridge request id does not match its file",
            ),
        ),
        Err(error) => ResponseEnvelope::failure(id, error),
    };
    // Retain the actual result and retry only persistence, never dispatch.
    // A full filesystem used to leave a completed operation looking active
    // forever, until restart. Keep the request if shutdown prevents delivery.
    let mut delay = MIN_POLL;
    loop {
        match write_response(directory, id, owner, &response) {
            Ok(()) => break,
            Err(error) => {
                if *shutdown.borrow() {
                    return Err(error);
                }
                tokio::select! {
                    _ = shutdown.wait_for(|stopped| *stopped) => return Err(error),
                    () = sleep(delay) => { delay = (delay * 2).min(MAX_POLL); }
                }
            }
        }
    }
    fs::remove_file(processing)?;
    Ok(())
}

type Claim = ((u32, u32), Vec<u8>, Option<SystemTime>);
fn read_claimed(path: &Path) -> io::Result<Claim> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > (MAX_REQUEST_BYTES + 1) as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge request is not a bounded regular file",
        ));
    }
    let mut raw = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut raw)?;
    Ok((
        (metadata.uid(), metadata.gid()),
        raw,
        metadata.modified().ok(),
    ))
}

fn write_response(
    directory: &Path,
    id: &str,
    owner: (u32, u32),
    response: &ResponseEnvelope,
) -> io::Result<()> {
    let temporary = directory.join(format!(".{id}.response.{}.tmp", std::process::id()));
    let path = directory.join(format!("{id}.response"));
    let bytes = encode_response(response);
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge response exceeds protocol cap",
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)?;
    let published = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        if unsafe {
            libc::fchown(
                std::os::unix::io::AsRawFd::as_raw_fd(&file),
                owner.0,
                owner.1,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        fs::rename(&temporary, path)
    })();
    drop(file);
    if published.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    published
}

fn recover_processing(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("processing") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
            let _ = fs::remove_file(path);
            continue;
        };
        if !valid_id(id) {
            let _ = fs::remove_file(path);
            continue;
        }
        let (owner, request) = match read_claimed(&path) {
            Ok((owner, raw, _)) => {
                let request_id = serde_json::from_slice::<Value>(&raw)
                    .ok()
                    .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_owned));
                if request_id.as_deref() == Some(id) {
                    (owner, parse_request(&raw).ok())
                } else {
                    ((0, 0), None)
                }
            }
            Err(_) => ((0, 0), None),
        };
        if owner != (0, 0) && !directory.join(format!("{id}.response")).exists() {
            let error = request.as_ref().map_or_else(
                || {
                    ProtocolError::new(
                        ErrorCode::DaemonUnavailable,
                        "request was interrupted by daemon restart; re-query the operation status",
                    )
                },
                |request| {
                    if crate::client::is_passive_wait_operation(&request.operation) {
                        crate::client::reconnectable_wait_error(
                            request,
                            "request was interrupted by daemon restart; reconnect the same wait using its original identity",
                        )
                    } else if request.operation=="storage.register" {
                        crate::storage::registration::inspect(
                            ProtocolError::new(ErrorCode::DaemonUnavailable,"registration_outcome_unconfirmed"),
                            crate::storage::registration::target(&request.params))
                    } else {
                        crate::client::missing_response(request, ProtocolError::new(
                            ErrorCode::DaemonUnavailable,
                            "request was interrupted by daemon restart; re-query the operation status",
                        ))
                    }
                },
            );
            let response = ResponseEnvelope::failure(id, error);
            // Do not discard the only accepted-request receipt if recovery is
            // still unable to persist its reconnectable failure response.
            write_response(directory, id, owner, &response)?;
        }
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn cleanup_responses(directory: &Path) {
    let now = SystemTime::now();
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("response") {
            continue;
        }
        if entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > RESPONSE_TTL)
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn valid_id(value: &str) -> bool {
    value.len() <= 64 && !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::OperationExecutor;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    struct PendingObserver(tokio::sync::Notify);
    impl OperationExecutor for PendingObserver {
        fn execute(
            &self,
            _: &str,
            _: Value,
            _: &crate::access::Caller,
        ) -> Result<Value, ProtocolError> {
            unreachable!("observer is deferred")
        }
        fn defer(
            &self,
            operation: &str,
            _: Value,
            _: &crate::access::Caller,
            _: crate::daemon::WaitContext,
        ) -> Option<Result<crate::daemon::DeferredOperation, ProtocolError>> {
            assert!(matches!(operation, "event.wait" | "test.wait"));
            self.0.notify_one();
            Some(Ok(Box::pin(std::future::pending())))
        }
    }

    fn claimed_request(directory: &Path, id: &str, operation: &str) -> PathBuf {
        let path = directory.join(format!("{id}.processing"));
        let params = match operation {
            "event.wait" => json!({"filters":[{"filter_id":"fixture","categories":["health"]}]}),
            "test.wait" => json!({
                "path":"/private-fixture","run_id":"accepted-run","deadline_at":"2099-01-01T00:00:00Z"
            }),
            "task.create" => json!({"title":"fixture mutation","kind":"improvement"}),
            "storage.register" => {
                json!({"artifact_id":"sa0123456789abcdef01234567","expected_revision":1,
                "effect":"rebuildable","reason":"private-decision"})
            }
            "project.checkout.remove.start" => json!({
                "project_id":"product", "plan_id":"plan", "fingerprint":"private-print",
                "idempotency_key":"private-key"
            }),
            _ => json!({}),
        };
        fs::write(
            &path,
            serde_json::to_vec(&json!({
                "protocol":3,"id":id,"operation":operation,"params":params,"client":{}
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }

    fn wait_failure(directory: &Path, id: &str) -> devcoordinator2_api::ErrorBody {
        assert!(!directory.join(format!("{id}.processing")).exists());
        let response = directory.join(format!("{id}.response"));
        let metadata = response.metadata().unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
        let raw = fs::read(response).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("private-"));
        let ResponseEnvelope::Failure {
            id: actual, error, ..
        } = serde_json::from_slice(&raw).unwrap()
        else {
            panic!("interrupted wait unexpectedly succeeded");
        };
        assert_eq!(actual, id);
        assert_eq!(error.code, ErrorCode::DaemonUnavailable);
        let guidance = error.recovery.as_ref().expect("wait recovery guidance");
        assert_eq!(guidance.state.as_deref(), Some("reconnect_required"));
        assert_eq!(guidance.reason, error.detail);
        assert!(guidance.retryable && guidance.waitable);
        *error
    }

    async fn start_observer(
        directory: &Path,
        id: &'static str,
        operation: &str,
        app: &Arc<App>,
        executor: &PendingObserver,
        shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<io::Result<()>> {
        let processing = claimed_request(directory, id, operation);
        let dir = directory.to_owned();
        let observer_app = app.clone();
        let mut observer = tokio::spawn(async move {
            process_claimed(&dir, id, &processing, observer_app, shutdown).await
        });
        let started = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                result = &mut observer => {
                    result.unwrap().unwrap();
                    let error = wait_failure(directory, id);
                    panic!("bridge wait exited before dispatch ({:?}): {}", error.code, error.detail);
                }
                () = executor.0.notified() => {}
            }
        }).await;
        if started.is_err() {
            observer.abort();
            panic!("bridge wait never entered dispatch");
        }
        observer
    }

    async fn rejected_wait(
        directory: &Path,
        id: &str,
        app: &Arc<App>,
    ) -> devcoordinator2_api::ErrorBody {
        let processing = claimed_request(directory, id, "test.wait");
        let (_stop, shutdown) = watch::channel(false);
        tokio::time::timeout(
            Duration::from_secs(2),
            process_claimed(directory, id, &processing, app.clone(), shutdown),
        )
        .await
        .unwrap()
        .unwrap();
        wait_failure(directory, id)
    }

    async fn finish_observer(
        directory: &Path,
        id: &str,
        mut observer: tokio::task::JoinHandle<io::Result<()>>,
    ) -> devcoordinator2_api::ErrorBody {
        let Ok(result) = tokio::time::timeout(Duration::from_secs(2), &mut observer).await else {
            observer.abort();
            panic!("bridge wait was not interrupted");
        };
        result.unwrap().unwrap();
        wait_failure(directory, id)
    }

    #[tokio::test]
    async fn bridge_observer_receives_cutover_and_can_reconnect_after_fence_removal() {
        let temporary = tempdir().unwrap();
        let directory = temporary.path();
        let endpoint = directory.join("daemon.sock");
        let executor = Arc::new(PendingObserver(tokio::sync::Notify::new()));
        let app =
            Arc::new(App::with_executor(None, executor.clone()).with_installation_fence(endpoint));
        let (stop, _) = watch::channel(false);
        let start = |id, operation| {
            start_observer(directory, id, operation, &app, &executor, stop.subscribe())
        };
        let first = start("abcdef", "event.wait").await;
        let second = start("abcdea", "test.wait").await;
        assert_eq!(app.bridge_waiter_count(), 2);
        fs::write(directory.join("daemon.pre-cutover.sock"), "fixture fence").unwrap();
        for (id, observer) in [("abcdef", first), ("abcdea", second)] {
            let error = finish_observer(directory, id, observer).await;
            assert!(error.detail.contains("installation in progress"));
        }
        assert_eq!(app.bridge_waiter_count(), 0);
        // A newly arriving wait must not enter dispatch during cutover.
        assert!(
            rejected_wait(directory, "abcdeb", &app)
                .await
                .detail
                .contains("installation in progress")
        );
        fs::remove_file(directory.join("daemon.pre-cutover.sock")).unwrap();
        let reconnected = start("abcdee", "event.wait").await;
        stop.send(true).unwrap();
        let error = finish_observer(directory, "abcdee", reconnected).await;
        assert!(error.detail.contains("restarting"));
        assert_eq!(app.bridge_waiter_count(), 0);
    }

    #[tokio::test]
    async fn bridge_watcher_failure_preserves_wait_identity_and_recovers() {
        let temporary = tempdir().unwrap();
        let directory = temporary.path();
        let runtime = directory.join("private-runtime");
        let executor = Arc::new(PendingObserver(tokio::sync::Notify::new()));
        let app = Arc::new(
            App::with_executor(None, executor.clone())
                .with_installation_fence(runtime.join("daemon.sock")),
        );
        let (stop, _) = watch::channel(false);
        let check_failure = |error: devcoordinator2_api::ErrorBody| {
            assert!(error.detail.contains("watcher is unavailable"));
            assert!(!error.detail.contains("installation in progress"));
            assert!(error.detail.contains("original identity and deadline"));
            let guidance = error.recovery.unwrap();
            assert_eq!(guidance.run_id.as_deref(), Some("accepted-run"));
            assert_eq!(guidance.options.len(), 1);
            assert_eq!(guidance.options[0].operation.as_deref(), Some("test.wait"));
            assert_eq!(guidance.options[0].target.as_deref(), Some("accepted-run"));
        };
        check_failure(rejected_wait(directory, "aabbcc", &app).await);
        assert_eq!(app.bridge_waiter_count(), 0);
        fs::create_dir(&runtime).unwrap();
        let start =
            |id, shutdown| start_observer(directory, id, "test.wait", &app, &executor, shutdown);
        let (cancel, shutdown) = watch::channel(false);
        let first = start("aabbcd", shutdown).await;
        let second = start("aabbce", stop.subscribe()).await;
        let third = start("aabbcf", stop.subscribe()).await;
        assert_eq!(app.bridge_waiter_count(), 3);
        cancel.send(true).unwrap();
        assert!(
            finish_observer(directory, "aabbcd", first)
                .await
                .detail
                .contains("restarting")
        );
        assert_eq!(app.bridge_waiter_count(), 2);
        // A live watch on the old directory must not strand either waiter.
        fs::rename(&runtime, directory.join("moved")).unwrap();
        fs::create_dir(&runtime).unwrap();
        check_failure(finish_observer(directory, "aabbce", second).await);
        check_failure(finish_observer(directory, "aabbcf", third).await);
        assert_eq!(app.bridge_waiter_count(), 0);
        let recovered = start("aabbca", stop.subscribe()).await;
        fs::write(runtime.join("daemon.pre-cutover.sock"), "fixture fence").unwrap();
        let error = finish_observer(directory, "aabbca", recovered).await;
        assert!(error.detail.contains("installation in progress"));
    }

    struct CountingExecutor(std::sync::atomic::AtomicUsize);
    impl OperationExecutor for CountingExecutor {
        fn execute(
            &self,
            _: &str,
            _: Value,
            _: &crate::access::Caller,
        ) -> Result<Value, ProtocolError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({"committed":true}))
        }
    }

    #[tokio::test]
    async fn interrupted_checkout_receipt_does_not_authorize_another_start() {
        let temporary = tempdir().unwrap();
        let directory = temporary.path();
        let path = claimed_request(directory, "abc543", "project.checkout.remove.start");
        recover_processing(directory).unwrap();
        assert!(!path.exists());
        let raw = fs::read(directory.join("abc543.response")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("private-"));
        let ResponseEnvelope::Failure { error, .. } = serde_json::from_slice(&raw).unwrap() else {
            panic!("restart cannot confirm an interrupted start");
        };
        let guidance = error.recovery.unwrap();
        assert!(!guidance.retryable && !guidance.waitable);
        assert_eq!(
            guidance.options[0].operation.as_deref(),
            Some("storage.history")
        );
    }

    #[tokio::test]
    async fn an_expired_or_interrupted_registration_is_never_dispatched_again() {
        let temporary = tempdir().unwrap();
        let directory = temporary.path();
        let executor = Arc::new(CountingExecutor(std::sync::atomic::AtomicUsize::new(0)));
        let app = Arc::new(App::with_executor(None, executor.clone()));
        for (id, interrupted) in [("aabbcc", false), ("aa11bb", true)] {
            let path = claimed_request(directory, id, "storage.register");
            if interrupted {
                recover_processing(directory).unwrap();
            } else {
                fs::File::open(&path)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(60))
                    .unwrap();
                let (_tx, rx) = watch::channel(false);
                process_claimed(directory, id, &path, app.clone(), rx)
                    .await
                    .unwrap();
            }
            assert_eq!(executor.0.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert!(!path.exists());
            let raw = fs::read(directory.join(format!("{id}.response"))).unwrap();
            assert!(!String::from_utf8_lossy(&raw).contains("private-decision"));
            let ResponseEnvelope::Failure { error, .. } = serde_json::from_slice(&raw).unwrap()
            else {
                panic!("expired registration accepted");
            };
            let guidance = error.recovery.unwrap();
            assert!(!guidance.retryable && !guidance.waitable);
            assert_eq!(
                guidance.options[0].operation.as_deref(),
                Some("storage.artifact.get")
            );
            assert_eq!(
                guidance.options[0].target.as_deref(),
                Some("sa0123456789abcdef01234567")
            );
        }
    }

    #[tokio::test]
    async fn response_persistence_failure_retries_result_without_replaying_mutation() {
        for shutdown_while_failed in [false, true] {
            let temporary = tempdir().unwrap();
            let directory = temporary.path();
            let executor = Arc::new(CountingExecutor(std::sync::atomic::AtomicUsize::new(0)));
            let app = Arc::new(App::with_executor(None, executor.clone()));
            let processing = claimed_request(directory, "abcdef", "task.create");
            // Atomic response publication fails, exactly as a filesystem write fault.
            fs::create_dir(directory.join("abcdef.response")).unwrap();
            let (stop, shutdown) = watch::channel(false);
            let dir = directory.to_owned();
            let worker = tokio::spawn(async move {
                process_claimed(&dir, "abcdef", &processing, app, shutdown).await
            });
            tokio::time::timeout(Duration::from_secs(2), async {
                while executor.0.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            sleep(Duration::from_millis(80)).await;
            assert!(
                !worker.is_finished(),
                "persistence failure abandoned the accepted result"
            );
            assert!(directory.join("abcdef.processing").exists());
            assert!(
                !directory
                    .join(format!(".abcdef.response.{}.tmp", std::process::id()))
                    .exists()
            );
            if shutdown_while_failed {
                stop.send(true).unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_secs(2), worker)
                        .await
                        .unwrap()
                        .unwrap()
                        .is_err()
                );
                assert!(directory.join("abcdef.processing").exists());
            } else {
                fs::remove_dir(directory.join("abcdef.response")).unwrap();
                tokio::time::timeout(Duration::from_secs(2), worker)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let response: ResponseEnvelope =
                    serde_json::from_slice(&fs::read(directory.join("abcdef.response")).unwrap())
                        .unwrap();
                assert!(response.is_ok());
                assert!(!directory.join("abcdef.processing").exists());
            }
            assert_eq!(executor.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    struct RecordingExecutor(Arc<Mutex<Option<(u32, u32)>>>);

    #[test]
    fn restart_response_write_failure_preserves_the_accepted_request() {
        let temporary = tempdir().unwrap();
        let path = claimed_request(temporary.path(), "aabbcc", "task.create");
        let blocked = temporary
            .path()
            .join(format!(".aabbcc.response.{}.tmp", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        assert!(recover_processing(temporary.path()).is_err());
        assert!(path.exists());
        fs::remove_dir(&blocked).unwrap();
        recover_processing(temporary.path()).unwrap();
        assert!(!path.exists());
        let response: ResponseEnvelope =
            serde_json::from_slice(&fs::read(temporary.path().join("aabbcc.response")).unwrap())
                .unwrap();
        let ResponseEnvelope::Failure { error, .. } = response else {
            panic!("restart cannot confirm the accepted write");
        };
        assert_eq!(error.code, ErrorCode::DaemonUnavailable);
        let guidance = error.recovery.unwrap();
        assert!(!guidance.retryable && !guidance.waitable);
        assert_eq!(
            guidance.options[0].action,
            devcoordinator2_api::recovery::Action::Inspect
        );
    }

    struct FiniteMutation {
        started: tokio::sync::Notify,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl OperationExecutor for FiniteMutation {
        fn execute(
            &self,
            _: &str,
            _: Value,
            _: &crate::access::Caller,
        ) -> Result<Value, ProtocolError> {
            self.started.notify_one();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(json!({"committed":true}))
        }
    }

    #[tokio::test]
    async fn fence_does_not_cancel_an_accepted_bridge_mutation() {
        let temporary = tempdir().unwrap();
        let (release, released) = std::sync::mpsc::channel();
        let executor = Arc::new(FiniteMutation {
            started: tokio::sync::Notify::new(),
            release: Mutex::new(released),
        });
        let app = Arc::new(
            App::with_executor(None, executor.clone())
                .with_installation_fence(temporary.path().join("daemon.sock")),
        );
        let processing = claimed_request(temporary.path(), "aabbcc", "task.create");
        let (_stop, shutdown) = watch::channel(false);
        let directory = temporary.path().to_owned();
        let worker = tokio::spawn(async move {
            process_claimed(&directory, "aabbcc", &processing, app, shutdown).await
        });
        tokio::time::timeout(Duration::from_secs(2), executor.started.notified())
            .await
            .unwrap();
        fs::write(
            temporary.path().join("daemon.pre-cutover.sock"),
            "fixture fence",
        )
        .unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(!worker.is_finished());
        assert!(temporary.path().join("aabbcc.processing").exists());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: ResponseEnvelope =
            serde_json::from_slice(&fs::read(temporary.path().join("aabbcc.response")).unwrap())
                .unwrap();
        assert!(response.is_ok());
    }
    impl OperationExecutor for RecordingExecutor {
        fn execute(
            &self,
            operation: &str,
            params: Value,
            caller: &crate::access::Caller,
        ) -> Result<Value, ProtocolError> {
            *self.0.lock().unwrap() = Some((caller.uid, caller.gid));
            if operation != "ping" {
                return Err(ProtocolError::new(ErrorCode::OperationUnknown, "fixture"));
            }
            serde_json::from_value::<devcoordinator2_api::EmptyParams>(params)
                .map_err(|_| ProtocolError::new(ErrorCode::ParamsInvalid, "fixture"))?;
            Ok(json!({"accepted":true}))
        }
    }

    #[tokio::test]
    async fn dispatches_files_and_uses_the_request_owner_as_caller() {
        let temporary = tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o1777)).unwrap();
        let observed = Arc::new(Mutex::new(None));
        let app = Arc::new(App::with_executor(
            None,
            Arc::new(RecordingExecutor(observed.clone())),
        ));
        let (signal, shutdown) = watch::channel(false);
        let dir = temporary.path().to_owned();
        let bridge_dir = dir.clone();
        let bridge = tokio::spawn(async move {
            serve_with_owner(app, &bridge_dir, shutdown, unsafe { libc::geteuid() }).await
        });
        let id = "a1b2c3";
        let request = serde_json::json!({"protocol":3,"id":id,"operation":"ping","params":{},"client":{"kind":"codex"}});
        fs::write(
            dir.join(format!("{id}.request")),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(raw) = fs::read(dir.join(format!("{id}.response"))) {
                    break raw;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let response: ResponseEnvelope = serde_json::from_slice(&response).unwrap();
        assert!(response.is_ok());
        assert_eq!(
            *observed.lock().unwrap(),
            Some((unsafe { libc::geteuid() }, unsafe { libc::getegid() }))
        );
        signal.send(true).unwrap();
        bridge.await.unwrap().unwrap();
    }

    #[test]
    fn interrupted_processing_is_reported_without_replaying_the_request() {
        let temporary = tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o1777)).unwrap();
        let id = "deadbeef";
        let request = serde_json::json!({"protocol":3,"id":id,"operation":"ping","params":{}});
        fs::write(
            temporary.path().join(format!("{id}.processing")),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        recover_processing(temporary.path()).unwrap();
        let raw = fs::read(temporary.path().join(format!("{id}.response"))).unwrap();
        let response: ResponseEnvelope = serde_json::from_slice(&raw).unwrap();
        assert!(!response.is_ok());
        assert!(!temporary.path().join(format!("{id}.processing")).exists());
    }

    #[test]
    fn custom_socket_instances_get_isolated_bridge_directories() {
        assert_eq!(
            default_directory(Path::new(DEFAULT_SOCKET)),
            Path::new(DEFAULT_DIR)
        );
        assert_eq!(
            default_directory(Path::new("/var/tmp/isolated/daemon.sock")),
            Path::new("/var/tmp/isolated/sandbox-bridge")
        );
    }
}
