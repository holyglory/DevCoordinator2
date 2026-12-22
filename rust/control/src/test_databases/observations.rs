//! Observations belong to one exact disposable shared server. A missed probe
//! must never change execution, admission, cleanup or the reported verdict.
use super::{DockerControl, DockerInvocation, ExactContainerId, PostgresStorage};
use devcoordinator2_executor_protocol::{ExecutionReport, LeafStatus};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PGDATA: &str = "/var/lib/postgresql/data";

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DatabaseIncident {
    target: String,
    storage: &'static str,
    capacity_bytes: Option<u64>,
    minimum_available_bytes: Option<u64>,
    peak_data_bytes: Option<u64>,
    data_samples: u32,
    shm_capacity_bytes: Option<u64>,
    peak_shm_bytes: Option<u64>,
    server_log_available: bool,
    first_error: Option<ServerError>,
    errors: BTreeMap<ServerError, u32>,
    // These are failures of this server's consumers, not a causal claim.
    failed_checks: Option<u32>,
    blocked_checks: Option<u32>,
    failed_cases_observed: Option<u32>,
    cases_truncated: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum ServerError {
    DataFull,
    SharedMemoryFull,
    PermissionDenied,
    ConnectionsFull,
    ConnectionUnavailable,
    OutOfMemory,
    Other,
}

/// Accept only PostgreSQL server error headers. Never include SQL, identifiers,
/// filenames, arbitrary exception prose, credentials or client streams.
fn classify(line: &str) -> Option<ServerError> {
    let (prefix, rest) = line.split_once(" [")?;
    let (pid, rest) = rest.split_once("] ")?;
    if !prefix.as_bytes().get(..19).is_some_and(|timestamp| {
        timestamp
            .iter()
            .zip(b"0000-00-00 00:00:00")
            .all(|(byte, expected)| {
                (*expected == b'0' && byte.is_ascii_digit()) || byte == expected
            })
    }) || pid.is_empty()
        || !pid.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (severity, message) = rest.split_once(": ")?;
    if !matches!(severity, "ERROR" | "FATAL" | "PANIC") {
        return None;
    }
    let message = message.trim_start();
    let (code, message) = message
        .split_once(": ")
        .filter(|(code, _)| {
            code.len() == 5
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
        .unwrap_or(("", message));
    let full = code == "53100" || message.ends_with(": No space left on device");
    Some(
        if full && message.starts_with("could not ") && message.contains(" shared memory segment ")
        {
            ServerError::SharedMemoryFull
        } else if full && (code == "53100" || message.starts_with("could not ")) {
            ServerError::DataFull
        } else if code == "42501"
            || message.starts_with("permission denied")
            || message.ends_with(": Permission denied")
        {
            ServerError::PermissionDenied
        } else if code == "53300"
            || message.starts_with("sorry, too many clients already")
            || message.starts_with("remaining connection slots are reserved")
            || severity == "FATAL"
                && (message.starts_with("too many connections for role \"")
                    || message.starts_with("too many connections for database \""))
        {
            ServerError::ConnectionsFull
        } else if code.starts_with("08")
            || matches!(code, "57P01" | "57P02" | "57P03")
            || message.starts_with("the database system is in recovery mode")
            || message.starts_with("the database system is starting up")
            || message.starts_with("the database system is shutting down")
            || message.starts_with("terminating connection due to")
        {
            ServerError::ConnectionUnavailable
        } else if code == "53200" || message.starts_with("out of memory") {
            ServerError::OutOfMemory
        } else {
            ServerError::Other
        },
    )
}

#[derive(Default)]
struct ErrorStream {
    line: Vec<u8>,
    first: Option<ServerError>,
    counts: BTreeMap<ServerError, u32>,
}

impl ErrorStream {
    fn complete_line(&mut self) {
        if let Ok(line) = std::str::from_utf8(&self.line)
            && let Some(error) = classify(line)
        {
            self.first.get_or_insert(error);
            let count = self.counts.entry(error).or_default();
            *count = count.saturating_add(1);
        }
        self.line.clear();
    }
}

impl Write for ErrorStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for part in data.split_inclusive(|&byte| byte == b'\n') {
            let bytes = part.strip_suffix(b"\n").unwrap_or(part);
            // Bound even a single unbroken diagnostic line.
            self.line
                .extend_from_slice(&bytes[..bytes.len().min(2048 - self.line.len())]);
            if part.ends_with(b"\n") {
                self.complete_line();
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn kib(value: &str) -> Option<u64> {
    value.parse::<u64>().ok()?.checked_mul(1024)
}

fn filesystem(line: &str) -> Option<(u64, u64, u64, &str)> {
    let mut fields = line.split_whitespace();
    fields.next()?;
    let total = kib(fields.next()?)?;
    let used = kib(fields.next()?)?;
    let available = kib(fields.next()?)?;
    fields.next()?.strip_suffix('%')?.parse::<u64>().ok()?;
    let mount = fields.next()?;
    (total > 0 && used <= total && available <= total && fields.next().is_none())
        .then_some((total, used, available, mount))
}

impl DatabaseIncident {
    pub(crate) fn new(target: String, storage: PostgresStorage) -> Self {
        Self {
            target,
            storage: match storage {
                PostgresStorage::Memory => "memory",
                PostgresStorage::Disk => "disk",
            },
            ..Self::default()
        }
    }

    pub(super) fn with_failures(
        mut self,
        owners: &[String],
        report: Option<&ExecutionReport>,
    ) -> Self {
        if let Some(report) = report {
            let mut failed = 0;
            let mut blocked = 0;
            let mut cases = 0;
            let mut truncated = false;
            for check in report
                .checks
                .iter()
                .filter(|check| owners.contains(&check.name))
            {
                match check.status {
                    LeafStatus::Failed | LeafStatus::TimedOut | LeafStatus::Unsafe => failed += 1,
                    LeafStatus::Invalidated | LeafStatus::NotMeaningful => blocked += 1,
                    _ => {}
                }
                truncated |= check.cases_truncated;
                cases += check
                    .cases
                    .iter()
                    .filter(|case| {
                        matches!(
                            case.status,
                            LeafStatus::Failed | LeafStatus::TimedOut | LeafStatus::Unsafe
                        )
                    })
                    .count() as u32;
            }
            self.failed_checks = Some(failed);
            self.blocked_checks = Some(blocked);
            self.failed_cases_observed = Some(cases);
            self.cases_truncated = Some(truncated);
        }
        self
    }

    fn sample(&mut self, docker: &dyn DockerControl, id: &ExactContainerId) {
        let read = |command: &[&str]| {
            let args = ["exec", id.as_str()]
                .into_iter()
                .chain(command.iter().copied())
                .map(Into::into)
                .collect();
            let output = docker
                .invoke(DockerInvocation::new(args, PROBE_TIMEOUT).ok()?)
                .ok()?;
            (output.success() && !output.stdout_truncated).then_some(output.stdout)
        };
        if let Some(text) = read(&["df", "-Pk", PGDATA, "/dev/shm"]) {
            let mut lines = text.lines().skip(1);
            if let Some((total, _, free, mount)) = lines.next().and_then(filesystem)
                && std::path::Path::new(PGDATA).starts_with(mount)
            {
                self.capacity_bytes = Some(total);
                self.minimum_available_bytes = Some(
                    self.minimum_available_bytes
                        .map_or(free, |min| min.min(free)),
                );
            }
            if let Some((total, used, _, "/dev/shm")) = lines.next().and_then(filesystem) {
                self.shm_capacity_bytes = Some(total);
                self.peak_shm_bytes = self.peak_shm_bytes.max(Some(used));
            }
        }
        // A disk volume can share its filesystem with other work. Its used
        // blocks are not this test's data size.
        if let Some(text) = read(&["du", "-sk", PGDATA])
            && let Some((blocks, path)) = text.trim().split_once(char::is_whitespace)
            && path.trim() == PGDATA
            && let Some(bytes) = kib(blocks)
        {
            self.peak_data_bytes = self.peak_data_bytes.max(Some(bytes));
            self.data_samples = self.data_samples.saturating_add(1);
        }
    }

    fn server_errors(&mut self, docker: &dyn DockerControl, id: &ExactContainerId) {
        let stream = Arc::new(Mutex::new(ErrorStream::default()));
        let Ok(invocation) =
            DockerInvocation::new(vec!["logs".into(), id.as_str().into()], PROBE_TIMEOUT)
        else {
            return;
        };
        let Ok(output) = docker.invoke(invocation.with_private_stderr(stream.clone())) else {
            return;
        };
        if !output.success() || output.stderr_truncated {
            return;
        }
        let mut reader = stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // In-memory transports may return a complete stderr directly.
        let _ = reader.write_all(output.stderr.as_bytes());
        reader.complete_line();
        self.first_error = reader.first;
        self.errors = std::mem::take(&mut reader.counts);
        self.server_log_available = true;
    }
}

/// The owned container outlives this monitor. Closing the channel interrupts
/// the sample interval and joins the final read before exact-ID removal.
pub(super) struct Monitor {
    refresh: Option<mpsc::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Monitor {
    pub(super) fn start(
        docker: Arc<dyn DockerControl>,
        id: ExactContainerId,
        incident: Arc<Mutex<DatabaseIncident>>,
    ) -> Self {
        let (refresh, requests) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("test-postgres-usage".into())
            .spawn(move || {
                let mut current = incident
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                loop {
                    current.sample(&*docker, &id);
                    if matches!(
                        requests.recv_timeout(SAMPLE_INTERVAL),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    ) {
                        break;
                    }
                }
                current.sample(&*docker, &id);
                current.server_errors(&*docker, &id);
                *incident
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = current;
            })
            .ok();
        Self {
            refresh: Some(refresh),
            worker,
        }
    }

    // The creation sample can precede initdb, and an early crash makes the
    // pre-removal probe impossible. Sample the ready server without delaying it.
    pub(super) fn ready(&self) {
        if let Some(refresh) = &self.refresh {
            let _ = refresh.send(());
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.refresh.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_headers_survive_chunk_boundaries_and_discard_non_errors() {
        let mut errors = ErrorStream::default();
        let prefix = "2026-12-22 12:19:20.040 UTC [13]";
        for line in [
            "ERROR:  could not write: No space left on device",
            "2026-12-22 plain text [13] ERROR:  permission denied",
            "2026-12-22 12:19:20 UTC [fake] FATAL:  sorry, too many clients already",
            "2026-12-22 12:19:20 UTC [13] LOG:  ERROR:  out of memory",
        ] {
            writeln!(errors, "{line}").unwrap();
        }
        assert!(errors.counts.is_empty());
        let data = format!(
            "{prefix} ERROR:  53100: could not write to file \"pg_wal/secret\"\n\
            {prefix} STATEMENT: {}\n\
            {prefix} FATAL:  sorry, too many clients already\n\
            {prefix} FATAL:  too many connections for role \"app\"\n\
            {prefix} FATAL:  too many connections for database \"app_test\"\n\
            {prefix} ERROR:  too many connections for role \"unrelated exception\"\n\
            {prefix} PANIC:  could not write to file \"pg_wal/secret\": No space left on device\n\
            {prefix} ERROR:  out of memory\n\
            {prefix} ERROR:  cannot interpret arbitrary SQL\n",
            "sensitive".repeat(65536)
        );
        for chunk in data.as_bytes().chunks(17) {
            errors.write_all(chunk).unwrap();
            assert!(errors.line.len() <= 2048);
        }
        assert_eq!(errors.first, Some(ServerError::DataFull));
        assert_eq!(
            errors.counts,
            BTreeMap::from([
                (ServerError::DataFull, 2),
                (ServerError::ConnectionsFull, 3),
                (ServerError::OutOfMemory, 1),
                (ServerError::Other, 2),
            ])
        );
        assert!(filesystem("dev 0 0 0 0% /").is_none());
        assert!(filesystem("dev 100 200 300 90% /").is_none());
        assert!(filesystem("dev 18446744073709551615 0 0 0% /").is_none());
    }
}
