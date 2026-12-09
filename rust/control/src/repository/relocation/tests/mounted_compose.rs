//! The host Docker daemon and PID1 must see the same fixture binds as the
//! registry. Only the observing child substitutes a private fixture fstab.
use super::*;
use crate::docker::{DockerCli, DockerControl, DockerInvocation, ExactContainerId};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

const CASE: &str = "repository::relocation::tests::mounted_compose::real_stopped_compose_retargets_a_bind_across_parent_devices_and_rolls_back";
const ROOT: &str = "DC2_TEST_COMPOSE_MOUNT_ROOT";
const DESTINATION: &str = "DC2_TEST_COMPOSE_MOUNT_DESTINATION";

fn native(path: &Path) -> (u64, u64) {
    let m = std::fs::metadata(path).unwrap();
    (m.dev(), m.ino())
}

fn command(program: &str, args: &[&str]) {
    let result = Command::new(program).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "fixture command failed: {program} {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn mount(source: &Path, target: &Path) {
    command(
        "/usr/bin/mount",
        &["--bind", source.to_str().unwrap(), target.to_str().unwrap()],
    );
}

fn unmount(target: &Path) {
    command("/usr/bin/umount", &[target.to_str().unwrap()]);
}

pub(super) struct Client {
    connection: BufReader<UnixStream>,
    old: PathBuf,
    new: PathBuf,
    backing: PathBuf,
    fstab: PathBuf,
    moved: bool,
    volume: Option<(PathBuf, PathBuf)>,
}

impl Client {
    pub(super) fn world() -> (World, Self) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        let destination = PathBuf::from(std::env::var_os(DESTINATION).unwrap());
        assert_ne!(
            std::fs::read_link("/proc/self/ns/mnt").unwrap(),
            std::fs::read_link("/proc/1/ns/mnt").unwrap()
        );
        let mut world = World::with_temporary(tempfile::tempdir_in(&root).unwrap());
        // The host helper owns deletion after all mounts have been retired.
        // A failing child must never recursively clean a still-mounted source.
        world._temporary.disable_cleanup(true);
        world.new = destination.join("checkout");
        world.request.new_path = world.new.to_string_lossy().into_owned();
        super::compose_journey::declare_copy_destination(&world, &destination);
        let old = world.old.clone();
        let backing = old.with_file_name("backing");
        let new = world.new.clone();
        let fstab = world._temporary.path().join("fixture-fstab");
        let mut client = Self {
            connection: BufReader::new(UnixStream::connect(root.join("operator.sock")).unwrap()),
            old,
            new,
            backing,
            fstab,
            moved: false,
            volume: None,
        };
        client.call(serde_json::json!({"action":"initialize","world":world._temporary.path()}));
        mount(&client.backing, &client.old);
        client.write_fstab(&client.old);
        mount(&client.fstab, Path::new("/etc/fstab"));
        assert_eq!(native(&client.old), native(&client.backing));
        assert_ne!(
            native(&client.backing).0,
            native(destination.as_path()).0,
            "this is a bind retarget across different parent devices, not a copy"
        );
        (world, client)
    }

    fn call(&mut self, request: serde_json::Value) {
        let stream = self.connection.get_mut();
        serde_json::to_writer(&mut *stream, &request).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut reply = String::new();
        assert_ne!(self.connection.read_line(&mut reply).unwrap(), 0);
        assert_eq!(reply.trim(), "ok");
    }

    fn write_fstab(&self, endpoint: &Path) {
        let mut lines = format!(
            "{} {} none bind,nofail 0 0\n",
            self.backing.display(),
            endpoint.display()
        );
        if let Some((backing, target)) = &self.volume {
            lines.push_str(&format!(
                "{} {} none bind,nofail 0 0\n",
                backing.display(),
                target.display()
            ));
        }
        std::fs::write(&self.fstab, lines).unwrap();
        std::fs::set_permissions(&self.fstab, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    pub(super) fn mount_named_volume(&mut self, original: &ExactContainerId) {
        let info = DockerCli::system().inspect(original).unwrap();
        let data = info["Mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["Type"] == "volume" && m["Destination"] == "/var/lib/postgresql/data")
            .unwrap();
        let target = PathBuf::from(data["Source"].as_str().unwrap());
        assert_eq!(target.file_name().unwrap(), "_data");
        let alias = self.fstab.with_file_name("volume-parent");
        std::fs::create_dir(&alias).unwrap();
        mount(target.parent().unwrap(), &alias);
        let backing = alias.join("_data");
        mount(&backing, &target);
        assert!(super::super::preserved_payload_fingerprint(&target).is_err());
        assert!(
            super::super::preserved_volume_fingerprint(&target).is_err(),
            "an undeclared mount must remain refused"
        );
        self.volume = Some((backing.clone(), target.clone()));
        self.write_fstab(&self.old);
        let digest = super::super::preserved_volume_fingerprint(&target).unwrap();
        let wrong = self.fstab.with_file_name("wrong-backing");
        std::fs::create_dir(&wrong).unwrap();
        mount(&wrong, &target);
        assert!(
            super::super::preserved_volume_fingerprint(&target).is_err(),
            "a substituted volume must remain refused"
        );
        unmount(&target);
        let shadow = target.join("shadowed");
        std::fs::create_dir(&shadow).unwrap();
        mount(&wrong, &shadow);
        assert!(
            super::super::preserved_volume_fingerprint(&target).is_err(),
            "a nested mount visible only at the Docker volume endpoint must be refused"
        );
        unmount(&shadow);
        std::fs::remove_dir(&shadow).unwrap();
        assert_eq!(
            super::super::preserved_volume_fingerprint(&target).unwrap(),
            digest
        );
    }

    pub(super) fn release_volume(&mut self) {
        if let Some((backing, target)) = self.volume.take() {
            unmount(&target);
            unmount(backing.parent().unwrap());
        }
    }

    pub(super) fn retarget(&mut self, world: &World) {
        let identity = native(&world.old.join("data/valuable"));
        unmount(&self.old);
        self.call(serde_json::json!({"action":"retarget"}));
        mount(&self.backing, &self.new);
        self.moved = true;
        self.write_fstab(&self.new);
        assert!(!self.old.exists());
        assert_eq!(native(&world.new.join("data/valuable")), identity);
        assert_eq!(native(&world.new), native(&self.backing));
        assert_eq!(
            native(&Path::new("/proc/1/root").join(world.new.strip_prefix("/").unwrap())),
            native(&self.backing)
        );
    }

    pub(super) fn assert_container(&self, endpoint: &Path, id: &ExactContainerId) {
        for (inside, relative) in [
            ("/data/valuable", "data/valuable"),
            ("/readonly/config", "readonly/config"),
        ] {
            let expected = native(&self.backing.join(relative));
            assert_eq!(native(&endpoint.join(relative)), expected);
            assert_eq!(
                native(
                    &Path::new("/proc/1/root")
                        .join(endpoint.strip_prefix("/").unwrap())
                        .join(relative)
                ),
                expected
            );
            let output = DockerCli::system()
                .invoke(
                    DockerInvocation::new(
                        vec![
                            "exec".into(),
                            id.as_str().into(),
                            "stat".into(),
                            "-c".into(),
                            "%d:%i".into(),
                            inside.into(),
                        ],
                        Duration::from_secs(30),
                    )
                    .unwrap(),
                )
                .unwrap();
            assert!(output.success());
            assert_eq!(
                output.stdout.trim(),
                format!("{}:{}", expected.0, expected.1),
                "Docker must read the exact backing file through the host-visible bind"
            );
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // A failed fixture can have already retired its Docker volume path.
        // Exiting the private child namespace drops its mounts and the host
        // parent always performs its own marker-bound unit cleanup.
        if std::thread::panicking() {
            return;
        }
        self.release_volume();
        unmount(if self.moved { &self.new } else { &self.old });
        unmount(Path::new("/etc/fstab"));
        self.call(serde_json::json!({"action":"finish"}));
    }
}

struct Host {
    root: PathBuf,
    destination: PathBuf,
    endpoints: Option<(PathBuf, PathBuf, PathBuf)>,
    units: Vec<(String, Vec<u8>)>,
    identity: Option<(u64, u64)>,
    fstab: Vec<u8>,
}

impl Host {
    fn start(&mut self, world: &Path) {
        assert!(self.endpoints.is_none());
        assert_eq!(world.parent(), Some(self.root.as_path()));
        assert_eq!(std::fs::canonicalize(world).unwrap(), world);
        let old = world.join("old");
        let backing = world.join("backing");
        let new = self.destination.join("checkout");
        assert!(!new.exists() && !backing.exists());
        std::fs::rename(&old, &backing).unwrap();
        std::fs::create_dir(&old).unwrap();
        self.identity = Some(native(&backing));
        self.endpoints = Some((old.clone(), new.clone(), backing.clone()));
        for endpoint in [&old, &new] {
            let escaped = Command::new("/usr/bin/systemd-escape")
                .args(["--path", "--suffix=mount"])
                .arg(endpoint)
                .output()
                .unwrap();
            assert!(escaped.status.success());
            let unit = String::from_utf8(escaped.stdout).unwrap().trim().to_owned();
            let bytes = format!("[Unit]\nDescription=DevCoordinator2 marker-bound Compose fixture {}\n[Mount]\nWhat={}\nWhere={}\nType=none\nOptions=bind\n", self.root.display(), backing.display(), endpoint.display()).into_bytes();
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(Path::new("/run/systemd/system").join(&unit))
                .unwrap();
            file.write_all(&bytes).unwrap();
            file.sync_all().unwrap();
            self.units.push((unit, bytes));
        }
        command("/usr/bin/systemctl", &["daemon-reload"]);
        command("/usr/bin/systemctl", &["start", &self.units[0].0]);
        assert_eq!(native(&old), self.identity.unwrap());
    }

    fn retarget(&self) {
        let (old, new, backing) = self.endpoints.as_ref().unwrap();
        assert_eq!(Some(native(old)), self.identity);
        assert_eq!(Some(native(backing)), self.identity);
        command("/usr/bin/systemctl", &["stop", &self.units[0].0]);
        std::fs::remove_dir(old).unwrap();
        std::fs::create_dir(new).unwrap();
        command("/usr/bin/systemctl", &["start", &self.units[1].0]);
        assert_eq!(Some(native(new)), self.identity);
    }

    fn cleanup(&mut self) {
        if let Some((old, new, backing)) = &self.endpoints {
            assert_eq!(Some(native(backing)), self.identity);
            for (unit, bytes) in &self.units {
                assert_eq!(
                    std::fs::read(Path::new("/run/systemd/system").join(unit)).unwrap(),
                    *bytes,
                    "only exact marker-bound fixture units may be stopped"
                );
                command("/usr/bin/systemctl", &["stop", unit]);
            }
            // A real reversal restores the original endpoint and inode before
            // the finite fixture finally retires both bindings.
            if !old.exists() {
                std::fs::create_dir(old).unwrap();
            }
            command("/usr/bin/systemctl", &["start", &self.units[0].0]);
            assert_eq!(Some(native(old)), self.identity);
            command("/usr/bin/systemctl", &["stop", &self.units[0].0]);
            let targets = crate::storage::fs::mount_targets().unwrap();
            assert!(!targets.iter().any(|target| target == old || target == new));
        }
        for (unit, bytes) in self.units.drain(..) {
            let path = Path::new("/run/systemd/system").join(unit);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            std::fs::remove_file(path).unwrap();
        }
        command("/usr/bin/systemctl", &["daemon-reload"]);
        assert_eq!(
            std::fs::read("/etc/fstab").unwrap(),
            self.fstab,
            "the live fstab must be byte-for-byte unchanged"
        );
        self.endpoints = None;
    }
}

#[test]
#[ignore = "root PID1 namespace, real Git/PostgreSQL/Docker/systemd; reserved 30750-30799 and 172.16.250.0/24"]
fn real_stopped_compose_retargets_a_bind_across_parent_devices_and_rolls_back() {
    mounted_journey(CASE, false);
}

#[test]
#[ignore = "root PID1 namespace, real Git/PostgreSQL/Docker/systemd; reserved 30750-30799 and 172.16.250.0/24"]
fn already_absent_database_keeps_its_volume_and_dependency_bindings() {
    mounted_journey(
        "repository::relocation::tests::mounted_compose::already_absent_database_keeps_its_volume_and_dependency_bindings",
        true,
    );
}

fn mounted_journey(case: &str, missing: bool) {
    if std::env::var_os(ROOT).is_some() {
        super::compose_journey::journeys(true, missing);
        return;
    }
    caller();
    assert_eq!(
        std::fs::read_link("/proc/self/ns/mnt").unwrap(),
        std::fs::read_link("/proc/1/ns/mnt").unwrap()
    );
    let root = tempfile::Builder::new()
        .prefix("devcoordinator2-rustint-compose-mount-")
        .tempdir_in("/tmp")
        .unwrap()
        .keep();
    let destination = tempfile::Builder::new()
        .prefix("devcoordinator2-rustint-compose-mount-")
        .tempdir_in("/dev/shm")
        .unwrap()
        .keep();
    for path in [&root, &destination] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o711)).unwrap();
    }
    std::fs::write(
        root.join("fixture-marker"),
        destination.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    std::fs::write(
        destination.join("fixture-marker"),
        root.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let listener = UnixListener::bind(root.join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = Command::new("/usr/bin/unshare")
        .args(["--mount", "--propagation", "private"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            case,
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(ROOT, &root)
        .env(DESTINATION, &destination)
        .spawn()
        .unwrap();
    let mut host = Host {
        root: root.clone(),
        destination: destination.clone(),
        endpoints: None,
        units: vec![],
        identity: None,
        fstab: std::fs::read("/etc/fstab").unwrap(),
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "fixture child exited before connecting"
                    );
                    assert!(
                        std::time::Instant::now() < deadline,
                        "fixture child did not connect"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("fixture socket failed: {e}"),
            }
        };
        connection
            .set_read_timeout(Some(Duration::from_secs(600)))
            .unwrap();
        let mut reader = BufReader::new(connection);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            match request["action"].as_str().unwrap() {
                "initialize" => host.start(Path::new(request["world"].as_str().unwrap())),
                "retarget" => host.retarget(),
                "finish" => host.cleanup(),
                _ => panic!("unknown fixture operator action"),
            }
            reader.get_mut().write_all(b"ok\n").unwrap();
            reader.get_mut().flush().unwrap();
        }
    }));
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    host.cleanup();
    assert_eq!(
        std::fs::read(root.join("fixture-marker")).unwrap(),
        destination.as_os_str().as_encoded_bytes()
    );
    assert_eq!(
        std::fs::read(destination.join("fixture-marker")).unwrap(),
        root.as_os_str().as_encoded_bytes()
    );
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&destination).unwrap();
    assert!(
        result.is_ok() && status.success(),
        "marker-bound mounted Compose journey failed"
    );
}
