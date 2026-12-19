//! First-apply runtime placement, persistent lookup and removal for a registered project.
use super::*;
use devcoordinator2_control::deployment_state::DeploymentStore;
use std::os::fd::AsRawFd;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "project_runtime/legacy.rs"]
mod legacy;

const SLUG: &str = "runtime-fixture";

pub(super) struct Runtime {
    native: PathBuf,
    backing: PathBuf,
    lookup: PathBuf,
    unit: String,
    fragment: PathBuf,
}

#[derive(PartialEq)]
struct MountPin {
    mount: String,
    backing: (u64, u64),
    fragment: (u64, u64, i64, i64),
}

fn identity(path: &Path) -> Result<(u64, u64), String> {
    let st = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((st.dev(), st.ino()))
}

// A namespace can expose several mounts at the same path. Inspect the row
// selected by an open file descriptor, not the first matching textual path.
pub(super) fn mount_id(path: &Path) -> Result<String, String> {
    let dir = File::open(path).map_err(|e| e.to_string())?;
    fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd()))
        .map_err(|e| e.to_string())?
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:").map(|id| id.trim().to_owned()))
        .ok_or_else(|| "directory mount ID missing".to_owned())
}

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

impl Runtime {
    fn new(world: &World, id: &str) -> Result<Self, String> {
        Self::named(world, id, "web")
    }

    fn named(world: &World, id: &str, name: &str) -> Result<Self, String> {
        let native = world.state.join("deployments").join(id);
        let unit = command_stdout(
            "systemd-escape",
            &[
                "--path",
                "--suffix=mount",
                native.to_str().ok_or("invalid fixture path")?,
            ],
        )?;
        let projects = world.state.join("projects");
        let fixture = Self {
            native,
            backing: projects
                .join(".deployments")
                .join(SLUG)
                .join("runtime")
                .join(id),
            lookup: projects.join(SLUG).join("deployments").join(name),
            fragment: world.state.join("deployments/.mount-units").join(&unit),
            unit,
        };
        fixture.check_absent()?;
        Ok(fixture)
    }

    fn links(&self) -> [PathBuf; 2] {
        let system = Path::new("/etc/systemd/system");
        [
            system.join(&self.unit),
            system.join("local-fs.target.wants").join(&self.unit),
        ]
    }

    fn check_absent(&self) -> Result<(), String> {
        for p in [&self.native, &self.backing, &self.lookup, &self.fragment]
            .into_iter()
            .chain(self.links().iter())
        {
            ensure!(absent(p), "unexpected deployment entry {}", p.display());
        }
        Ok(())
    }

    fn mounted(&self) -> Result<bool, String> {
        if absent(&self.native) {
            return Ok(false);
        }
        ensure!(
            self.native.is_dir() && !self.native.is_symlink(),
            "invalid native directory"
        );
        let parent = self.native.parent().ok_or("missing native parent")?;
        Ok(mount_id(&self.native)? != mount_id(parent)?)
    }

    fn check_owner(&self, base: &Path) -> Result<(), String> {
        ensure!(
            fs::read(base.join(OWNERSHIP_MARKER)).is_ok_and(|b| b == b"schema=1\n")
                && self
                    .fragment
                    .starts_with(base.join("state/deployments/.mount-units"))
                && self
                    .links()
                    .iter()
                    .all(|p| absent(p) || p.canonicalize().is_ok_and(|x| x == self.fragment)),
            "fixture mount unit ownership changed"
        );
        Ok(())
    }

    // Pin the unit metadata without reading a legacy fixture's original unit body.
    fn mount_pin(&self, base: &Path) -> Result<MountPin, String> {
        self.check_owner(base)?;
        let st = fs::symlink_metadata(&self.fragment).map_err(|e| e.to_string())?;
        let backing = identity(&self.backing)?;
        ensure!(
            st.is_file()
                && st.uid() == 0
                && self
                    .fragment
                    .canonicalize()
                    .is_ok_and(|p| p == self.fragment)
                && self.native.canonicalize().is_ok_and(|p| p == self.native)
                && self.backing.canonicalize().is_ok_and(|p| p == self.backing)
                && self.mounted()?
                && identity(&self.native)? == backing,
            "fixture mount or backing changed"
        );
        Ok(MountPin {
            mount: mount_id(&self.native)?,
            backing,
            fragment: (st.dev(), st.ino(), st.ctime(), st.ctime_nsec()),
        })
    }

    // Only the harness interrupts a binding this way, after stopping the deployment.
    // A real open descriptor in the contention case must provoke the first failure.
    fn interrupt(&self, base: &Path, reader: Option<File>) -> Result<(), String> {
        self.check_mount()?;
        let pin = self.mount_pin(base)?;
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        let result = run_status("systemctl", &["disable", "--now", &self.unit]);
        if let Err(first) = result {
            self.stop_busy_mount(base, pin, since, reader)
                .map_err(|e| format!("{first}; {e}"))?;
        } else {
            ensure!(reader.is_none(), "busy fixture did not block unmount");
        }
        ensure!(
            self.links().iter().all(|p| absent(p)) && !self.mounted()?,
            "fixture mount or links remain"
        );
        Ok(())
    }

    fn busy_stops(&self, since: Duration, count: usize) -> Result<Vec<Value>, String> {
        let journal = command_stdout(
            "journalctl",
            &[
                "--boot",
                "--quiet",
                "--no-pager",
                "--output=json",
                &format!("--lines={}", count * 4),
                &format!("--since=@{}.{:06}", since.as_secs(), since.subsec_micros()),
                "_UID=0",
                &format!("_SYSTEMD_UNIT={}", self.unit),
                "+",
                "_UID=0",
                "_PID=1",
                &format!("UNIT={}", self.unit),
            ],
        )?;
        let events: Vec<Value> = journal
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .map_err(|_| "invalid mount journal")?;
        ensure!(
            events.len() == 4 * count && events.chunks_exact(4).all(|stop| self.busy_stop(stop)),
            "no fresh busy unmount for this fixture"
        );
        Ok(events)
    }

    fn busy_stop(&self, events: &[Value]) -> bool {
        let [start, first, second, failure] = events else {
            return false;
        };
        // PID 1 and the unmount process write to different journal streams.
        // The exit can be recorded before the busy message. Only these two
        // adjacent events may trade places within a single failed stop.
        let (message, exit) = if first["_PID"] == "1" {
            (second, first)
        } else {
            (first, second)
        };
        // A short-lived umount can exit before the journal reads its process
        // name. Require its exact root service stream and the matching stop
        // and failure from PID 1, all for this invocation. Never accept a
        // conflicting process name or a message from another mount.
        let invocation = &message["_SYSTEMD_INVOCATION_ID"];
        invocation
            .as_str()
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            && message["_UID"] == "0"
            && message["_PID"] != "1"
            && message["_SYSTEMD_UNIT"] == self.unit
            && message["_TRANSPORT"] == "stdout"
            && message["SYSLOG_IDENTIFIER"] == "umount"
            && message.get("_COMM").is_none_or(|name| name == "umount")
            && message["MESSAGE"] == format!("umount: {}: target is busy.", self.native.display())
            && [start, exit, failure].iter().all(|entry| {
                entry["_PID"] == "1"
                    && entry["_UID"] == "0"
                    && entry["UNIT"] == self.unit
                    && &entry["INVOCATION_ID"] == invocation
            })
            && start["JOB_TYPE"] == "stop"
            && start.get("JOB_RESULT").is_none()
            && exit["EXIT_CODE"] == "exited"
            && exit["EXIT_STATUS"] == "32"
            && failure["JOB_TYPE"] == "stop"
            && failure["JOB_RESULT"] == "failed"
    }

    fn check_disabled(&self, base: &Path, pin: &MountPin) -> Result<(), String> {
        ensure!(
            self.links().iter().all(|p| absent(p)) && self.mount_pin(base)? == *pin,
            "fixture changed after busy unmount"
        );
        Ok(())
    }

    fn stop_busy_mount(
        &self,
        base: &Path,
        pin: MountPin,
        since: Duration,
        reader: Option<File>,
    ) -> Result<(), String> {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

        self.busy_stops(since, 1)?;
        self.check_disabled(base, &pin)?;
        // A close can wake us early. A reader may already have left, or may
        // hold a nested directory. Only a normal unmount proves it is free.
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .map_err(|e| e.to_string())?;
        inotify::add_watch(
            &watch,
            &self.native,
            WatchFlags::CLOSE | WatchFlags::ONLYDIR | WatchFlags::DONT_FOLLOW,
        )
        .map_err(|e| e.to_string())?;
        let held = reader.is_some();
        drop(reader);
        let mut event = libc::pollfd {
            fd: watch.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the initialized descriptor stays open until poll returns.
        let ready = unsafe { libc::poll(&mut event, 1, 1000) };
        if ready < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        ensure!(
            event.revents == libc::POLLIN || (ready == 0 && !held),
            "fixture reader close was not observed"
        );
        drop(watch);
        self.check_disabled(base, &pin)?;
        run_status("systemctl", &["stop", &self.unit])
    }

    // Only undo the mount for this fresh, marker-owned world if a check failed
    // before deployment.remove. Never operate on a pre-existing or changed unit.
    pub(super) fn cleanup(&self, base: &Path) -> Result<(), String> {
        let linked = self.links().iter().any(|p| !absent(p));
        let mounted = self.mounted()?;
        if !linked && !mounted {
            return Ok(());
        }
        self.check_owner(base)?;
        if mounted {
            ensure!(
                self.native.canonicalize().is_ok_and(|p| p == self.native)
                    && self.backing.canonicalize().is_ok_and(|p| p == self.backing)
                    && identity(&self.native)? == identity(&self.backing)?,
                "fixture mount backing changed"
            );
        }
        if linked || !absent(&self.fragment) {
            ensure!(
                self.fragment
                    .canonicalize()
                    .is_ok_and(|p| p == self.fragment),
                "fixture mount fragment changed"
            );
            let config = fs::read_to_string(&self.fragment).map_err(|e| e.to_string())?;
            for line in [
                format!("What={}", self.backing.display()),
                format!("Where={}", self.native.display()),
            ] {
                ensure!(
                    config.lines().any(|s| s == line),
                    "fixture mount path changed"
                );
            }
        }
        if linked {
            run_status("systemctl", &["disable", "--now", &self.unit])?;
        } else if mounted {
            run_status("systemctl", &["stop", &self.unit])?;
        }
        ensure!(
            self.links().iter().all(|p| absent(p)) && !self.mounted()?,
            "fixture mount or links remain"
        );
        Ok(())
    }

    fn check_mount(&self) -> Result<(u64, u64), String> {
        let id = identity(&self.native)?;
        ensure!(
            self.native.is_dir()
                && !self.native.is_symlink()
                && self.backing.is_dir()
                && !self.backing.is_symlink()
                && identity(&self.backing)? == id,
            "first deployment did not use the project runtime directory"
        );
        ensure!(
            fs::read_link(&self.lookup).is_ok_and(|p| p == self.native)
                && identity(&self.lookup)? == id,
            "project lookup did not reach the native deployment"
        );
        ensure!(
            self.links()
                .iter()
                .all(|p| p.canonicalize().is_ok_and(|x| x == self.fragment))
                && command_stdout("systemctl", &["is-enabled", &self.unit])? == "enabled",
            "deployment mount was not enabled persistently"
        );
        let mount = mount_id(&self.native)?;
        let mounts = fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
        let flags = mounts
            .lines()
            .find(|line| line.split_ascii_whitespace().next() == Some(mount.as_str()))
            .and_then(|line| line.split_ascii_whitespace().nth(5))
            .ok_or("deployment mount row missing")?;
        ensure!(
            mount_id(&self.backing)? != mount && flags.split(',').any(|flag| flag == "nosuid"),
            "deployment does not have a dedicated nosuid mount"
        );
        Ok(id)
    }
}

fn check_generation(
    world: &World,
    native: &Path,
    status: &Value,
    version: &str,
    dir: &str,
) -> Result<(), String> {
    let api = component(status, "api")?;
    let unit = api["binding"]["identity"]
        .as_str()
        .ok_or("fixture unit is missing")?;
    let port = api["port"]
        .as_u64()
        .and_then(|v| u16::try_from(v).ok())
        .ok_or("fixture port is missing")?;
    let path = native.join(dir);
    let pid = command_stdout("systemctl", &["show", "-P", "MainPID", unit])?
        .parse::<u32>()
        .map_err(|e| e.to_string())?;
    let cwd = PathBuf::from(format!("/proc/{pid}/cwd"));
    ensure!(
        http_get_json(port)?["version"] == version
            && identity(&cwd)? == identity(&path)?
            && command_stdout("systemctl", &["show", "-P", "WorkingDirectory", unit])?
                == path.to_string_lossy(),
        "managed process did not serve its expected native generation"
    );
    let admin = command_stdout_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &path,
        "/usr/bin/git",
        &["rev-parse", "--absolute-git-dir"],
        &world.base,
    )?;
    let admin = Path::new(&admin);
    ensure!(
        admin.starts_with(world.repo.join(".git/worktrees"))
            && fs::read_to_string(admin.join("gitdir"))
                .is_ok_and(|referrer| Path::new(referrer.trim()) == path.join(".git")),
        "generation lost its Git worktree backreference"
    );
    Ok(())
}

fn check_git_removal(world: &World) -> Result<(), String> {
    let list = command_stdout_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &world.repo,
        "/usr/bin/git",
        &["worktree", "list", "--porcelain"],
        &world.base,
    )?;
    let mut paths = list
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "));
    ensure!(
        paths.next().map(Path::new) == Some(world.repo.as_path()) && paths.next().is_none(),
        "removed deployment left registered Git worktrees"
    );
    Ok(())
}

// /proc/PID/root resolves through that process's mount namespace. Opening the
// directories there and reading our fdinfo gives the kernel-selected mount IDs
// seen by the daemon, including stacked bind mounts at the same textual path.
#[derive(Debug, PartialEq, Eq)]
struct StorageMounts {
    projects: String,
    native: String,
    device: u64,
}

fn check_storage_mounts(world: &World) -> Result<StorageMounts, String> {
    let pid = if world.sandboxed {
        command_stdout(
            "systemctl",
            &["show", "-P", "MainPID", &world.sandbox_unit_name()],
        )?
        .parse::<u32>()
        .map_err(|e| e.to_string())?
    } else {
        world.daemon.as_ref().ok_or("fixture daemon missing")?.id()
    };
    ensure!(pid > 1, "fixture daemon PID missing");
    ensure!(
        identity(Path::new(&format!("/proc/{pid}/exe")))? == identity(&world.harness.daemon)?,
        "service PID does not identify the candidate daemon"
    );
    let projects = world.state.join("projects");
    let native = world.state.join("deployments");
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    let in_daemon = |path: &Path| -> Result<PathBuf, String> {
        Ok(root.join(path.strip_prefix("/").map_err(|e| e.to_string())?))
    };
    let daemon_projects = in_daemon(&projects)?;
    let daemon_native = in_daemon(&native)?;
    let project_identity = identity(&daemon_projects)?;
    let native_identity = identity(&daemon_native)?;
    ensure!(
        project_identity == identity(&projects)?
            && native_identity == identity(&native)?
            && project_identity.0 == native_identity.0
            && mount_id(&projects)? == mount_id(&native)?,
        "runtime fixture must use the same host filesystem and directories"
    );
    let mounts = StorageMounts {
        projects: mount_id(&daemon_projects)?,
        native: mount_id(&daemon_native)?,
        device: native_identity.0,
    };
    let table = fs::read_to_string(format!("/proc/{pid}/mountinfo")).map_err(|e| e.to_string())?;
    for (id, path) in [(&mounts.projects, &projects), (&mounts.native, &native)] {
        let row = table
            .lines()
            .find(|line| line.split_ascii_whitespace().next() == Some(id.as_str()))
            .ok_or("daemon storage mount ID missing from its mount table")?;
        if world.separate_runtime_mounts {
            ensure!(
                row.split_ascii_whitespace().nth(4) == path.to_str(),
                "service did not bind the exact runtime parent {}: {row}",
                path.display()
            );
        }
    }
    if world.separate_runtime_mounts {
        ensure!(
            world.sandboxed
                && fs::read_link(format!("/proc/{pid}/ns/mnt")).map_err(|e| e.to_string())?
                    != fs::read_link("/proc/self/ns/mnt").map_err(|e| e.to_string())?
                && mounts.projects != mounts.native,
            "runtime parents do not have distinct kernel mounts in the isolated daemon: {mounts:?}"
        );
    } else {
        ensure!(
            mounts.projects == mounts.native,
            "original runtime case no longer covers same-mount removal: {mounts:?}"
        );
    }
    Ok(mounts)
}

fn start_cross_mount(world: &mut World) -> Result<(), String> {
    world.stop_daemon(false)?;
    fs::create_dir(world.state.join("projects")).map_err(|e| e.to_string())?;
    let policy_directory = world.base.join("sandbox-etc/devcoordinator2");
    fs::create_dir_all(&policy_directory).map_err(|e| e.to_string())?;
    let policy = policy_directory.join("compose-env-allowlist.json");
    fs::rename(&world.policy, &policy).map_err(|e| e.to_string())?;
    world.policy = policy;
    let run = world.base.join("run");
    fs::create_dir(&run).map_err(|e| e.to_string())?;
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    world.socket = run.join("daemon.sock");
    world.sandboxed = true;
    world.separate_runtime_mounts = true;
    world.start_daemon(None, None, None)?;
    ensure!(
        systemctl_property(&world.sandbox_unit_name(), "ProtectSystem")?.trim()
            == "ProtectSystem=full",
        "runtime service filesystem protection changed"
    );
    // These are service-private mounts, removed by the existing stop-daemon
    // cleanup. No additional host bind or alternate removal path is installed.
    Ok(())
}

pub(super) fn managed_deployment_runtime_cross_mount(world: &mut World) -> Result<(), String> {
    start_cross_mount(world)?;
    managed_deployment_runtime(world)
}

pub(super) fn legacy_first_apply_preservation(world: &mut World) -> Result<(), String> {
    legacy::first_apply_preservation(world)
}

pub(super) fn legacy_process_retirement(world: &mut World) -> Result<(), String> {
    legacy::process_retirement(world, true)
}

pub(super) fn legacy_stateless_process_retirement(world: &mut World) -> Result<(), String> {
    legacy::process_retirement(world, false)
}

pub(super) fn managed_deployment_runtime(world: &mut World) -> Result<(), String> {
    runtime_interruption(world, false)
}

pub(super) fn managed_deployment_runtime_busy_mount(world: &mut World) -> Result<(), String> {
    start_cross_mount(world)?;
    runtime_interruption(world, true)
}

fn runtime_interruption(world: &mut World, hold_mount: bool) -> Result<(), String> {
    let projects = world.state.join("projects");
    let project = projects.join(SLUG);
    fs::create_dir_all(&project).map_err(|e| e.to_string())?;
    fs::set_permissions(&projects, fs::Permissions::from_mode(0o751)).map_err(|e| e.to_string())?;
    chown_path(&project, world.harness.caller_uid, world.harness.caller_gid)?;
    let storage_mounts = check_storage_mounts(world)?;
    for (name, value) in [
        (
            "runtime_projects_mount_id",
            storage_mounts.projects.as_str(),
        ),
        ("runtime_native_mount_id", storage_mounts.native.as_str()),
    ] {
        world.measurements.insert(
            name.into(),
            value.parse::<u128>().map_err(|e| e.to_string())?,
        );
    }
    world.measurements.insert(
        "runtime_storage_device".into(),
        u128::from(storage_mounts.device),
    );
    let command = command_json(&fixture_command(world, &["http-server-file", "marker.txt"]))?;
    world.write_config(&format!(
        r#"schema=2
[deployment.web]
source="checkout"
domain="app"
components=["api"]
[deployment.web.component.api]
type="process"
command={command}
port=true
route=true
health={{path="/healthz",timeout_seconds=30}}
"#
    ))?;
    world.write_owned("marker.txt", "v1\n")?;
    world.git(&["add", "."])?;
    world.git(&["commit", "-qm", "first runtime"])?;
    let registered = world.call("repository.register", json!({"path":world.repo}))?;
    let repo = data(&registered)?;
    let repository = &repo["repository_id"];
    data(&world.call("project.configure",json!({
        "expected_revision":0,"name":"Runtime fixture","slug":SLUG,
        "roots":[{"kind":"source","label":"Primary","path":project}],
        "repositories":[{"name":"Fixture","repository_id":repository,"physical_repository_ids":[repository]}]
    }))?)?;
    let id = DeploymentStore::deployment_id(
        repo["worktree_id"].as_str().ok_or("missing worktree")?,
        "web",
        "checkout",
    );
    world.project_runtime = Some(Runtime::new(world, &id)?);
    let rt = world.project_runtime.as_ref().unwrap();
    let target = json!({"path":world.repo,"name":"web@checkout"});
    let first = world.call("deployment.apply", target.clone())?;
    let first = data(&first)?;
    ensure!(
        first["deployment_id"] == id && first["current_generation"] == 1,
        "wrong initial generation"
    );
    let inode = rt.check_mount()?;
    check_generation(world, &rt.native, first, "v1", "gen-1")?;
    world.write_owned("marker.txt", "v2\n")?;
    world.git(&["commit", "-qam", "second runtime"])?;
    let second = world.call("deployment.apply", target.clone())?;
    let second = data(&second)?;
    ensure!(
        second["current_generation"] == 2
            && second["previous_generation"] == 1
            && rt.check_mount()? == inode,
        "second apply replaced runtime or lost rollback"
    );
    check_generation(world, &rt.native, second, "v2", "gen-2")?;
    let rolled = world.call("deployment.rollback", target.clone())?;
    let rolled = data(&rolled)?;
    ensure!(
        rolled["current_generation"] == 3
            && rolled["rolled_back_from"] == 2
            && rt.check_mount()? == inode,
        "rollback replaced runtime or changed generation identity"
    );
    check_generation(world, &rt.native, rolled, "v1", "gen-1")?;

    // Interrupt the boot binding after a clean stop. A native file written
    // while unmounted must never be covered, even on a manual restart.
    let by_id = json!({"deployment_id":id});
    data(&world.call("deployment.stop", by_id.clone())?)?;
    // Keep an actual directory descriptor open through the first unmount.
    let reader = hold_mount
        .then(|| File::open(&rt.native))
        .transpose()
        .map_err(|e| e.to_string())?;
    rt.interrupt(&world.base, reader)?;
    let unexpected = rt.native.join("unrelated");
    fs::write(&unexpected, b"preserve").map_err(|e| e.to_string())?;
    let conflict = world.call("deployment.start", by_id.clone())?;
    ensure!(
        error_code(&conflict) == Some("configuration_conflict"),
        "restart with an occupied mountpoint returned {:?}",
        error_code(&conflict)
    );
    ensure!(
        !rt.mounted()?
            && fs::read(&unexpected).is_ok_and(|bytes| bytes == b"preserve")
            && identity(&rt.backing)? == inode,
        "restart concealed native data"
    );
    fs::remove_file(unexpected).map_err(|e| e.to_string())?;
    let resumed = world.call("deployment.start", by_id.clone())?;
    let resumed = data(&resumed)?;
    ensure!(rt.check_mount()? == inode, "retry replaced the backing");
    check_generation(world, &rt.native, resumed, "v1", "gen-1")?;
    ensure!(
        check_storage_mounts(world)? == storage_mounts,
        "service runtime mounts changed before removal"
    );
    if hold_mount {
        data(&world.call("deployment.stop", by_id.clone())?)?;
        rt.check_persistent_reader(&world.base)?;
        data(&world.call("deployment.start", by_id)?)?;
        ensure!(
            rt.check_mount()? == inode,
            "busy interruption replaced backing"
        );
    }
    let removed = world.call(
        "deployment.remove",
        json!({"deployment_id":id,"delete_data":true}),
    )?;
    data(&removed).map_err(|e| format!("runtime removal with {storage_mounts:?}: {e}"))?;
    rt.check_absent()?;
    check_git_removal(world)?;
    check_lookup_conflict(world, rt, &project, target)
}

impl Runtime {
    fn check_persistent_reader(&self, base: &Path) -> Result<(), String> {
        let reader = File::open(&self.native).map_err(|e| e.to_string())?;
        let mut pin = self.mount_pin(base)?;
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        ensure!(
            self.interrupt(base, None).is_err(),
            "a persistent reader did not block the interruption"
        );
        let mut stops = self.busy_stops(since, 2)?;
        // Replay the real retry with the optional process observation
        // absent, then challenge the service identity and exit status.
        let retry = &mut stops[4..];
        if retry[1]["_PID"] == "1" {
            retry.swap(1, 2);
        }
        retry[1]
            .as_object_mut()
            .ok_or("missing process event")?
            .remove("_COMM");
        ensure!(self.busy_stop(retry), "short-lived unmount was rejected");
        retry.swap(1, 2);
        ensure!(
            self.busy_stop(retry),
            "exit before busy message was rejected"
        );
        retry[2]["_SYSTEMD_INVOCATION_ID"] = json!("foreign");
        ensure!(!self.busy_stop(retry), "foreign unmount accepted");
        retry[2]["_SYSTEMD_INVOCATION_ID"] = retry[0]["INVOCATION_ID"].clone();
        retry.swap(1, 2);
        retry[1]["_COMM"] = json!("other");
        ensure!(!self.busy_stop(retry), "unrelated process accepted");
        retry[1]["_COMM"] = json!("umount");
        retry[2]["EXIT_STATUS"] = json!("1");
        ensure!(!self.busy_stop(retry), "unrelated failure accepted");
        retry[2]["EXIT_STATUS"] = json!("32");
        retry[3]["UNIT"] = json!("other.mount");
        ensure!(!self.busy_stop(retry), "another unit's failure accepted");
        self.check_disabled(base, &pin)?;
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        ensure!(
            self.busy_stops(after, 1).is_err(),
            "stale busy evidence accepted"
        );
        pin.mount = mount_id(&self.backing)?;
        ensure!(
            self.check_disabled(base, &pin).is_err(),
            "different mount ID accepted"
        );
        drop(reader);
        self.cleanup(base)
    }
}

fn check_lookup_conflict(
    world: &World,
    rt: &Runtime,
    project: &Path,
    target: Value,
) -> Result<(), String> {
    let outside = world.base.join("unrelated");
    fs::create_dir(&outside).map_err(|e| e.to_string())?;
    let lookups = project.join("deployments");
    if absent(&lookups) {
        fs::create_dir(&lookups).map_err(|e| e.to_string())?;
    }
    ensure!(
        lookups.is_dir() && !lookups.is_symlink(),
        "invalid lookup parent"
    );
    chown_path(&lookups, world.harness.caller_uid, world.harness.caller_gid)?;
    run_as(
        world.harness.caller_uid,
        world.harness.caller_gid,
        &lookups,
        "/usr/bin/ln",
        &[
            "-sT",
            outside.to_str().ok_or("invalid fixture path")?,
            "web",
        ],
        &world.base,
    )?;
    let mut shared = vec![
        world.repo.clone(),
        world.repo.join("marker.txt"),
        world.state.join("deployments"),
        lookups,
        PathBuf::from("/etc/systemd/system"),
    ];
    for parent in [
        world.state.join("deployments/.mount-units"),
        PathBuf::from("/etc/systemd/system/local-fs.target.wants"),
    ] {
        if !absent(&parent) {
            shared.push(parent);
        }
    }
    let before = shared
        .iter()
        .map(|p| identity(p))
        .collect::<Result<Vec<_>, _>>()?;
    let link_inode = fs::symlink_metadata(&rt.lookup)
        .map_err(|e| e.to_string())?
        .ino();
    let outside_inode = identity(&outside)?;
    let collision = world.call("deployment.apply", target)?;
    ensure!(
        error_code(&collision) == Some("configuration_conflict"),
        "expected lookup conflict, got {:?}",
        error_code(&collision)
    );
    for (path, old) in shared.iter().zip(before) {
        ensure!(
            identity(path)? == old && !path.is_symlink(),
            "lookup conflict replaced {}",
            path.display()
        );
    }
    ensure!(
        fs::read_to_string(world.repo.join("marker.txt")).is_ok_and(|s| s == "v2\n")
            && fs::symlink_metadata(&rt.lookup).is_ok_and(|st| st.ino() == link_inode)
            && identity(&outside)? == outside_inode
            && fs::read_link(&rt.lookup).is_ok_and(|p| p == outside)
            && fs::read_dir(&outside)
                .map_err(|e| e.to_string())?
                .next()
                .is_none(),
        "a conflicting deployment lookup was followed or overwritten"
    );
    fs::remove_file(&rt.lookup).map_err(|e| e.to_string())?;
    rt.check_absent()?;
    check_git_removal(world)
}
