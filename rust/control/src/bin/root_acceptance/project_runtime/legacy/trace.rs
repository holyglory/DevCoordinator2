//! Test-only kernel checkpoint: no daemon API, environment hook or mock.
use super::*;
use std::os::fd::FromRawFd;

// Linux PTRACE_GET_SYSCALL_INFO ABI, independent of CPU register layout.
const GET_SYSCALL_INFO: libc::c_uint = 0x420e;
#[repr(C)]
#[derive(Default)]
struct SyscallInfo {
    op: u8,
    padding: [u8; 3],
    arch: u32,
    instruction_pointer: u64,
    stack_pointer: u64,
    data: [u64; 8],
}

struct Traced {
    process: File,
    tids: BTreeSet<libc::pid_t>,
}

impl Drop for Traced {
    fn drop(&mut self) {
        // Every traced PID came from this marker-verified candidate's task
        // directory or its kernel clone event. Never use a host-wide waitpid.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.process.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.tids.is_empty() && Instant::now() < deadline {
            for tid in self.tids.clone() {
                let mut status = 0;
                let result =
                    unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
                if result == tid && libc::WIFSTOPPED(status) {
                    // A clone can stop between the last observation and
                    // cleanup. Its kernel-owned child must be reaped too.
                    if status >> 16 == libc::PTRACE_EVENT_CLONE
                        && let Ok(child) = clone_tid(tid)
                    {
                        self.tids.insert(child);
                    }
                    unsafe {
                        libc::ptrace(libc::PTRACE_CONT, tid, 0, libc::SIGKILL);
                    }
                } else if result == tid
                    || (result == -1
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
                {
                    self.tids.remove(&tid);
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn ptrace(request: libc::c_uint, tid: libc::pid_t, data: usize) -> Result<(), String> {
    ensure!(
        unsafe { libc::ptrace(request, tid, 0, data) } != -1,
        "isolated daemon ptrace checkpoint unavailable: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn clone_tid(tid: libc::pid_t) -> Result<libc::pid_t, String> {
    let mut child: libc::c_ulong = 0;
    ensure!(
        unsafe { libc::ptrace(libc::PTRACE_GETEVENTMSG, tid, 0, &mut child) } != -1,
        "cannot identify candidate clone event"
    );
    ensure!(
        child > 0 && child <= libc::pid_t::MAX as libc::c_ulong,
        "invalid candidate clone identity"
    );
    Ok(child as libc::pid_t)
}

fn retired(tid: libc::pid_t, pid: u32, status: i32) -> Result<(), String> {
    ensure!(
        tid != pid as libc::pid_t && libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "candidate thread {tid} terminated before checkpoint (wait status {status:#x})"
    );
    Ok(())
}

fn stopped(
    traced: &mut Traced,
    tid: libc::pid_t,
    pid: u32,
    deadline: Instant,
    resume: &mut BTreeMap<libc::pid_t, i32>,
) -> Result<(), String> {
    let mut pending = vec![tid];
    while let Some(tid) = pending.pop() {
        loop {
            ensure!(
                Instant::now() < deadline,
                "candidate thread did not reach ptrace stop"
            );
            let mut status = 0;
            let result = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if result == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            ensure!(
                result == 0 || result == tid,
                "cannot wait for candidate thread {tid} stop: {}",
                std::io::Error::last_os_error()
            );
            if result == 0 {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
                traced.tids.remove(&tid);
                retired(tid, pid, status)?;
                break;
            }
            ensure!(
                libc::WIFSTOPPED(status),
                "unexpected candidate wait status {status:#x}"
            );
            let event = status >> 16;
            ensure!(
                event == 0 || event == libc::PTRACE_EVENT_CLONE || event == libc::PTRACE_EVENT_STOP,
                "unexpected candidate attachment event {event}"
            );
            ensure!(
                event != libc::PTRACE_EVENT_STOP || libc::WSTOPSIG(status) == libc::SIGTRAP,
                "candidate entered a real group stop during attachment"
            );
            if event == libc::PTRACE_EVENT_CLONE {
                let child = clone_tid(tid)?;
                ensure!(
                    traced.tids.len() < 512,
                    "candidate clone exceeded its task bound"
                );
                ensure!(
                    traced.tids.insert(child),
                    "candidate clone was already attached"
                );
                pending.push(child);
            }
            // Preserve a real signal-delivery stop. Only kernel attachment
            // and clone events are synthetic and resume without a signal.
            resume.insert(
                tid,
                if event == 0 {
                    libc::WSTOPSIG(status)
                } else {
                    0
                },
            );
            break;
        }
    }
    Ok(())
}

fn backing_rename(
    tid: libc::pid_t,
    info: &SyscallInfo,
    backing: &Path,
    saved: &Path,
    parent_identity: (u64, u64),
) -> Result<bool, String> {
    // Production uses renameat2 with two basenames relative to the same held
    // parent and RENAME_NOREPLACE. An unrelated rename is never the checkpoint.
    if info.data[0] != libc::SYS_renameat2 as u64
        || info.data[5] != u64::from(libc::RENAME_NOREPLACE)
        || info.data[1] != info.data[3]
    {
        return Ok(false);
    }
    let Ok(fd) = i32::try_from(info.data[1]) else {
        return Ok(false);
    };
    if fd < 0 {
        return Ok(false);
    }
    let descriptor = PathBuf::from(format!("/proc/{tid}/fd/{fd}"));
    if fs::read_link(&descriptor)
        .map_err(|e| e.to_string())?
        .as_path()
        != backing.parent().ok_or("backing parent missing")?
        || identity(&descriptor)? != parent_identity
    {
        return Ok(false);
    }
    for (address, path) in [(info.data[2], backing), (info.data[4], saved)] {
        let name = path
            .file_name()
            .ok_or("rename basename missing")?
            .as_encoded_bytes();
        ensure!(
            name.len() <= 255,
            "rename basename exceeds the fixture bound"
        );
        // Read only the expected basename and its NUL, while this thread is
        // stopped at syscall entry. Stop on the first mismatch, including an
        // earlier NUL; do not read past a shorter unrelated string's mapping.
        for (offset, expected) in name.iter().copied().chain(std::iter::once(0)).enumerate() {
            let address = address
                .checked_add(offset as u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or("candidate rename address overflow")?;
            let mut byte = 0u8;
            let local = libc::iovec {
                iov_base: (&mut byte as *mut u8).cast(),
                iov_len: 1,
            };
            let remote = libc::iovec {
                iov_base: address as *mut libc::c_void,
                iov_len: 1,
            };
            ensure!(
                unsafe { libc::process_vm_readv(tid, &local, 1, &remote, 1, 0) } == 1,
                "cannot inspect candidate rename basename for thread {tid}: {}",
                std::io::Error::last_os_error()
            );
            if byte != expected {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn interrupt_after_backing(
    world: &World,
    pid: u32,
    backing: &Path,
    saved_backing: &Path,
    saved_shortcut: &Path,
    params: Value,
) -> Result<(), String> {
    ensure!(
        daemon_pid(world)? == pid
            && world
                .project_runtime
                .as_ref()
                .is_some_and(|rt| rt.backing.as_path() == backing)
            && backing.parent() == saved_backing.parent()
            && absent(saved_backing)
            && absent(saved_shortcut),
        "invalid isolated interruption target"
    );
    let backing_pin = pin(backing)?;
    let parent_identity = identity(backing.parent().ok_or("backing parent missing")?)?;
    let process = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    ensure!(process >= 0, "candidate pidfd checkpoint unavailable");
    // pidfd pins this process even if it exits; cleanup cannot signal a reused PID.
    let mut traced = Traced {
        process: unsafe { File::from_raw_fd(process as i32) },
        tids: BTreeSet::new(),
    };
    ensure!(
        daemon_pid(world)? == pid,
        "candidate changed while acquiring pidfd"
    );
    let death = traced.process.try_clone().map_err(|e| e.to_string())?;
    let options = libc::PTRACE_O_TRACESYSGOOD | libc::PTRACE_O_TRACECLONE | libc::PTRACE_O_EXITKILL;
    // Repeat while all known threads are stopped, so a pre-existing worker
    // cannot escape observation by cloning while initial attachment proceeds.
    let attach_deadline = Instant::now() + Duration::from_secs(5);
    let mut resume = BTreeMap::new();
    loop {
        ensure!(
            Instant::now() < attach_deadline && traced.tids.len() < 512,
            "candidate task attachment exceeded its bound"
        );
        let mut added = false;
        for entry in fs::read_dir(format!("/proc/{pid}/task")).map_err(|e| e.to_string())? {
            let tid = entry
                .map_err(|e| e.to_string())?
                .file_name()
                .to_string_lossy()
                .parse::<libc::pid_t>()
                .map_err(|e| e.to_string())?;
            if traced.tids.contains(&tid) {
                continue;
            }
            if unsafe { libc::ptrace(libc::PTRACE_SEIZE, tid, 0, options as usize) } == -1 {
                let error = std::io::Error::last_os_error();
                // A task can retire between directory enumeration and seize.
                // ESRCH proves disappearance; other failures remain fatal.
                if tid != pid as libc::pid_t && error.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return Err(format!("cannot seize candidate thread {tid}: {error}"));
            }
            traced.tids.insert(tid);
            if unsafe { libc::ptrace(libc::PTRACE_INTERRUPT, tid, 0, 0) } == -1 {
                let error = std::io::Error::last_os_error();
                ensure!(
                    error.raw_os_error() == Some(libc::ESRCH),
                    "cannot interrupt candidate thread {tid}: {error}"
                );
            }
            stopped(&mut traced, tid, pid, attach_deadline, &mut resume)?;
            added = true;
        }
        if !added {
            break;
        }
    }
    ensure!(
        traced.tids.contains(&(pid as libc::pid_t)) && resume.len() == traced.tids.len(),
        "candidate attachment did not stop every live thread"
    );
    for (tid, signal) in resume {
        ptrace(libc::PTRACE_SYSCALL, tid, signal as usize)?;
    }
    // Use the harness's real non-root request helper, with an explicit child
    // deadline here so a failed checkpoint cannot inherit its 900-second wait.
    let mut bytes = serde_json::to_vec(&request("deployment.remove", params, "other", None))
        .map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    let mut client = Command::new("setpriv")
        .arg(format!("--reuid={}", world.harness.caller_uid))
        .arg(format!("--regid={}", world.harness.caller_gid))
        .args(["--clear-groups", "--"])
        .arg(&world.harness.executable)
        .arg("request")
        .arg("--socket")
        .arg(&world.socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let written = client
        .stdin
        .take()
        .ok_or_else(|| "request helper stdin missing".to_owned())
        .and_then(|mut input| input.write_all(&bytes).map_err(|e| e.to_string()));
    if let Err(error) = written {
        let _ = client.kill();
        let _ = client.wait();
        return Err(error);
    }
    let observed = (|| {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut renaming = BTreeSet::new();
        let mut retired_workers = 0u32;
        while Instant::now() < deadline {
            ensure!(
                client.try_wait().map_err(|e| e.to_string())?.is_none(),
                "legacy API returned before the backing rename checkpoint"
            );
            let mut progressed = false;
            for tid in traced.tids.clone() {
                let mut status = 0;
                let result =
                    unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
                if result == 0 {
                    continue;
                }
                if result == -1
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                }
                ensure!(
                    result == tid,
                    "cannot wait for traced candidate thread {tid}: {}",
                    std::io::Error::last_os_error()
                );
                progressed = true;
                if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
                    traced.tids.remove(&tid);
                    // Tokio may retire idle blocking workers while the real
                    // request is in flight. Only an ordinary non-leader exit
                    // outside the matched rename is harmless. Never resume or
                    // keep waiting on a reaped TID, which the kernel can reuse.
                    retired(tid, pid, status)?;
                    ensure!(
                        !renaming.remove(&tid),
                        "candidate lost the matched rename thread {tid}"
                    );
                    retired_workers += 1;
                    continue;
                }
                ensure!(
                    libc::WIFSTOPPED(status),
                    "unexpected candidate thread {tid} wait status {status:#x}"
                );
                let signal = libc::WSTOPSIG(status);
                let event = status >> 16;
                if event == libc::PTRACE_EVENT_CLONE {
                    let child = clone_tid(tid)?;
                    ensure!(
                        traced.tids.len() < 512,
                        "candidate clone exceeded its task bound"
                    );
                    ensure!(
                        traced.tids.insert(child),
                        "candidate clone was already attached"
                    );
                } else if signal == (libc::SIGTRAP | 0x80) {
                    let mut info = SyscallInfo::default();
                    let size = unsafe {
                        libc::ptrace(
                            GET_SYSCALL_INFO,
                            tid,
                            std::mem::size_of::<SyscallInfo>(),
                            &mut info,
                        )
                    };
                    ensure!(size >= 33, "kernel syscall information unavailable");
                    ensure!(
                        info.op == 1 || info.op == 2,
                        "candidate syscall stop lacks entry/exit information"
                    );
                    if info.op == 1 {
                        ensure!(size >= 80, "kernel syscall entry arguments unavailable");
                        ensure!(
                            !renaming.contains(&tid),
                            "candidate lost the matched rename exit for thread {tid}"
                        );
                        if backing_rename(tid, &info, backing, saved_backing, parent_identity)? {
                            check_pin(&backing_pin, backing)?;
                            renaming.insert(tid);
                        }
                    } else if info.op == 2 && renaming.remove(&tid) {
                        ensure!(
                            info.data[0] == 0 && info.data[1].to_ne_bytes()[0] == 0,
                            "matched backing rename failed (return {})",
                            info.data[0] as i64
                        );
                        ensure!(
                            absent(backing) && !absent(saved_backing) && absent(saved_shortcut),
                            "checkpoint missed the first rename"
                        );
                        check_pin(&backing_pin, saved_backing)?;
                        // This thread is still at syscall exit: its next
                        // userspace instruction and second rename cannot run.
                        return Ok(());
                    }
                }
                ensure!(
                    event == 0
                        || event == libc::PTRACE_EVENT_CLONE
                        || event == libc::PTRACE_EVENT_STOP,
                    "unexpected candidate ptrace event {event} for thread {tid}"
                );
                ensure!(
                    event != libc::PTRACE_EVENT_STOP || signal == libc::SIGTRAP,
                    "candidate entered a real group stop before checkpoint"
                );
                let deliver = if event != 0 || signal == (libc::SIGTRAP | 0x80) {
                    0
                } else {
                    signal
                };
                ptrace(libc::PTRACE_SYSCALL, tid, deliver as usize)?;
            }
            if !progressed {
                thread::sleep(Duration::from_micros(50));
            }
        }
        Err(format!(
            "legacy removal never reached the exact backing rename checkpoint ({retired_workers} workers retired)"
        ))
    })();
    // Always kill/reap the traced candidate and helper, including failed stops.
    drop(traced);
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() >= deadline {
            let _ = client.kill();
            let _ = client.wait();
            return Err("interrupted API request helper did not exit".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = client.wait_with_output().map_err(|e| e.to_string())?;
    let mut death_poll = libc::pollfd {
        fd: death.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let terminated = loop {
        let result = unsafe { libc::poll(&mut death_poll, 1, 0) };
        if result == -1
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            && Instant::now() < deadline
        {
            continue;
        }
        break result == 1 && death_poll.revents & libc::POLLIN != 0;
    };
    if let Err(error) = observed {
        let code = serde_json::from_slice::<Value>(&output.stdout)
            .ok()
            .and_then(|response| error_code(&response).map(str::to_owned));
        return Err(format!("{error}; API error code={code:?}"));
    }
    ensure!(terminated, "interrupted candidate daemon did not exit");
    if output.status.success() {
        let response: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        ensure!(
            error_code(&response).is_some(),
            "interrupted removal unexpectedly returned success"
        );
    }
    Ok(())
}
