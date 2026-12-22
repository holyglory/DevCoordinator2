//! Linux process identity and exit evidence for file and namespace inspections.

use devcoordinator2_api::{ErrorCode, ProtocolError};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) struct ProcessStat<'a> {
    pub(crate) state: &'a str,
    pub(crate) flags: u64,
    pub(crate) threads: u64,
    pub(crate) start: u64,
}

impl<'a> ProcessStat<'a> {
    pub(crate) fn parse(text: &'a str, pid: u32) -> Option<Self> {
        // The parenthesized command can itself contain whitespace and ')'.
        let (head, rest) = text.rsplit_once(") ")?;
        let (id, _) = head.split_once(" (")?;
        if pid == 0 || id.parse::<u32>().ok()? != pid || !rest.is_ascii() {
            return None;
        }
        let mut fields = rest.split_ascii_whitespace();
        let state = match fields.next()? {
            s @ ("Z" | "X" | "x" | "R" | "S" | "D" | "T" | "t" | "K" | "W" | "P" | "I") => s,
            _ => return None,
        };
        // Field 3 is the state. Skip to flags (9), thread count (20)
        // and start time in clock ticks (22) without copying the command.
        Some(Self {
            state,
            flags: fields.nth(5)?.parse().ok()?,
            threads: fields.nth(10)?.parse().ok()?,
            start: fields.nth(1)?.parse().ok()?,
        })
    }

    // This describes only the thread-group leader. A surviving thread
    // may still use the group's descriptors or namespace.
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self.state, "Z" | "X" | "x")
    }

    pub(crate) fn kernel_thread(&self) -> bool {
        self.flags & 0x0020_0000 != 0
    }
}

fn unavailable(reason: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, reason)
}

enum Observation {
    Gone,
    Live(u64),
    Incomplete(u64),
}

fn observe(root: &Path, pid: u32, previous: Option<u64>) -> Result<Observation, ProtocolError> {
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::with_capacity(512);
    let read =
        File::open(root.join("stat")).and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes));
    match read {
        Ok(len) if len as u64 <= LIMIT => {}
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
            // A missing file by itself cannot establish that the task is gone.
            return match std::fs::metadata(root) {
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                    Ok(Observation::Gone)
                }
                _ => Err(unavailable("process lifecycle evidence is incomplete")),
            };
        }
        _ => return Err(unavailable("process lifecycle evidence cannot be read")),
    }
    // comm can contain arbitrary bytes. PID parsing and the ASCII-only tail
    // confine replacement characters to the ignored command.
    let text = String::from_utf8_lossy(&bytes);
    let stat = ProcessStat::parse(&text, pid)
        .ok_or_else(|| unavailable("process lifecycle evidence is invalid"))?;
    if previous.is_some_and(|earlier| earlier != stat.start || stat.kernel_thread()) {
        return Err(unavailable("process identity changed during inspection"));
    }
    // Only the first observation can classify a kernel thread. A terminal
    // leader can have live siblings, and zero threads is inconclusive.
    if stat.kernel_thread() || (stat.is_terminal() && stat.threads == 1) {
        return Ok(Observation::Gone);
    }
    // Even before Z, an exiting leader can already have dropped its file
    // table while another thread retains it. PF_EXITING never proves exit.
    const PF_EXITING: u64 = 0x0000_0004;
    if stat.is_terminal() || stat.threads == 0 || (stat.threads > 1 && stat.flags & PF_EXITING != 0)
    {
        return Ok(Observation::Incomplete(stat.start));
    }
    Ok(Observation::Live(stat.start))
}

// A process may release its namespace just before its final state is visible.
// The last worker may outlive its leader by hundreds of milliseconds on
// a busy host. Share one brief wait across a scan and repeated alias passes,
// always capped by the original deadline. Elapsed time never proves exit.
pub(crate) struct ExitChecks {
    remaining: Duration,
    deadline: Option<Instant>,
}

impl ExitChecks {
    pub(crate) fn new(deadline: Option<Instant>) -> Self {
        Self {
            remaining: Duration::from_millis(500),
            deadline,
        }
    }

    pub(crate) fn live_start_ticks(
        &mut self,
        root: &Path,
        pid: u32,
    ) -> Result<Option<u64>, ProtocolError> {
        self.inspect(root, pid, None, false)
    }

    pub(crate) fn finish_inspection(
        &mut self,
        root: &Path,
        pid: u32,
        start: u64,
    ) -> Result<(), ProtocolError> {
        self.inspect(root, pid, Some(start), false).map(|_| ())
    }

    pub(crate) fn confirm_exit(
        &mut self,
        root: &Path,
        pid: u32,
        previous: Option<u64>,
    ) -> Result<(), ProtocolError> {
        self.inspect(root, pid, previous, true).map(|_| ())
    }

    fn checked_now(&self) -> Result<Instant, ProtocolError> {
        let now = Instant::now();
        if self.deadline.is_some_and(|end| now >= end) {
            return Err(unavailable(
                "process inspection exceeded its review deadline",
            ));
        }
        Ok(now)
    }

    fn inspect(
        &mut self,
        root: &Path,
        pid: u32,
        previous: Option<u64>,
        require_exit: bool,
    ) -> Result<Option<u64>, ProtocolError> {
        self.checked_now()?;
        let observation = observe(root, pid, previous)?;
        let began = self.checked_now()?;
        let start = match observation {
            Observation::Gone => return Ok(None),
            Observation::Live(start) if !require_exit => return Ok(Some(start)),
            Observation::Live(start) | Observation::Incomplete(start) => start,
        };

        // Recheck immediately, then back off for a short teardown interval.
        // Every further observation must refer to the same process, even if
        // we acquired its start ticks only after the missing namespace.
        let until = began + self.remaining;
        let until = self.deadline.map_or(until, |end| end.min(until));
        let mut delay = Duration::from_micros(50);
        while Instant::now() < until {
            let observation = observe(root, pid, Some(start))?;
            let now = Instant::now();
            if now >= until {
                break;
            }
            if matches!(observation, Observation::Gone) {
                self.remaining = self.remaining.saturating_sub(now - began);
                return Ok(None);
            }
            std::thread::sleep(delay.min(until - now));
            delay = (delay * 2).min(Duration::from_millis(10));
        }
        self.remaining = Duration::ZERO;
        Err(unavailable(
            "could not confirm process exit during inspection",
        ))
    }
}
