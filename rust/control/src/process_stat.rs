//! Linux process identity and exit evidence for file and namespace inspections.

use devcoordinator2_api::{ErrorCode, ProtocolError};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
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

// A process can release its namespace before its final state is visible.
// Continue the rest of the inspection while its last workers shut down.
// One wait allowance covers the entire group and repeated alias passes.
pub(crate) struct ExitChecks {
    remaining: Duration,
    deadline: Option<Instant>,
}

struct Pending {
    root: PathBuf,
    pid: u32,
    start: u64,
}

impl Pending {
    fn gone(&self) -> Result<bool, ProtocolError> {
        Ok(matches!(
            observe(&self.root, self.pid, Some(self.start))?,
            Observation::Gone
        ))
    }

    fn exit_event(&self) -> Option<OwnedFd> {
        #[cfg(target_os = "linux")]
        {
            use rustix::process::{Pid, PidfdFlags, pidfd_open};
            let pid = Pid::from_raw(i32::try_from(self.pid).ok()?)?;
            // Watch the entire thread group, not just its leader.
            pidfd_open(pid, PidfdFlags::empty()).ok()
        }
        #[cfg(not(target_os = "linux"))]
        None
    }
}

fn wait_for_exits(events: &[OwnedFd], until: Instant) -> Result<(), ProtocolError> {
    let mut watches = events
        .iter()
        .map(|event| libc::pollfd {
            fd: event.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect::<Vec<_>>();
    while !watches.is_empty() {
        let remaining = until - checked_now(Some(until))?;
        // SAFETY: events keeps every descriptor open. The mutable slice
        // contains one initialized pollfd per outstanding process.
        let ready = unsafe {
            libc::poll(
                watches.as_mut_ptr(),
                watches.len() as libc::nfds_t,
                remaining.as_millis().max(1) as i32,
            )
        };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(unavailable("process exit wait failed"));
        }
        if watches
            .iter()
            .any(|watch| watch.revents & !(libc::POLLIN | libc::POLLHUP) != 0)
        {
            return Err(unavailable("process exit notification unavailable"));
        }
        watches.retain(|watch| watch.revents == 0);
    }
    Ok(())
}

// Only ExitChecks can construct this scope. A skipped leader with an
// unresolved exit cannot silently become a successful inspection.
pub(crate) struct ProcessScan<'a> {
    pending: Vec<Pending>,
    deadline: Option<Instant>,
    incomplete: &'a dyn Fn(ProtocolError) -> ProtocolError,
}

fn checked_now(deadline: Option<Instant>) -> Result<Instant, ProtocolError> {
    let now = Instant::now();
    if deadline.is_some_and(|end| now >= end) {
        return Err(unavailable(
            "process inspection exceeded its review deadline",
        ));
    }
    Ok(now)
}

impl ExitChecks {
    pub(crate) fn new(deadline: Option<Instant>) -> Self {
        Self {
            remaining: Duration::from_secs(2),
            deadline,
        }
    }

    #[cfg(test)]
    pub(crate) fn brief() -> Self {
        Self {
            remaining: Duration::from_millis(25),
            deadline: None,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn scan<T>(
        &mut self,
        inspect: impl FnOnce(&mut ProcessScan<'_>) -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        self.scan_as(std::convert::identity, inspect)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn scan_as<T>(
        &mut self,
        incomplete: impl Fn(ProtocolError) -> ProtocolError,
        inspect: impl FnOnce(&mut ProcessScan<'_>) -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        self.run(incomplete, inspect, |_| false)
    }

    // A positive reference is already a refusal. Do not lose that evidence
    // or make a known active user wait for unrelated workers to exit.
    pub(crate) fn any_reference(
        &mut self,
        incomplete: impl Fn(ProtocolError) -> ProtocolError,
        inspect: impl FnOnce(&mut ProcessScan<'_>) -> Result<bool, ProtocolError>,
    ) -> Result<bool, ProtocolError> {
        self.run(incomplete, inspect, |active| *active)
    }

    fn run<T>(
        &mut self,
        incomplete: impl Fn(ProtocolError) -> ProtocolError,
        inspect: impl FnOnce(&mut ProcessScan<'_>) -> Result<T, ProtocolError>,
        held: impl FnOnce(&T) -> bool,
    ) -> Result<T, ProtocolError> {
        let mut scan = ProcessScan {
            pending: Vec::new(),
            deadline: self.deadline,
            incomplete: &incomplete,
        };
        let result = inspect(&mut scan)?;
        if !held(&result) {
            self.settle(scan.pending).map_err(incomplete)?;
        }
        Ok(result)
    }

    fn settle(&mut self, pending: Vec<Pending>) -> Result<(), ProtocolError> {
        let began = checked_now(self.deadline)?;
        if pending.is_empty() {
            return Ok(());
        }
        let allowance = std::mem::take(&mut self.remaining);
        let until = began + allowance;
        let until = self.deadline.map_or(until, |end| end.min(until));
        let mut events = Vec::new();
        for item in &pending {
            checked_now(Some(until))?;
            // Subscribe before checking again. A group can already have
            // disappeared or its PID may have been reused during the scan.
            let event = item.exit_event();
            if !item.gone()? {
                events.push(event.ok_or_else(|| unavailable("process exit watch unavailable"))?);
            }
        }
        wait_for_exits(&events, until)?;
        // Notification is only a wakeup. Verify every original identity
        // and the caller's deadline before accepting the inspection.
        for item in &pending {
            checked_now(Some(until))?;
            if !item.gone()? {
                return Err(unavailable(
                    "could not confirm process exit during inspection",
                ));
            }
        }
        self.remaining = allowance.saturating_sub(checked_now(Some(until))? - began);
        Ok(())
    }
}

impl ProcessScan<'_> {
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

    fn inspect(
        &mut self,
        root: &Path,
        pid: u32,
        previous: Option<u64>,
        require_exit: bool,
    ) -> Result<Option<u64>, ProtocolError> {
        // A PID seen again during socket inspection must still identify
        // the same group, even if its new observation looks terminal.
        let prior = self.pending.iter().find(|item| item.pid == pid);
        if prior.is_some_and(|item| {
            item.root != root || previous.is_some_and(|start| start != item.start)
        }) {
            return Err((self.incomplete)(unavailable(
                "process identity changed during inspection",
            )));
        }
        let previous = previous.or_else(|| prior.map(|item| item.start));
        checked_now(self.deadline).map_err(self.incomplete)?;
        let observation = observe(root, pid, previous).map_err(self.incomplete)?;
        checked_now(self.deadline).map_err(self.incomplete)?;
        let start = match observation {
            Observation::Gone => return Ok(None),
            Observation::Live(start) if !require_exit => return Ok(Some(start)),
            Observation::Live(start) | Observation::Incomplete(start) => start,
        };
        if prior.is_none() {
            if self.pending.len() >= 128 {
                return Err((self.incomplete)(unavailable(
                    "too many pending process exits during inspection",
                )));
            }
            self.pending.push(Pending {
                root: root.to_owned(),
                pid,
                start,
            });
        }
        Ok(None)
    }
}
