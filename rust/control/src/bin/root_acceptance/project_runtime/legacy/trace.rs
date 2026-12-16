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

fn stopped(tid: libc::pid_t, deadline: Instant) -> Result<(), String> {
    while Instant::now() < deadline {
        let mut status = 0;
        let result = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
        if result == tid {
            ensure!(
                libc::WIFSTOPPED(status),
                "candidate thread exited before checkpoint"
            );
            return Ok(());
        }
        ensure!(result == 0, "cannot wait for candidate thread stop");
        thread::sleep(Duration::from_millis(1));
    }
    Err("candidate thread did not reach ptrace stop".into())
}

pub(super) fn interrupt_after_backing(
    world: &World,
    pid: u32,
    saved_backing: &Path,
    saved_shortcut: &Path,
    params: Value,
) -> Result<(), String> {
    ensure!(
        daemon_pid(world)? == pid && absent(saved_backing) && absent(saved_shortcut),
        "invalid isolated interruption target"
    );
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
    let options = libc::PTRACE_O_TRACESYSGOOD | libc::PTRACE_O_TRACECLONE | libc::PTRACE_O_EXITKILL;
    // Repeat while all known threads are stopped, so a pre-existing worker
    // cannot escape observation by cloning while initial attachment proceeds.
    let attach_deadline = Instant::now() + Duration::from_secs(5);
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
            ptrace(libc::PTRACE_SEIZE, tid, options as usize)?;
            traced.tids.insert(tid);
            ptrace(libc::PTRACE_INTERRUPT, tid, 0)?;
            stopped(tid, attach_deadline)?;
            added = true;
        }
        if !added {
            break;
        }
    }
    for &tid in &traced.tids {
        ptrace(libc::PTRACE_SYSCALL, tid, 0)?;
    }
    // Use the harness's real non-root request helper, with an explicit child
    // deadline here so a failed checkpoint cannot inherit its 900-second wait.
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
    let mut bytes = serde_json::to_vec(&request("deployment.remove", params, "other", None))
        .map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if let Err(error) = client
        .stdin
        .take()
        .ok_or("request helper stdin missing")?
        .write_all(&bytes)
    {
        let _ = client.kill();
        let _ = client.wait();
        return Err(error.to_string());
    }
    let observed = (|| {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut renaming = BTreeSet::new();
        while Instant::now() < deadline {
            ensure!(
                client.try_wait().map_err(|e| e.to_string())?.is_none(),
                "legacy API returned before the backing rename checkpoint"
            );
            for tid in traced.tids.clone() {
                let mut status = 0;
                let result =
                    unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
                if result == 0 {
                    continue;
                }
                ensure!(
                    result == tid && libc::WIFSTOPPED(status),
                    "traced daemon thread exited unexpectedly"
                );
                let signal = libc::WSTOPSIG(status);
                if status >> 16 == libc::PTRACE_EVENT_CLONE {
                    let mut child: libc::c_ulong = 0;
                    ensure!(
                        unsafe { libc::ptrace(libc::PTRACE_GETEVENTMSG, tid, 0, &mut child) } != -1,
                        "cannot identify candidate clone event"
                    );
                    traced.tids.insert(child as libc::pid_t);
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
                    if info.op == 1 {
                        if info.data[0] == libc::SYS_renameat2 as u64 {
                            renaming.insert(tid);
                        } else {
                            renaming.remove(&tid);
                        }
                    } else if info.op == 2
                        && renaming.remove(&tid)
                        && info.data[0] == 0
                        && !absent(saved_backing)
                    {
                        ensure!(absent(saved_shortcut), "checkpoint missed the first rename");
                        // This thread is still at syscall exit: its next
                        // userspace instruction and second rename cannot run.
                        return Ok(());
                    }
                }
                let deliver = if signal == libc::SIGTRAP
                    || signal == libc::SIGSTOP
                    || signal == (libc::SIGTRAP | 0x80)
                {
                    0
                } else {
                    signal
                };
                ptrace(libc::PTRACE_SYSCALL, tid, deliver as usize)?;
            }
            thread::sleep(Duration::from_micros(50));
        }
        Err("legacy removal never reached the actual backing rename checkpoint".into())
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
    if let Err(error) = observed {
        let code = serde_json::from_slice::<Value>(&output.stdout)
            .ok()
            .and_then(|response| error_code(&response).map(str::to_owned));
        return Err(format!("{error}; API error code={code:?}"));
    }
    if output.status.success() {
        let response: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        ensure!(
            error_code(&response).is_some(),
            "interrupted removal unexpectedly returned success"
        );
    }
    Ok(())
}
