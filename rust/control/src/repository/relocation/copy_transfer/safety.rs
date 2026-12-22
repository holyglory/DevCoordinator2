//! Identity-based alias inspection supplements the existing path-based guard.
//! Deleted hardlink names and bind-mount names cannot hide an open writer.
use super::*;
use crate::process_stat::{ExitChecks, ProcessScan};
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::time::{Duration, Instant};

fn read(path: &Path) -> Result<Option<String>, ProtocolError> {
    let Some(file) = open_proc(path)? else {
        return Ok(None);
    };
    read_opened(path, &file)
}

fn disappeared(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
}

fn open_proc(path: &Path) -> Result<Option<File>, ProtocolError> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if disappeared(&error) => Ok(None),
        Err(_) => Err(fail(
            "complete copy process or mount inspection is unavailable",
        )),
    }
}

fn read_opened(path: &Path, file: &File) -> Result<Option<String>, ProtocolError> {
    let mut content = String::new();
    if let Err(error) = file.take(16_777_217).read_to_string(&mut content) {
        // An open proc FD remains bound to the original task. Linux returns
        // ESRCH when that task exits between open and read; no live process
        // was left uninspected. Permission and other errors still fail closed.
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        let kind = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| matches!(*name, "stat" | "maps" | "mountinfo"))
            .unwrap_or("unknown");
        return Err(
            fail("copy process or mount evidence cannot be read").with_detail(format!(
                "kernel_file={kind}; io_kind={:?}; os_error={:?}",
                error.kind(),
                error.raw_os_error()
            )),
        );
    }
    if content.len() > 16_777_216 {
        return Err(fail("copy process or mount inspection exceeded its bound"));
    }
    Ok(Some(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount_namespace(
        root: &Path,
        pid: u32,
        previous: Option<u64>,
    ) -> Result<Option<(u64, u64)>, ProtocolError> {
        ExitChecks::brief().scan(|scan| scan.mount_namespace(root, pid, previous))
    }

    // Serve the observation made between namespace teardown and final exit.
    // Install the next observation before delivering EOF on the first read.
    fn transition(status: &Path, first: &str, next: &str, probe: impl FnOnce() -> bool) -> bool {
        use rustix::fs::{CWD, Mode, mkfifoat};
        use std::io::Write;
        std::fs::remove_file(status).unwrap();
        mkfifoat(CWD, status, Mode::RUSR | Mode::WUSR).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut stream = File::options().write(true).open(status).unwrap();
                std::fs::remove_file(status).unwrap();
                std::fs::write(status, next).unwrap();
                stream.write_all(first.as_bytes()).unwrap();
            });
            probe()
        })
    }

    #[test]
    fn a_proc_fd_whose_exact_task_exited_is_not_an_incomplete_live_scan() {
        use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, waitid};

        // Observe the exact interval between the initial stat and the
        // namespace lookup without races against reaping in the test.
        let mut child = std::process::Command::new("/usr/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let id = child.id();
        let root = PathBuf::from(format!("/proc/{id}"));
        let pid = Pid::from_child(&child);
        kill_process(pid, Signal::STOP).unwrap();
        waitid(WaitId::Pid(pid), WaitIdOptions::STOPPED).unwrap();
        let before = ExitChecks::brief().scan(|scan| scan.live_start_ticks(&root, id));
        let observed = before.as_ref().ok().copied().flatten();
        let live = mount_namespace(&root, id, observed);
        let stopped = ExitChecks::brief().scan(|scan| scan.confirm_exit(&root, id, observed));
        child.kill().unwrap();
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        let after = read(&root.join("stat"));
        let mountinfo = root.join("mountinfo").exists();
        let exited = mount_namespace(&root, id, observed);
        child.wait().unwrap();
        let start = before.unwrap().unwrap();
        assert!(stopped.is_err(), "a stopped process is still alive");
        assert!(live.unwrap().is_some());
        let terminal = after.unwrap().unwrap();
        assert!(terminal.contains(") Z "));
        assert!(mountinfo);
        assert!(exited.unwrap().is_none());

        // Model PID reuse and unavailable evidence without manipulating any
        // other process. A missing namespace alone cannot authorize a copy.
        let fixture = tempfile::tempdir().unwrap();
        let task = fixture.path().join("task");
        let probe = || mount_namespace(&task, id, Some(start));
        assert!(probe().unwrap().is_none(), "the entire process is gone");
        std::fs::create_dir(&task).unwrap();
        assert!(probe().is_err(), "a missing stat alone is ambiguous");
        let status = task.join("stat");
        for invalid in [
            String::from("invalid"),
            format!("{id} (truncated) Z 0 0 0 0 0 0"),
            terminal.replace(") Z ", ") S "),
            terminal.replace(") Z ", ") ? "),
        ] {
            std::fs::write(&status, invalid).unwrap();
            assert!(probe().is_err());
            assert!(mount_namespace(&task, id, None).is_err());
        }
        let exiting = terminal.replace(") Z ", ") R ");
        let copied = transition(&status, &exiting, &terminal, || matches!(probe(), Ok(None)));
        let mounted = transition(&status, &exiting, &terminal, || {
            matches!(mount_namespace(&task, id, None), Ok(None))
        });
        let (head, rest) = terminal.rsplit_once(") ").unwrap();
        let changed = |index: usize, value: &str| {
            let mut fields = rest.split_ascii_whitespace().collect::<Vec<_>>();
            fields[index] = value;
            format!("{head}) {}", fields.join(" "))
        };
        let leader = changed(17, "2");
        std::fs::write(&status, &leader).unwrap();
        let mut shared = ExitChecks::brief();
        let held = shared
            .scan(|scan| scan.live_start_ticks(&task, id))
            .is_err();
        assert_eq!(
            (copied, mounted, held),
            (true, true, true),
            "both scans need a final exit and must protect a leader with surviving threads"
        );
        assert!(
            transition(&status, &exiting, &terminal, || {
                shared
                    .scan(|scan| scan.confirm_exit(&task, id, Some(start)))
                    .is_err()
            }),
            "a second process cannot restart an exhausted wait allowance"
        );
        assert!(
            transition(&status, &leader, &terminal, || {
                matches!(
                    ExitChecks::brief().scan(|scan| scan.live_start_ticks(&task, id)),
                    Ok(None)
                )
            }),
            "the final worker has exited"
        );
        assert!(
            ExitChecks::new(Some(Instant::now()))
                .scan(|scan| scan.confirm_exit(&task, id, Some(start)))
                .is_err(),
            "exit evidence after the caller's deadline cannot authorize a copy"
        );
        for invalid in [
            changed(6, "2097152"), // newly observed kernel thread
            changed(17, "0"),
            changed(17, "unknown"),
            changed(19, &(start + 1).to_string()),
            String::from("invalid"),
        ] {
            assert!(
                transition(&status, &exiting, &invalid, || {
                    mount_namespace(&task, id, None).is_err()
                }),
                "an exit recheck cannot ignore changed or incomplete evidence"
            );
        }
        // The leader may have released the descriptor table even before Z.
        // PF_EXITING (4) cannot prove that the remaining worker has exited.
        let mut unfinished = rest.split_ascii_whitespace().collect::<Vec<_>>();
        unfinished[0] = "R";
        unfinished[6] = "4";
        unfinished[17] = "2";
        let unfinished = format!("{head}) {}", unfinished.join(" "));
        std::fs::write(&status, unfinished).unwrap();
        assert!(
            ExitChecks::brief()
                .scan(|scan| scan.finish_inspection(&task, id, start))
                .is_err(),
            "an exiting leader is not a complete view of its workers"
        );
        std::fs::write(&status, format!("{terminal}{}", " ".repeat(65536))).unwrap();
        assert!(probe().is_err());
        std::fs::write(&status, [0xff]).unwrap();
        assert!(probe().is_err());
        let opaque_command = [
            format!("{id} (a) ").as_bytes(),
            &[0xff],
            b") ",
            rest.as_bytes(),
        ]
        .concat();
        std::fs::write(&status, opaque_command).unwrap();
        assert!(
            probe().unwrap().is_none(),
            "command bytes are not lifecycle evidence"
        );
        std::fs::write(&status, &terminal).unwrap();
        assert!(mount_namespace(&task, id + 1, Some(start)).is_err());
        assert!(mount_namespace(&task, id, Some(start + 1)).is_err());
        assert!(probe().unwrap().is_none());
        std::fs::write(task.join("ns"), b"not a directory").unwrap();
        assert!(probe().is_err(), "unexpected lookup errors must block");
        for errno in [libc::EACCES, libc::EPERM, libc::EIO] {
            assert!(!disappeared(&std::io::Error::from_raw_os_error(errno)));
        }
        assert!(disappeared(&std::io::Error::from_raw_os_error(libc::ESRCH)));

        for kind in ["stat", "maps"] {
            let mut child = std::process::Command::new("/usr/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap();
            let path = PathBuf::from(format!("/proc/{}/{kind}", child.id()));
            let file = File::open(&path).unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(
                read_opened(&path, &file)
                    .unwrap()
                    .is_none_or(|value| value.is_empty())
            );
        }
        let temporary = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temporary.path(), [0xff]).unwrap();
        assert!(
            read_opened(temporary.path(), temporary.as_file()).is_err(),
            "invalid live evidence must remain blocking"
        );
    }
}

fn decode(value: &str) -> Result<PathBuf, ProtocolError> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if index + 3 >= bytes.len()
                || !bytes[index + 1..=index + 3]
                    .iter()
                    .all(|byte| (b'0'..=b'7').contains(byte))
            {
                return Err(fail("kernel mount path encoding is invalid"));
            }
            let number = (bytes[index + 1] - b'0') as u16 * 64
                + (bytes[index + 2] - b'0') as u16 * 8
                + (bytes[index + 3] - b'0') as u16;
            if number == 0 || number > 255 {
                return Err(fail("kernel mount path encoding is invalid"));
            }
            decoded.push(number as u8);
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    if !path.is_absolute() {
        return Err(fail("kernel mount path is not absolute"));
    }
    Ok(path)
}

#[derive(Clone)]
struct Mount {
    device: String,
    root: PathBuf,
    target: PathBuf,
}

const CHECKOUT_ALIAS: &str = "another mount namespace or alias still exposes this checkout";
const ANCESTOR_SETTLE: Duration = Duration::from_millis(500);
const MAX_ALIAS_WATCHES: usize = 64;

/// An existing checkout bind can be retargeted only when every namespace
/// exposes its backing data through the declared binding or the backing path.
/// This includes bindings of individual files under the checkout.
pub(in super::super) fn check_checkout_mount_aliases(
    device: &str,
    root: &Path,
    backing: &Path,
    active: &Path,
    deadline: Option<Instant>,
    revalidate: impl Fn() -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    let within_budget = || {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(fail(
                "terminal runtime IPC inspection exceeded the relocation review deadline",
            ));
        }
        Ok(())
    };
    let mut exits = ExitChecks::new(deadline);
    let mut inspect = || {
        within_budget()?;
        exits.scan(|scan| inspect_aliases(device, root, backing, active, scan))
    };
    if inspect()?.is_empty() {
        return within_budget();
    }

    // Only extra mounts of strict ancestors can reach this point. Check
    // the pinned source again before taking an independent observation.
    revalidate()?;
    let watches = inspect()?;
    if !watches.is_empty() {
        let end = Instant::now() + ANCESTOR_SETTLE;
        wait_for_mount_change(&watches, deadline.map_or(end, |limit| end.min(limit)))?;
        drop(watches);
        // An owner can exit without a mountinfo change. Both an event and
        // a timeout require the same final inspection, never a presumption
        // of safety. The caller's original deadline still applies.
        within_budget()?;
        revalidate()?;
        if !inspect()?.is_empty() {
            return Err(fail(CHECKOUT_ALIAS));
        }
    }
    revalidate()?;
    within_budget()
}

fn wait_for_mount_change(watches: &[File], deadline: Instant) -> Result<(), ProtocolError> {
    let mut pollfds = watches
        .iter()
        .map(|file| libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        })
        .collect::<Vec<_>>();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        // SAFETY: the borrowed files keep every FD open for this call and pollfds holds
        // one writable entry per borrowed mountinfo descriptor.
        let result = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                remaining.as_millis().max(1) as i32,
            )
        };
        if result < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(fail("mount namespace event wait unavailable"));
        }
        // For /proc/PID/mountinfo Linux pairs POLLPRI with POLLERR on a
        // mount change. Any other signal, including a bad FD, is a hold.
        if pollfds.iter().any(|entry| {
            let flags = entry.revents;
            flags != 0 && flags != libc::POLLPRI && flags != (libc::POLLPRI | libc::POLLERR)
        }) {
            return Err(fail("mount namespace event evidence unavailable"));
        }
        return Ok(());
    }
}

fn inspect_aliases(
    device: &str,
    root: &Path,
    backing: &Path,
    active: &Path,
    exits: &mut ProcessScan<'_>,
) -> Result<Vec<File>, ProtocolError> {
    let mut inspected = BTreeSet::new();
    let mut watches = Vec::new();
    for process in
        std::fs::read_dir("/proc").map_err(|_| fail("mount namespace inventory unavailable"))?
    {
        let process = process.map_err(|_| fail("mount namespace inventory incomplete"))?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let directory = process.path();
        let Some(start) = exits.live_start_ticks(&directory, pid)? else {
            continue;
        };
        let Some(ns) = exits.mount_namespace(&directory, pid, Some(start))? else {
            continue;
        };
        if inspected.contains(&ns) {
            exits.finish_inspection(&directory, pid, start)?;
            continue;
        }
        let mountinfo = directory.join("mountinfo");
        let Some(file) = open_proc(&mountinfo)? else {
            exits.confirm_exit(&directory, pid, Some(start))?;
            continue;
        };
        let Some(content) = read_opened(&mountinfo, &file)? else {
            exits.confirm_exit(&directory, pid, Some(start))?;
            continue;
        };
        exits.finish_inspection(&directory, pid, start)?;
        let mut ancestor = false;
        for mount in mounts(&content)?.iter().filter(|m| m.device == device) {
            if let Ok(relative) = root.strip_prefix(&mount.root) {
                let observed = mount.target.join(relative);
                if observed != backing && observed != active {
                    #[cfg(test)]
                    super::test_fault::alias_observed(&mount.target);
                    if relative.as_os_str().is_empty() {
                        return Err(fail(CHECKOUT_ALIAS));
                    }
                    // Finish the scan. A direct or nested alias, or missing
                    // evidence in any namespace, must still block this pass.
                    ancestor = true;
                }
            } else if mount.root.starts_with(root) {
                return Err(fail("a bind mount still exposes part of this checkout"));
            }
        }
        if ancestor {
            if watches.len() >= MAX_ALIAS_WATCHES {
                return Err(fail("mount namespace event watch limit exceeded"));
            }
            watches.push(file);
        }
        inspected.insert(ns);
    }
    Ok(watches)
}

fn mounts(content: &str) -> Result<Vec<Mount>, ProtocolError> {
    content
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 6 {
                return Some(Err(fail("kernel mount record is incomplete")));
            }
            // Namespace handles are kernel pseudo-files, not directory-tree
            // aliases. Their synthetic roots intentionally are not paths.
            if fields
                .iter()
                .position(|field| *field == "-")
                .and_then(|index| fields.get(index + 1))
                == Some(&"nsfs")
            {
                return None;
            }
            Some((|| {
                Ok(Mount {
                    device: fields[2].into(),
                    root: decode(fields[3])?,
                    target: decode(fields[4])?,
                })
            })())
        })
        .collect()
}

#[derive(PartialEq, Eq)]
struct TerminalMount {
    identity: String,
    device: String,
    root: PathBuf,
    record: String,
}

fn terminal_mount(source: &Path) -> Result<(File, TerminalMount), ProtocolError> {
    let directory = crate::storage::fs::open_directory(source)
        .map_err(|_| fail("terminal IPC source unavailable"))?;
    let metadata = directory
        .metadata()
        .map_err(|_| fail("terminal IPC source unavailable"))?;
    let identity = open_directory_identity(&directory, &metadata)?;
    let device = format!(
        "{}:{}",
        libc::major(metadata.dev()),
        libc::minor(metadata.dev())
    );
    // Pin the actual mount selected by this directory, including its options.
    // A replacement can have the same path and device as the original.
    let id = super::super::mounted::directory_mount_id(&directory)?;
    let own = read(Path::new("/proc/self/mountinfo"))?
        .ok_or_else(|| fail("mount namespace unavailable"))?;
    let mut records = own
        .lines()
        .filter(|line| line.split_whitespace().next() == Some(id.as_str()));
    let record = records
        .next()
        .ok_or_else(|| fail("source filesystem mount unavailable"))?;
    let mount = mounts(record)?
        .pop()
        .filter(|mount| records.next().is_none() && mount.device == device)
        .ok_or_else(|| fail("source filesystem mount unavailable"))?;
    let root = mount.root.join(
        source
            .strip_prefix(&mount.target)
            .map_err(|_| fail("source mount binding invalid"))?,
    );
    let observation = TerminalMount {
        identity,
        device,
        root,
        record: record.to_owned(),
    };
    Ok((directory, observation))
}

/// Reuse the existing complete mount-namespace alias guard for preservation
/// of terminal runtime IPC. This does not change copy-retirement semantics.
#[cfg(test)]
pub(in super::super) fn ensure_terminal_ipc_mounts(source: &Path) -> Result<(), ProtocolError> {
    ensure_terminal_ipc_mounts_until(source, Instant::now() + Duration::from_secs(60))
}

pub(in super::super) fn ensure_terminal_ipc_mounts_until(
    source: &Path,
    deadline: Instant,
) -> Result<(), ProtocolError> {
    // Keep the original mount alive through all scans and rechecks. Linux
    // can recycle its ID immediately after the last open handle is closed.
    let (_pin, original) = terminal_mount(source)?;
    check_checkout_mount_aliases(
        &original.device,
        &original.root,
        source,
        source,
        Some(deadline),
        || {
            let (_current, observed) = terminal_mount(source)?;
            if observed != original {
                return Err(fail(
                    "terminal IPC source or mount changed during inspection",
                ));
            }
            Ok(())
        },
    )
}

impl ProcessScan<'_> {
    fn mount_namespace(
        &mut self,
        root: &Path,
        pid: u32,
        previous: Option<u64>,
    ) -> Result<Option<(u64, u64)>, ProtocolError> {
        match std::fs::metadata(root.join("ns/mnt")) {
            Ok(namespace) => Ok(Some((namespace.dev(), namespace.ino()))),
            Err(error) if disappeared(&error) => {
                self.confirm_exit(root, pid, previous)?;
                Ok(None)
            }
            Err(_) => Err(fail("complete copy mount namespace inspection unavailable")),
        }
    }
}

pub(super) fn ensure(
    roots: &[PathBuf],
    manifests: &[&tree::Manifest],
) -> Result<(), ProtocolError> {
    crate::storage::ensure_relocation_inactive(roots)?;
    let mut objects = BTreeSet::new();
    for manifest in manifests {
        objects.extend(manifest.objects()?);
    }
    let mapped_objects = objects
        .iter()
        .map(|(device, inode)| ((libc::major(*device), libc::minor(*device)), *inode))
        .collect::<BTreeSet<_>>();
    let own_mounts = mounts(
        &read(Path::new("/proc/self/mountinfo"))?
            .ok_or_else(|| fail("copy mount namespace is unavailable"))?,
    )?;
    let mut protected = Vec::new();
    for root in roots {
        let metadata = std::fs::metadata(root)
            .map_err(|_| fail("protected copy root metadata unavailable"))?;
        let device = format!(
            "{}:{}",
            libc::major(metadata.dev()),
            libc::minor(metadata.dev())
        );
        let mounted = own_mounts
            .iter()
            .filter(|mount| mount.device == device && root.starts_with(&mount.target))
            .max_by_key(|mount| mount.target.components().count())
            .ok_or_else(|| fail("protected copy filesystem mount could not be resolved"))?;
        let relative = root
            .strip_prefix(&mounted.target)
            .map_err(|_| fail("protected copy filesystem path is invalid"))?;
        protected.push((device, mounted.root.join(relative)));
    }
    let own = std::process::id();
    ExitChecks::new(None)
        .scan(|exits| inspect_copy_users(exits, own, &objects, &mapped_objects, &protected))
}

fn inspect_copy_users(
    exits: &mut ProcessScan<'_>,
    own: u32,
    objects: &BTreeSet<(u64, u64)>,
    mapped_objects: &BTreeSet<((u32, u32), u64)>,
    protected: &[(String, PathBuf)],
) -> Result<(), ProtocolError> {
    let mut namespaces = BTreeMap::<(u64, u64), Vec<Mount>>::new();
    let mut inspected = 0_u64;
    for process in std::fs::read_dir("/proc")
        .map_err(|_| fail("complete copy process inspection unavailable"))?
    {
        let process = process.map_err(|_| fail("copy process inventory changed unexpectedly"))?;
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let root = process.path();
        let Some(start) = exits.live_start_ticks(&root, pid)? else {
            continue;
        };
        let Some(key) = exits.mount_namespace(&root, pid, Some(start))? else {
            continue;
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = namespaces.entry(key) {
            let Some(content) = read(&root.join("mountinfo"))? else {
                exits.confirm_exit(&root, pid, Some(start))?;
                continue;
            };
            entry.insert(mounts(&content)?);
        }
        if pid == own {
            continue;
        }
        let mut links = vec![root.join("cwd"), root.join("exe"), root.join("root")];
        match std::fs::read_dir(root.join("fd")) {
            Ok(files) => {
                for file in files {
                    match file {
                        Ok(file) => links.push(file.path()),
                        Err(error)
                            if error.kind() == std::io::ErrorKind::NotFound
                                || error.raw_os_error() == Some(libc::ESRCH) => {}
                        Err(_) => return Err(fail("copy file descriptor inventory is incomplete")),
                    }
                }
            }
            Err(error) if disappeared(&error) => {
                exits.confirm_exit(&root, pid, Some(start))?;
                continue;
            }
            Err(_) => return Err(fail("copy file descriptor inventory is incomplete")),
        }
        for link in links {
            inspected += 1;
            if inspected > 2_000_000 {
                return Err(fail("complete copy process inspection exceeded its bound"));
            }
            match std::fs::metadata(&link) {
                Ok(metadata) if objects.contains(&(metadata.dev(), metadata.ino())) => {
                    return Err(fail(
                        "an open process handle or filesystem alias still uses the protected copy",
                    ));
                }
                Ok(_) => {}
                Err(error)
                    if error.raw_os_error() == Some(libc::ESRCH)
                        || matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                        ) => {}
                Err(_) => {
                    return Err(fail(
                        "copy file descriptor identity inspection is incomplete",
                    ));
                }
            }
        }
        if let Some(content) = read(&root.join("maps"))? {
            for line in content.lines() {
                let fields = line.split_whitespace().take(5).collect::<Vec<_>>();
                if fields.len() != 5 {
                    return Err(fail("copy mapped-file inspection is incomplete"));
                }
                let inode = fields[4]
                    .parse::<u64>()
                    .map_err(|_| fail("copy mapped-file identity is invalid"))?;
                let Some((major, minor)) = fields[3].split_once(':') else {
                    return Err(fail("copy mapped-file device is invalid"));
                };
                let device = (
                    u32::from_str_radix(major, 16)
                        .map_err(|_| fail("copy mapped-file device is invalid"))?,
                    u32::from_str_radix(minor, 16)
                        .map_err(|_| fail("copy mapped-file device is invalid"))?,
                );
                if inode != 0 && mapped_objects.contains(&(device, inode)) {
                    return Err(fail("a mapped process file still uses the protected copy"));
                }
            }
            exits.finish_inspection(&root, pid, start)?;
        } else {
            exits.confirm_exit(&root, pid, Some(start))?;
        }
    }
    for mount in namespaces.values().flatten() {
        if protected
            .iter()
            .any(|(device, path)| &mount.device == device && mount.root.starts_with(path))
        {
            return Err(fail("a mounted alias bypasses private copy custody"));
        }
    }
    Ok(())
}
