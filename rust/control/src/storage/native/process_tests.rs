//! Exercise the real Linux thread group in the isolated checkout journey.
//! The unprivileged tests replay its leader's restricted view because only the
//! privileged journey can read all of /proc and see an empty leader fd list.
use super::*;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

pub(crate) struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Worker {
    pub(crate) fn hold(file: &Path) -> Self {
        let original = fs::metadata(file).unwrap();
        let mut child = Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "storage::native::process_tests::managed_files_stay_protected_when_the_leader_exits"])
                .env_clear()
                .env("DC2_EXIT_LEADER_FIXTURE", "1")
                .stdin(Stdio::from(fs::File::open(file).unwrap()))
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        let root = PathBuf::from(format!("/proc/{pid}"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(child.0.try_wait().unwrap().is_none());
            let stat = fs::read_to_string(root.join("stat")).unwrap();
            let stat = crate::process_stat::ProcessStat::parse(&stat, pid).unwrap();
            if stat.is_terminal() && stat.threads > 1 {
                assert!(fs::read_dir(root.join("task")).unwrap().any(|entry| {
                    let entry = entry.unwrap();
                    entry.file_name() != pid.to_string().as_str()
                        && fs::metadata(entry.path().join("fd/0"))
                            .is_ok_and(|m| (m.dev(), m.ino()) == (original.dev(), original.ino()))
                }));
                return child;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn exited_leader_worker() {
    extern "C" fn leave_thread(_: libc::c_int) {
        // SAFETY: Linux SYS_exit terminates only this disposable leader.
        unsafe { libc::syscall(libc::SYS_exit, 0) };
    }
    // SAFETY: Target only this fixture process's main thread. The worker
    // retains the inherited file until the parent reaps it or the alarm fires.
    unsafe {
        libc::alarm(60);
        assert_ne!(
            libc::signal(
                libc::SIGUSR1,
                leave_thread as *const () as libc::sighandler_t
            ),
            libc::SIG_ERR
        );
    }
    std::thread::spawn(|| {
        let pid = std::process::id();
        assert_eq!(
            unsafe { libc::syscall(libc::SYS_tgkill, pid, pid, libc::SIGUSR1) },
            0
        );
        std::thread::park();
    });
    std::thread::park();
}

pub(crate) fn fixture_pid() -> u32 {
    // The production scanner deliberately excludes its own descriptors.
    std::process::id() + 1
}

pub(crate) fn leader_view(root: &Path, state: &str, threads: u32) -> PathBuf {
    let pid = fixture_pid();
    let task = root.join(pid.to_string());
    fs::create_dir_all(task.join("fd")).unwrap();
    fs::write(task.join("maps"), "").unwrap();
    fs::write(
        task.join("stat"),
        format!("{pid} (exit ) test) {state} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 {threads} 0 42\n"),
    )
    .unwrap();
    task
}

#[test]
fn managed_files_stay_protected_when_the_leader_exits() {
    if std::env::var_os("DC2_EXIT_LEADER_FIXTURE").is_some() {
        return exited_leader_worker();
    }
    let temp = tempfile::tempdir().unwrap();
    let paths = [temp.path().join("protected")];
    let inspect =
        || processes_reference_in(temp.path(), &paths, &BTreeSet::new(), &Default::default());
    leader_view(temp.path(), "Z", 2);
    let held = inspect();
    leader_view(temp.path(), "X", 0);
    let unknown = inspect();
    let task = leader_view(temp.path(), "Z", 1);
    assert!(!inspect().unwrap());
    // Busy hosts can need longer than one short scheduling interval to
    // finish the last worker. Publish its exit atomically during this scan.
    let stat = task.join("stat");
    let exited = task.join("exited");
    fs::rename(&stat, &exited).unwrap();
    leader_view(temp.path(), "Z", 2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(70));
            fs::rename(&exited, &stat).unwrap();
        });
        assert!(!inspect().unwrap());
    });
    assert_eq!(held.unwrap_err().message, "process_inventory_incomplete");
    assert_eq!(unknown.unwrap_err().message, "process_inventory_incomplete");
    fs::remove_file(task.join("stat")).unwrap();
    assert_eq!(
        inspect().unwrap_err().message,
        "process_inventory_incomplete"
    );
    fs::write(task.join("stat"), b"bad").unwrap();
    assert_eq!(
        inspect().unwrap_err().message,
        "process_inventory_incomplete"
    );
}

// A live exited leader makes *all* concurrent host process inventories
// inconclusive. Keep this companion check in the isolated checkout window.
#[test]
#[ignore = "requires an exclusive process-inventory test window"]
fn isolated_worker_stays_protected_when_the_leader_exits() {
    let temp = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut child = Worker::hold(file.path());
    let pid = child.0.id();
    let task = temp.path().join(pid.to_string());
    fs::create_dir_all(task.join("fd")).unwrap();
    fs::write(task.join("maps"), "").unwrap();
    std::os::unix::fs::symlink(format!("/proc/{pid}/stat"), task.join("stat")).unwrap();
    let inspect = || {
        processes_reference_in(
            temp.path(),
            &[file.path().to_owned()],
            &BTreeSet::new(),
            &Default::default(),
        )
    };
    let held = inspect();
    assert!(child.0.try_wait().unwrap().is_none());
    drop(child);
    fs::remove_dir_all(&task).unwrap();
    assert!(!inspect().unwrap());
    assert_eq!(held.unwrap_err().message, "process_inventory_incomplete");
}

#[test]
fn process_scan_preserves_only_the_exact_reader_and_checks_mapped_aliases() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let task = leader_view(temp.path(), "S", 2);
    let target = temp.path().join("protected");
    fs::create_dir(&target).unwrap();
    symlink(&target, task.join("cwd")).unwrap();
    let reader = BTreeMap::from([(fixture_pid(), target.as_path())]);
    let paths = [target.clone()];
    let inspect =
        |identities, readers| processes_reference_in(temp.path(), &paths, identities, readers);
    let empty = BTreeSet::new();
    let no_readers = BTreeMap::new();
    assert!(inspect(&empty, &no_readers).unwrap());
    assert!(!inspect(&empty, &reader).unwrap());
    symlink(&target, task.join("fd/5")).unwrap();
    assert!(inspect(&empty, &reader).unwrap());
    fs::remove_file(task.join("fd/5")).unwrap();
    let file = fs::metadata(&target).unwrap();
    let ids = BTreeSet::from([(file.dev(), file.ino())]);
    fs::remove_file(task.join("cwd")).unwrap();
    fs::write(
        task.join("maps"),
        format!(
            "100-200 r--s 00000000 {:x}:{:x} {} /outside/name (deleted)\n",
            libc::major(file.dev()),
            libc::minor(file.dev()),
            file.ino(),
        ),
    )
    .unwrap();
    assert!(inspect(&ids, &reader).unwrap());
    fs::write(task.join("maps"), "100-200 r--s 00000000 00:00 0 [vvar]\n").unwrap();
    assert!(!inspect(&ids, &reader).unwrap());
    fs::remove_file(task.join("maps")).unwrap();
    assert_eq!(
        inspect(&ids, &reader).unwrap_err().message,
        "process_inventory_incomplete"
    );
    fs::remove_dir(task.join("fd")).unwrap();
    assert_eq!(
        inspect(&ids, &reader).unwrap_err().message,
        "process_inventory_incomplete"
    );
}
