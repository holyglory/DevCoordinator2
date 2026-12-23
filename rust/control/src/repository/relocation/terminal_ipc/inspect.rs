//! Read-only kernel observations. A missing observation never grants a proof.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

const READ_LIMIT: u64 = 16 * 1024 * 1024;
const HANDLE_LIMIT: usize = 2_000_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnixSocket {
    inode: u64,
    vfs: Option<(u32, u32)>,
    name: Option<Vec<u8>>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamespaceSockets {
    unix: Vec<UnixSocket>,
    other: BTreeSet<u64>,
}

fn unavailable() -> ProtocolError {
    blocked("complete terminal runtime IPC process or namespace inspection is unavailable")
}

fn read(path: &Path) -> Result<Option<String>, ProtocolError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(unavailable()),
    };
    let mut text = String::new();
    match file.take(READ_LIMIT + 1).read_to_string(&mut text) {
        Ok(_) if text.len() as u64 <= READ_LIMIT => Ok(Some(text)),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        _ => Err(unavailable()),
    }
}

fn namespace(
    path: &Path,
    observed: &mut BTreeMap<(u64, u64), File>,
) -> Result<bool, ProtocolError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(false);
        }
        Err(_) => return Err(unavailable()),
    };
    let m = file.metadata().map_err(|_| unavailable())?;
    observed.entry((m.dev(), m.ino())).or_insert(file);
    Ok(true)
}

fn kernel_device(device: u64) -> Result<u32, ProtocolError> {
    let major = libc::major(device);
    let minor = libc::minor(device);
    if major > 0xfff || minor > 0xfffff {
        return Err(unavailable());
    }
    // unix_diag_vfs exports the kernel's s_dev directly, not userspace's
    // new_encode_dev representation: net/unix/diag.c and linux/kdev_t.h.
    Ok((major << 20) | minor)
}

fn socket_namespace(
    path: &Path,
    files: &BTreeSet<(u64, u64)>,
) -> Result<Option<(File, File)>, ProtocolError> {
    let fd = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<libc::c_int>().ok())
        .ok_or_else(unavailable)?;
    let pid = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<libc::pid_t>().ok())
        .ok_or_else(unavailable)?;
    // SAFETY: these read-only syscalls return new, independently owned,
    // close-on-exec descriptors. They neither consume socket data nor change
    // the process or socket. pidfd_getfd enforces the kernel ptrace boundary.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if raw < 0 {
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(unavailable());
    }
    let process = unsafe { File::from_raw_fd(raw as libc::c_int) };
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), fd, 0) };
    if raw < 0 {
        if matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH | libc::EBADF)
        ) {
            return Ok(None);
        }
        return Err(unavailable());
    }
    let socket = unsafe { File::from_raw_fd(raw as libc::c_int) };
    let metadata = socket.metadata().map_err(|_| unavailable())?;
    if files.contains(&(metadata.dev(), metadata.ino())) {
        return Err(blocked(
            "an open descriptor or deleted alias still uses terminal runtime IPC",
        ));
    }
    // A descriptor slot may have been closed and reused while unrelated host
    // processes run. Inspect the pinned current object, including a newly
    // opened FIFO, instead of treating the old slot as a stable identity.
    if metadata.mode() & libc::S_IFMT != libc::S_IFSOCK {
        return Ok(None);
    }
    let mut domain: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&domain) as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            &mut domain as *mut _ as *mut libc::c_void,
            &mut length,
        )
    } != 0
        || length as usize != std::mem::size_of_val(&domain)
    {
        return Err(unavailable());
    }
    if domain != libc::AF_UNIX {
        return Ok(None);
    }
    // SIOCGSKNS obtains the socket's own namespace, even if its creator has
    // exited and its only remaining reference is in another namespace.
    let raw = unsafe { libc::ioctl(socket.as_raw_fd(), 0x894c) };
    if raw < 0 {
        return Err(unavailable());
    }
    let namespace = unsafe { File::from_raw_fd(raw) };
    Ok(Some((namespace, socket)))
}

pub(super) fn ensure(
    source: &Path,
    entries: &[Entry],
    deadline: std::time::Instant,
) -> Result<(), ProtocolError> {
    ensure_with_missing(source, entries, deadline, &BTreeSet::new())
}

fn deadline_error() -> ProtocolError {
    blocked("terminal runtime IPC inspection exceeded the relocation review deadline")
}

pub(super) fn ensure_with_missing(
    source: &Path,
    entries: &[Entry],
    deadline: std::time::Instant,
    missing_socket_names: &BTreeSet<Vec<u8>>,
) -> Result<(), ProtocolError> {
    if std::time::Instant::now() >= deadline {
        return Err(deadline_error());
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err(unavailable());
    }
    super::super::copy_transfer::safety::ensure_terminal_ipc_mounts_until(source, deadline)?;
    ensure_processes(
        Path::new("/proc"),
        entries,
        deadline,
        missing_socket_names,
        &mut crate::process_stat::ExitChecks::new(Some(deadline)),
    )
}

fn ensure_processes(
    proc_root: &Path,
    entries: &[Entry],
    deadline: std::time::Instant,
    missing_socket_names: &BTreeSet<Vec<u8>>,
    checks: &mut crate::process_stat::ExitChecks,
) -> Result<(), ProtocolError> {
    let incomplete = |_| {
        if std::time::Instant::now() >= deadline {
            deadline_error()
        } else {
            unavailable()
        }
    };
    checks.scan_as(incomplete, |exits| {
        inspect_processes(proc_root, entries, deadline, missing_socket_names, exits)
    })
}

fn inspect_processes(
    proc_root: &Path,
    entries: &[Entry],
    deadline: std::time::Instant,
    missing_socket_names: &BTreeSet<Vec<u8>>,
    exits: &mut crate::process_stat::ProcessScan<'_>,
) -> Result<(), ProtocolError> {
    let within_budget = || {
        if std::time::Instant::now() < deadline {
            Ok(())
        } else {
            Err(deadline_error())
        }
    };
    within_budget()?;
    let producers = entries
        .iter()
        .map(|entry| (entry.pid, entry.ticks))
        .collect::<BTreeSet<_>>();
    let files = entries
        .iter()
        .map(|entry| (entry.metadata[0] as u64, entry.metadata[1] as u64))
        .collect::<BTreeSet<_>>();
    let socket_files = entries
        .iter()
        .filter(|entry| (entry.metadata[2] as u32 & libc::S_IFMT) == libc::S_IFSOCK)
        .map(|entry| {
            Ok((
                kernel_device(entry.metadata[0] as u64)?,
                u32::try_from(entry.metadata[1]).map_err(|_| unavailable())?,
            ))
        })
        .collect::<Result<BTreeSet<_>, ProtocolError>>()?;
    let mut namespaces = BTreeMap::new();
    let mut sockets = Vec::new();
    let mut socket_owners = Vec::new();
    let mut handled = 0usize;
    'process: for row in std::fs::read_dir(proc_root).map_err(|_| unavailable())? {
        within_budget()?;
        let row = row.map_err(|_| unavailable())?;
        let Some(pid) = row.file_name().to_str().and_then(|v| v.parse::<u32>().ok()) else {
            continue;
        };
        let root = row.path();
        let Some(ticks) = exits.live_start_ticks(&root, pid)? else {
            continue;
        };
        let Some(status) = read(&root.join("status"))? else {
            exits.confirm_exit(&root, pid, Some(ticks))?;
            continue;
        };
        let ids = status
            .lines()
            .find_map(|line| line.strip_prefix("NSpid:"))
            .map(|line| {
                line.split_whitespace()
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        if ids.first() != Some(&pid) || ids.contains(&0) {
            return Err(unavailable());
        }
        if ids.into_iter().any(|id| producers.contains(&(id, ticks))) {
            return Err(blocked("terminal runtime IPC producer is still active"));
        }
        if !namespace(&root.join("ns/net"), &mut namespaces)? {
            exits.confirm_exit(&root, pid, Some(ticks))?;
            continue;
        }
        if pid == std::process::id() {
            continue;
        }
        let before = sockets.len();
        let fds = match std::fs::read_dir(root.join("fd")) {
            Ok(fds) => fds,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                exits.confirm_exit(&root, pid, Some(ticks))?;
                continue;
            }
            Err(_) => return Err(unavailable()),
        };
        for fd in fds {
            within_budget()?;
            let fd = match fd {
                Ok(fd) => fd,
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                    exits.confirm_exit(&root, pid, Some(ticks))?;
                    continue 'process;
                }
                Err(_) => return Err(unavailable()),
            };
            handled += 1;
            if handled > HANDLE_LIMIT {
                return Err(unavailable());
            }
            let path = fd.path();
            let metadata = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ESRCH)
                        || e.kind() == std::io::ErrorKind::InvalidInput =>
                {
                    continue;
                }
                Err(_) => return Err(unavailable()),
            };
            if files.contains(&(metadata.dev(), metadata.ino())) {
                return Err(blocked(
                    "an open descriptor or deleted alias still uses terminal runtime IPC",
                ));
            }
            if metadata.mode() & libc::S_IFMT == libc::S_IFSOCK {
                sockets.push((path.clone(), metadata.dev(), metadata.ino()));
            }
            match std::fs::read_link(&path) {
                Ok(name)
                    if metadata.mode() & libc::S_IFMT == libc::S_IFIFO && {
                        let bytes = name.as_os_str().as_bytes();
                        missing_socket_names.contains(bytes)
                            || bytes
                                .strip_suffix(b" (deleted)")
                                .is_some_and(|p| missing_socket_names.contains(p))
                    } =>
                {
                    return Err(blocked(
                        "an open descriptor still uses the missing terminal FIFO peer",
                    ));
                }
                Ok(name) if name.as_os_str().as_bytes().starts_with(b"net:[") => {
                    namespace(&path, &mut namespaces)?;
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ESRCH) => {}
                Err(_) => return Err(unavailable()),
            }
        }
        exits.finish_inspection(&root, pid, ticks)?;
        if before != sockets.len() {
            socket_owners.push((root, pid, ticks));
        }
    }
    if namespaces.len() > 1024 {
        return Err(unavailable());
    }
    let own = File::open("/proc/self/ns/net").map_err(|_| unavailable())?;
    let own = own.metadata().map_err(|_| unavailable())?;
    let mut known = BTreeSet::new();
    for (identity, file) in namespaces {
        within_budget()?;
        let dump = if identity == (own.dev(), own.ino()) {
            snapshot_namespace()?
        } else {
            inspect_namespace(&file)?
        };
        for socket in dump.unix {
            if socket
                .name
                .as_ref()
                .is_some_and(|name| missing_socket_names.contains(name))
            {
                return Err(blocked(
                    "a live UNIX listener still owns an absent terminal diagnostic path",
                ));
            }
            if socket.vfs.is_some_and(|vfs| socket_files.contains(&vfs)) {
                return Err(blocked(
                    "a UNIX socket in a network namespace still uses terminal runtime IPC",
                ));
            }
            known.insert(socket.inode);
        }
        known.extend(dump.other);
    }
    // Unbound Internet sockets are absent from /proc network tables. Classify
    // an unobserved descriptor through the kernel instead of rejecting that
    // unrelated socket or assuming it belongs to a process's current netns.
    let mut extra_namespaces = BTreeMap::new();
    let mut pins = Vec::new();
    let mut pinned_unix = BTreeSet::new();
    for (path, device, inode) in sockets {
        within_budget()?;
        match std::fs::metadata(&path) {
            Ok(now) => {
                if files.contains(&(now.dev(), now.ino())) {
                    return Err(blocked(
                        "an open descriptor or deleted alias still uses terminal runtime IPC",
                    ));
                }
                if now.mode() & libc::S_IFMT != libc::S_IFSOCK
                    || ((now.dev(), now.ino()) == (device, inode) && known.contains(&inode))
                {
                    continue;
                }
                if let Some((namespace, socket)) = socket_namespace(&path, &files)? {
                    let m = namespace.metadata().map_err(|_| unavailable())?;
                    extra_namespaces
                        .entry((m.dev(), m.ino()))
                        .or_insert(namespace);
                    pinned_unix.insert(socket.metadata().map_err(|_| unavailable())?.ino());
                    pins.push(socket);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ESRCH) => {}
            Err(_) => return Err(unavailable()),
        }
    }
    // Socket classification above can revisit owner paths after the first
    // scan. Recheck each identity once, including a leader which now has
    // no visible descriptors but whose worker is still alive.
    for (root, pid, ticks) in socket_owners {
        exits.finish_inspection(&root, pid, ticks)?;
    }
    if extra_namespaces.len() > 1024 {
        return Err(unavailable());
    }
    for (_, file) in extra_namespaces {
        within_budget()?;
        for socket in inspect_namespace(&file)?.unix {
            if socket
                .name
                .as_ref()
                .is_some_and(|name| missing_socket_names.contains(name))
            {
                return Err(blocked(
                    "a retained-namespace UNIX listener still owns an absent terminal diagnostic path",
                ));
            }
            if socket.vfs.is_some_and(|vfs| socket_files.contains(&vfs)) {
                return Err(blocked(
                    "a UNIX socket in a retained network namespace still uses terminal runtime IPC",
                ));
            }
            known.insert(socket.inode);
        }
    }
    if pinned_unix.iter().any(|inode| !known.contains(inode)) {
        return Err(unavailable());
    }
    within_budget()?;
    Ok(())
}

fn inspect_namespace(namespace: &File) -> Result<NamespaceSockets, ProtocolError> {
    let descriptor = namespace.as_raw_fd();
    #[cfg(not(test))]
    let daemon = std::env::current_exe().map_err(|_| unavailable())?;
    // The Rust test harness does not implement the daemon's private command.
    // The isolated native fixture stages the candidate beside its executor.
    #[cfg(test)]
    let daemon = crate::test_lifecycle::default_executor_path().with_file_name("devcoordinator2");
    let mut child = Command::new(daemon);
    child
        .arg("--internal-terminal-ipc-unix-dump")
        .env_clear()
        .env("PATH", EXEC_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the post-fork child performs only this fixed async-signal-safe
    // syscall before exec. The calling daemon's namespace is never changed.
    unsafe {
        child.pre_exec(move || {
            if libc::setns(descriptor, libc::CLONE_NEWNET) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = run_command_with_limit(child, Duration::from_secs(15), Some(16 * 1024 * 1024))
        .map_err(|_| unavailable())?;
    if !output.status.success() {
        return Err(unavailable());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| unavailable())
}

pub(crate) fn dump_current_namespace() -> Result<serde_json::Value, ProtocolError> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(unavailable());
    }
    serde_json::to_value(snapshot_namespace()?).map_err(|_| unavailable())
}

fn snapshot_namespace() -> Result<NamespaceSockets, ProtocolError> {
    let unix = unix_vfs()?;
    let mut other = BTreeSet::new();
    for name in [
        "tcp", "tcp6", "udp", "udp6", "udplite", "udplite6", "raw", "raw6", "icmp", "icmp6",
        "packet", "netlink",
    ] {
        let Some(text) = read(&Path::new("/proc/self/net").join(name))? else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.is_empty() {
                continue;
            }
            let raw = if matches!(name, "packet" | "netlink") {
                fields.last()
            } else {
                fields.get(9)
            }
            .ok_or_else(unavailable)?;
            let inode = raw.parse::<u64>().map_err(|_| unavailable())?;
            if inode != 0 {
                other.insert(inode);
            }
        }
    }
    Ok(NamespaceSockets { unix, other })
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, ProtocolError> {
    Ok(u16::from_ne_bytes(
        data.get(at..at + 2)
            .ok_or_else(unavailable)?
            .try_into()
            .map_err(|_| unavailable())?,
    ))
}
fn u32_at(data: &[u8], at: usize) -> Result<u32, ProtocolError> {
    Ok(u32::from_ne_bytes(
        data.get(at..at + 4)
            .ok_or_else(unavailable)?
            .try_into()
            .map_err(|_| unavailable())?,
    ))
}

fn unix_vfs() -> Result<Vec<UnixSocket>, ProtocolError> {
    // Linux UAPI: SOCK_DIAG_BY_FAMILY + unix_diag_req, requesting exact VFS
    // identities instead of trusting pathname strings, symlinks or old aliases.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(unavailable());
    }
    // SAFETY: raw is a new owned socket and sockaddr_nl is a zeroable UAPI POD.
    let socket = unsafe { File::from_raw_fd(raw) };
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as u16;
    let timeout = libc::timeval {
        tv_sec: 5,
        tv_usec: 0,
    };
    if unsafe {
        libc::setsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of_val(&timeout) as libc::socklen_t,
        )
    } != 0
    {
        return Err(unavailable());
    }
    if unsafe {
        libc::bind(
            raw,
            &address as *const _ as *const libc::sockaddr,
            std::mem::size_of_val(&address) as libc::socklen_t,
        )
    } != 0
    {
        return Err(unavailable());
    }
    let mut request = [0u8; 40];
    request[0..4].copy_from_slice(&40u32.to_ne_bytes());
    request[4..6].copy_from_slice(&20u16.to_ne_bytes());
    request[6..8].copy_from_slice(&0x301u16.to_ne_bytes());
    request[8..12].copy_from_slice(&1u32.to_ne_bytes());
    request[16] = libc::AF_UNIX as u8;
    request[20..24].copy_from_slice(&u32::MAX.to_ne_bytes());
    // UDIAG_SHOW_NAME | UDIAG_SHOW_VFS. Names are only additional negative
    // evidence for v8's explicitly absent diagnostic endpoints; v6 continues
    // to decide ownership by its original exact VFS inode identities.
    request[28..32].copy_from_slice(&3u32.to_ne_bytes());
    request[32..40].fill(0xff);
    if unsafe {
        libc::sendto(
            raw,
            request.as_ptr() as *const libc::c_void,
            request.len(),
            0,
            &address as *const _ as *const libc::sockaddr,
            std::mem::size_of_val(&address) as libc::socklen_t,
        )
    } != request.len() as isize
    {
        return Err(unavailable());
    }
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0usize;
    let mut result = Vec::new();
    loop {
        let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut sender_length = std::mem::size_of_val(&sender) as libc::socklen_t;
        let count = unsafe {
            libc::recvfrom(
                socket.as_raw_fd(),
                buffer.as_mut_ptr() as *mut libc::c_void,
                buffer.len(),
                libc::MSG_TRUNC,
                &mut sender as *mut _ as *mut libc::sockaddr,
                &mut sender_length,
            )
        };
        if count <= 0
            || count as usize > buffer.len()
            || sender.nl_pid != 0
            || sender.nl_groups != 0
            || sender_length as usize != std::mem::size_of_val(&sender)
        {
            return Err(unavailable());
        }
        let data = &buffer[..count as usize];
        total += data.len();
        if total > 16 * 1024 * 1024 {
            return Err(unavailable());
        }
        let mut at = 0usize;
        while at < data.len() {
            let length = u32_at(data, at)? as usize;
            let kind = u16_at(data, at + 4)?;
            let flags = u16_at(data, at + 6)?;
            if length < 16
                || at + length > data.len()
                || u32_at(data, at + 8)? != 1
                || flags & 0x10 != 0
            {
                return Err(unavailable());
            }
            let message = &data[at + 16..at + length];
            if kind == 3 {
                if !message.is_empty() && (message.len() < 4 || u32_at(message, 0)? != 0) {
                    return Err(unavailable());
                }
                return Ok(result);
            }
            if kind == 2 {
                return Err(unavailable());
            }
            if kind != 20 || message.len() < 16 || message[0] != libc::AF_UNIX as u8 {
                return Err(unavailable());
            }
            let mut entry = UnixSocket {
                inode: u64::from(u32_at(message, 4)?),
                vfs: None,
                name: None,
            };
            let mut offset = 16usize;
            while offset < message.len() {
                let size = u16_at(message, offset)? as usize;
                let attribute = u16_at(message, offset + 2)? & 0x3fff;
                if size < 4 || offset + size > message.len() {
                    return Err(unavailable());
                }
                if attribute == 0 {
                    let value = &message[offset + 4..offset + size];
                    if value.len() > 108 {
                        return Err(unavailable());
                    }
                    let value = if value.first() == Some(&0) {
                        value
                    } else {
                        value.strip_suffix(&[0]).unwrap_or(value)
                    };
                    entry.name = Some(value.to_vec());
                } else if attribute == 1 {
                    if size != 12 {
                        return Err(unavailable());
                    }
                    entry.vfs = Some((u32_at(message, offset + 8)?, u32_at(message, offset + 4)?));
                }
                offset += (size + 3) & !3;
            }
            result.push(entry);
            at += (length + 3) & !3;
        }
    }
}

#[test]
fn terminal_ipc_stays_protected_when_the_leader_exits() {
    use crate::storage::native::process_tests::{fixture_pid, leader_view};
    let temp = tempfile::tempdir().unwrap();
    let producer = [Entry {
        name: String::new(),
        pid: fixture_pid(),
        ticks: 42,
        metadata: [0; 11],
    }];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let inspect = || {
        ensure_processes(
            temp.path(),
            &producer,
            deadline,
            &BTreeSet::new(),
            &mut crate::process_stat::ExitChecks::brief(),
        )
    };
    leader_view(temp.path(), "Z", 2);
    let held = inspect();
    leader_view(temp.path(), "Z", 1);
    assert!(inspect().is_ok());
    assert_eq!(held.unwrap_err().message, unavailable().message);
    let task = leader_view(temp.path(), "S", 2);
    std::fs::write(task.join("status"), format!("NSpid:\t{}\n", fixture_pid())).unwrap();
    assert_eq!(
        inspect().unwrap_err().message,
        "terminal runtime IPC producer is still active"
    );
    // A live non-producer whose network namespace cannot be observed still
    // prevents a complete inspection. An expired review cannot continue.
    assert_eq!(
        ensure_processes(
            temp.path(),
            &[],
            deadline,
            &BTreeSet::new(),
            &mut crate::process_stat::ExitChecks::brief()
        )
        .unwrap_err()
        .message,
        unavailable().message
    );
    assert_eq!(
        ensure_processes(
            temp.path(),
            &[],
            std::time::Instant::now(),
            &BTreeSet::new(),
            &mut crate::process_stat::ExitChecks::brief()
        )
        .unwrap_err()
        .message,
        deadline_error().message
    );
}
