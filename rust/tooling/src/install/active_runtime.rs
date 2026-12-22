//! Root-local reconciliation of an already running, independently reproduced
//! four-binary release. This changes only runtime metadata, never authority.
use super::*;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::collections::BTreeSet;

const ADOPTIONS: &str = "active-runtime-adoptions";
const RECEIPT: &str = "adoption.json";

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub installed_manifest: PathBuf,
    pub rebuilt_manifest: PathBuf,
    pub runtime_dir: PathBuf,
    pub systemctl: PathBuf,
    pub daemon_unit: String,
    pub cli_link: PathBuf,
    pub tooling_link: PathBuf,
    pub instance_env: PathBuf,
    pub database_config: PathBuf,
    pub authority_marker: PathBuf,
    pub edge_env: PathBuf,
    pub postgres_account: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            installed_manifest: "/etc/devcoordinator2/install-manifest.json".into(),
            rebuilt_manifest: PathBuf::new(),
            runtime_dir: "/run/devcoordinator2".into(),
            systemctl: "/usr/bin/systemctl".into(),
            daemon_unit: "devcoordinator2.service".into(),
            cli_link: "/usr/local/bin/devcoordinator2".into(),
            tooling_link: "/usr/local/bin/devcoordinator2-tooling".into(),
            instance_env: "/etc/devcoordinator2/instance.env".into(),
            database_config: "/etc/devcoordinator2/postgres.json".into(),
            authority_marker: "/var/lib/devcoordinator2-postgres/authority-current.json".into(),
            edge_env: "/etc/devcoordinator2/edge.env".into(),
            postgres_account: "devcoordinator2-pg".into(),
        }
    }
}

pub fn host_config(rebuilt_manifest: PathBuf) -> Result<Config, String> {
    require_root()?;
    let mut config = Config {
        rebuilt_manifest,
        ..Default::default()
    };
    let database =
        devcoordinator2_control::database::DatabaseConfig::from_file(&config.database_config)
            .map_err(|_| "selected private authority configuration is unavailable")?;
    config.authority_marker = database
        .data_directory
        .as_ref()
        .and_then(|data| data.parent())
        .ok_or("selected authority has no declared physical data parent")?
        .join("authority-current.json");
    Ok(config)
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct FileProof {
    path: PathBuf,
    device: u64,
    inode: u64,
    bytes: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    sha256: String,
}
impl FileProof {
    fn same_contents(&self, other: &Self) -> bool {
        self.path == other.path
            && self.bytes == other.bytes
            && self.mode == other.mode
            && self.uid == other.uid
            && self.gid == other.gid
            && self.sha256 == other.sha256
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct DirectoryProof {
    path: PathBuf,
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct DatabaseOwnerProof {
    parent: DirectoryProof,
    data: DirectoryProof,
    uid: u32,
    gid: u32,
    postmaster: u32,
    process_start: String,
    pid_file: FileProof,
}
impl DatabaseOwnerProof {
    fn same_instance(&self, other: &Self) -> bool {
        self.parent == other.parent
            && self.data == other.data
            && self.uid == other.uid
            && self.gid == other.gid
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LinkProof {
    path: PathBuf,
    target: PathBuf,
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct RuntimeProof {
    unit: String,
    pid: u32,
    process_start: String,
    executable: FileProof,
    fragment: FileProof,
    dropins: Vec<FileProof>,
    unit_properties_sha256: String,
    cli: LinkProof,
    tooling: LinkProof,
    executor: FileProof,
    binaries: Vec<FileProof>,
    edge_revision: String,
    database_config: PathBuf,
    instance_env: PathBuf,
}
impl RuntimeProof {
    fn same_selection(&self, other: &Self) -> bool {
        let link = |left: &LinkProof, right: &LinkProof| {
            left.path == right.path
                && left.target == right.target
                && left.uid == right.uid
                && left.gid == right.gid
        };
        self.unit == other.unit
            && self.executable == other.executable
            && self.unit_properties_sha256 == other.unit_properties_sha256
            && self.fragment.same_contents(&other.fragment)
            && self.dropins.len() == other.dropins.len()
            && self
                .dropins
                .iter()
                .zip(&other.dropins)
                .all(|(left, right)| left.same_contents(right))
            && link(&self.cli, &other.cli)
            && link(&self.tooling, &other.tooling)
            && self.executor == other.executor
            && self.binaries == other.binaries
            && self.edge_revision == other.edge_revision
            && self.database_config == other.database_config
            && self.instance_env == other.instance_env
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct AuthorityProof {
    marker: FileProof,
    database_config: FileProof,
    instance_env: FileProof,
    edge_env: FileProof,
    transaction: PathBuf,
    snapshot: FileProof,
    completion: FileProof,
    completion_kind: String,
    source_commit: String,
    database_name: String,
    transaction_directories: Vec<DirectoryProof>,
    database_owner: DatabaseOwnerProof,
}
impl AuthorityProof {
    fn same_contents(&self, other: &Self) -> bool {
        self.transaction == other.transaction
            && self.source_commit == other.source_commit
            && self.database_name == other.database_name
            && self.completion_kind == other.completion_kind
            && self.transaction_directories == other.transaction_directories
            && self.database_owner.same_instance(&other.database_owner)
            && [
                &self.marker,
                &self.database_config,
                &self.instance_env,
                &self.edge_env,
                &self.snapshot,
                &self.completion,
            ]
            .into_iter()
            .zip([
                &other.marker,
                &other.database_config,
                &other.instance_env,
                &other.edge_env,
                &other.snapshot,
                &other.completion,
            ])
            .all(|(left, right)| left.same_contents(right))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    schema: u8,
    config: Config,
    previous_manifest: FileProof,
    previous_manifest_base64: String,
    rebuilt_manifest: FileProof,
    reference_binaries: Vec<FileProof>,
    runtime: RuntimeProof,
    authority: AuthorityProof,
    adopted_manifest: InstallManifest,
    canonical_commit: String,
    canonical_identity: (u64, u64),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Adoption {
    schema: u8,
    digest: String,
    plan: Plan,
    installed_sha256: String,
}

fn require_root() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("active-runtime reconciliation requires the root installer".into());
    }
    Ok(())
}

fn exact_directory(path: &Path) -> Result<File, String> {
    devcoordinator2_control::storage::fs::open_directory(path)
        .map_err(|_| "runtime reconciliation directory is unavailable or follows a symlink".into())
}

fn root_chain(path: &Path, private: bool) -> Result<(), String> {
    let mut seen_private = !private;
    for parent in path.ancestors().skip(1) {
        let file = exact_directory(parent)?;
        let m = file
            .metadata()
            .map_err(|_| "reconciliation parent metadata unavailable")?;
        if m.uid() != 0 || m.mode() & 0o022 != 0 {
            return Err(
                "reconciliation trust anchor requires root-owned non-writable parents".into(),
            );
        }
        seen_private |= m.mode() & 0o077 == 0;
    }
    if !seen_private {
        return Err("independent rebuilt evidence requires a root-private parent".into());
    }
    Ok(())
}

fn file_proof(path: &Path, private: bool, protected: bool) -> Result<FileProof, String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err("reconciliation requires exact absolute file paths".into());
    }
    exact_directory(path.parent().ok_or("reconciliation file has no parent")?)?;
    let m = validate_regular(path, false)?;
    if private && (m.uid() != 0 || m.mode() & 0o077 != 0) {
        return Err("reconciliation evidence must be a root-owned private regular file".into());
    }
    if protected {
        root_chain(path, false)?;
        if m.uid() != 0 || m.mode() & 0o022 != 0 {
            return Err("reconciliation evidence is writable outside root ownership".into());
        }
    }
    let sha256 = hash_file(path)?;
    let after = validate_regular(path, false)?;
    if (m.dev(), m.ino(), m.len(), m.mtime_nsec(), m.ctime_nsec())
        != (
            after.dev(),
            after.ino(),
            after.len(),
            after.mtime_nsec(),
            after.ctime_nsec(),
        )
    {
        return Err("reconciliation file changed during verification".into());
    }
    Ok(FileProof {
        path: path.into(),
        device: m.dev(),
        inode: m.ino(),
        bytes: m.len(),
        mode: m.mode(),
        uid: m.uid(),
        gid: m.gid(),
        sha256,
    })
}

fn bounded_private(path: &Path) -> Result<Vec<u8>, String> {
    let proof = file_proof(path, true, true)?;
    if proof.bytes > 2 * 1024 * 1024 {
        return Err("runtime reconciliation evidence exceeds its fixed bound".into());
    }
    let bytes = std::fs::read(path)
        .map_err(|_| "runtime reconciliation private evidence cannot be read")?;
    if hex(&Sha256::digest(&bytes)) != proof.sha256 {
        return Err("runtime reconciliation evidence changed".into());
    }
    Ok(bytes)
}

#[cfg(test)]
fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&bounded_private(path)?)
        .map_err(|_| "runtime reconciliation private document is invalid".into())
}

fn transaction_directories(path: &Path) -> Result<Vec<DirectoryProof>, String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err("marker-selected authority transaction path is invalid".into());
    }
    let mut proofs = Vec::new();
    for parent in path.ancestors() {
        let m = exact_directory(parent)?
            .metadata()
            .map_err(|_| "authority transaction directory identity unavailable")?;
        proofs.push(DirectoryProof {
            path: parent.into(),
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
        });
    }
    if proofs
        .first()
        .is_none_or(|leaf| leaf.uid != 0 || leaf.mode & 0o7777 != 0o700)
    {
        return Err("marker-selected authority transaction leaf must remain root-private".into());
    }
    Ok(proofs)
}

fn transaction_record(transaction: &Path, name: &str) -> Result<(FileProof, Value), String> {
    if !matches!(
        name,
        "installation-snapshot.json" | "retirement-pending.json" | "finalization.json"
    ) {
        return Err("unsupported marker-selected transaction record".into());
    }
    transaction_directories(transaction)?;
    let path = transaction.join(name);
    let proof = file_proof(&path, true, false)?;
    if proof.bytes > 2 * 1024 * 1024 {
        return Err("marker-selected authority record exceeds its fixed bound".into());
    }
    let bytes =
        std::fs::read(&path).map_err(|_| "marker-selected authority record cannot be read")?;
    if hex(&Sha256::digest(&bytes)) != proof.sha256 {
        return Err("marker-selected authority record changed".into());
    }
    Ok((
        proof,
        serde_json::from_slice(&bytes).map_err(|_| "marker-selected authority record invalid")?,
    ))
}

fn digest<T: Serialize>(value: &T) -> Result<String, String> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(value).map_err(
        |_| "runtime reconciliation proof cannot be encoded",
    )?)))
}

fn link(path: &Path, target: &Path) -> Result<LinkProof, String> {
    root_chain(path, false)?;
    let m = path
        .symlink_metadata()
        .map_err(|_| "installed runtime link unavailable")?;
    let selected = std::fs::read_link(path)
        .map_err(|_| "installed runtime pointer must be a direct symlink")?;
    if !m.file_type().is_symlink() || m.uid() != 0 || selected != target {
        return Err("installed runtime link does not select the actual active bundle".into());
    }
    Ok(LinkProof {
        path: path.into(),
        target: selected,
        device: m.dev(),
        inode: m.ino(),
        uid: m.uid(),
        gid: m.gid(),
    })
}

fn unit(config: &Config, runner: &dyn CommandRunner) -> Result<BTreeMap<String, String>, String> {
    if !config.daemon_unit.ends_with(".service")
        || !config
            .daemon_unit
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@'))
    {
        return Err("runtime reconciliation requires one exact daemon unit".into());
    }
    let output=runner.run(&CommandRequest {program:config.systemctl.clone(),args:["show",&config.daemon_unit,"--no-pager","--property=LoadState,ActiveState,MainPID,ExecStart,FragmentPath,DropInPaths,NeedDaemonReload"].into_iter().map(OsString::from).collect(),environment:BTreeMap::new(),clear_environment:true})?;
    if !output.success || output.stdout_truncated || output.stderr_truncated {
        return Err("actual daemon unit selection cannot be verified".into());
    }
    let values = output
        .stdout
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect::<BTreeMap<_, _>>();
    if values.get("LoadState").map(String::as_str) != Some("loaded")
        || values.get("ActiveState").map(String::as_str) != Some("active")
        || values.get("NeedDaemonReload").map(String::as_str) != Some("no")
    {
        return Err("actual daemon unit is not stable, loaded and active".into());
    }
    Ok(values)
}

fn process_start(pid: u32) -> Result<String, String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| "active daemon process identity unavailable")?;
    text.rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        .map(str::to_owned)
        .ok_or_else(|| "active daemon process identity is invalid".into())
}

fn active(
    config: &Config,
    rebuilt: &InstallManifest,
    runner: &dyn CommandRunner,
) -> Result<(RuntimeProof, InstallManifest), String> {
    let values = unit(config, runner)?;
    let pid = values
        .get("MainPID")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 1)
        .ok_or("actual daemon unit has no stable MainPID")?;
    let start = process_start(pid)?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map_err(|_| "active daemon credentials cannot be inspected")?;
    if status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .is_none_or(|values| values.split_whitespace().collect::<Vec<_>>() != ["0", "0", "0", "0"])
    {
        return Err("actual selected daemon process does not run as the root authority".into());
    }
    let environment = std::fs::read(format!("/proc/{pid}/environ"))
        .map_err(|_| "active daemon's selected authority pointers cannot be inspected")?;
    if environment.len() > 1024 * 1024 {
        return Err("active daemon environment exceeds its bounded observation".into());
    }
    let selected = |key: &[u8]| -> Result<Option<PathBuf>, String> {
        let values = environment
            .split(|byte| *byte == 0)
            .filter_map(|entry| entry.strip_prefix(key))
            .collect::<Vec<_>>();
        if values.len() > 1 {
            return Err("active daemon has duplicate authority-selection pointers".into());
        }
        values
            .first()
            .map(|value| {
                std::str::from_utf8(value)
                    .map(PathBuf::from)
                    .map_err(|_| "active daemon authority pointer is invalid".into())
            })
            .transpose()
    };
    let selected_database = selected(b"DEVCOORDINATOR2_DATABASE_CONFIG=")?
        .ok_or("active daemon has no selected private authority configuration")?;
    let selected_instance = selected(b"DEVCOORDINATOR2_INSTANCE_ENV=")?
        .unwrap_or_else(|| PathBuf::from("/etc/devcoordinator2/instance.env"));
    if selected_database != config.database_config
        || selected_instance != config.instance_env
        || selected(b"DEVCOORDINATOR2_ROOT_EXECUTOR=")?.is_some()
    {
        return Err(
            "active daemon authority or executor selection differs from the reviewed installation"
                .into(),
        );
    }
    let proc_path = PathBuf::from(format!("/proc/{pid}/exe"));
    let executable =
        std::fs::read_link(&proc_path).map_err(|_| "active daemon executable is unavailable")?;
    if !executable.is_absolute() || executable.file_name() != Some(OsStr::new("devcoordinator2")) {
        return Err("actual daemon executable is not the expected release binary".into());
    }
    let selection = values
        .get("ExecStart")
        .ok_or("actual daemon unit has no ExecStart")?;
    if !selection.contains(&format!("path={} ;", executable.display())) {
        return Err("actual daemon unit and live executable select different binaries".into());
    }
    let process = std::fs::metadata(&proc_path)
        .map_err(|_| "active daemon native executable identity unavailable")?;
    let mut manifest = rebuilt.clone();
    manifest.binaries.clear();
    let mut binaries = Vec::new();
    let bundle = executable
        .parent()
        .ok_or("active release bundle has no parent")?;
    exact_directory(bundle)?;
    for reference in &rebuilt.binaries {
        let path = bundle.join(&reference.name);
        let proof = file_proof(&path, false, false)?;
        if proof.sha256 != reference.sha256 || proof.bytes != reference.bytes {
            return Err("active release differs from the independent rebuilt reference".into());
        }
        manifest.binaries.push(BinaryReceipt {
            path: path_text(&path)?,
            ..reference.clone()
        });
        binaries.push(proof);
    }
    if verify_manifest_binaries(&manifest, runner)? != manifest.binaries {
        return Err("active release binary stamps do not match the rebuilt source".into());
    }
    let exe = binaries
        .iter()
        .find(|file| file.path == executable)
        .ok_or("active executable is outside the selected four-binary bundle")?
        .clone();
    if (exe.device, exe.inode) != (process.dev(), process.ino())
        || process.uid() != 0 && exe.uid != process.uid()
    {
        return Err("active executable inode differs from the unit's installed path".into());
    }
    let executor = binaries
        .iter()
        .find(|file| file.path.file_name() == Some(OsStr::new("devcoordinator2-executor")))
        .ok_or("active bundle has no executor")?
        .clone();
    let cli = link(&config.cli_link, &executable)?;
    let tooling = link(
        &config.tooling_link,
        &bundle.join("devcoordinator2-tooling"),
    )?;
    let fragment = PathBuf::from(
        values
            .get("FragmentPath")
            .ok_or("actual unit fragment unavailable")?,
    );
    let fragment = file_proof(&fragment, false, true)?;
    let dropins = values
        .get("DropInPaths")
        .ok_or("actual unit drop-in inventory unavailable")?
        .split_whitespace()
        .map(|path| file_proof(Path::new(path), false, true))
        .collect::<Result<Vec<_>, _>>()?;
    let edge = std::fs::read_to_string(&config.edge_env)
        .map_err(|_| "edge source identity is unavailable")?;
    let revisions = edge
        .lines()
        .filter_map(|line| line.strip_prefix("EDGE_UI_SOURCE_REVISION="))
        .collect::<Vec<_>>();
    if revisions.len() != 1 || revisions[0] != format!("git:{}", rebuilt.source_commit) {
        return Err("edge source revision differs from the actual rebuilt runtime".into());
    }
    let mut stable_values = values.clone();
    stable_values.remove("MainPID");
    if let Some(execution) = stable_values.get_mut("ExecStart") {
        *execution = execution
            .split(" ; start_time=")
            .next()
            .unwrap_or(execution)
            .to_owned();
    }
    if process_start(pid)? != start
        || unit(config, runner)? != values
        || std::fs::read_link(&proc_path).ok().as_deref() != Some(executable.as_path())
        || std::fs::metadata(&proc_path)
            .ok()
            .is_none_or(|metadata| (metadata.dev(), metadata.ino()) != (exe.device, exe.inode))
    {
        return Err("active process or unit changed during reconciliation".into());
    }
    Ok((
        RuntimeProof {
            unit: config.daemon_unit.clone(),
            pid,
            process_start: start,
            executable: exe,
            fragment,
            dropins,
            unit_properties_sha256: digest(&stable_values)?,
            cli,
            tooling,
            executor,
            binaries,
            edge_revision: revisions[0].into(),
            database_config: selected_database,
            instance_env: selected_instance,
        },
        manifest,
    ))
}

fn database_owner(
    config: &Config,
    data: &Path,
    backend: u32,
) -> Result<DatabaseOwnerProof, String> {
    let account = account_by_name(&config.postgres_account)?;
    if account.uid == 0 {
        return Err("selected PostgreSQL service principal must be non-root".into());
    }
    let observe = |path: &Path| -> Result<DirectoryProof, String> {
        let m = exact_directory(path)?
            .metadata()
            .map_err(|_| "selected database directory identity unavailable")?;
        Ok(DirectoryProof {
            path: path.into(),
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
        })
    };
    let parent_path = data
        .parent()
        .ok_or("selected database has no physical parent")?;
    // Only this exact marker parent may use the existing installer-managed PG
    // account. Its ancestors retain the ordinary root-owned trust boundary.
    root_chain(parent_path, false)?;
    let parent = observe(parent_path)?;
    let directory = observe(data)?;
    let owned = |proof: &DirectoryProof| {
        proof.uid == account.uid && proof.gid == account.gid && proof.mode & 0o7777 == 0o700
    };
    if !owned(&directory) || (!owned(&parent) && (parent.uid != 0 || parent.mode & 0o022 != 0)) {
        return Err("selected database parent/data owner does not match its approved PostgreSQL service principal".into());
    }
    let pid_path = data.join("postmaster.pid");
    let pid_file = file_proof(&pid_path, false, false)?;
    if pid_file.uid != account.uid
        || pid_file.gid != account.gid
        || pid_file.mode & 0o7777 != 0o600
        || pid_file.bytes > 8192
    {
        return Err(
            "selected PostgreSQL process identity file is not private and service-owned".into(),
        );
    }
    let bytes =
        std::fs::read(&pid_path).map_err(|_| "selected PostgreSQL process identity unavailable")?;
    if hex(&Sha256::digest(&bytes)) != pid_file.sha256 {
        return Err("selected PostgreSQL process identity changed".into());
    }
    let postmaster = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.lines().next())
        .and_then(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 1)
        .ok_or("selected PostgreSQL postmaster identity is invalid")?;
    let start = process_start(postmaster)?;
    // A least-privileged SQL role cannot necessarily SHOW data_directory.
    // Linux binds the selected postmaster's actual cwd to the same opened
    // physical data directory, independently of a copied PID-file pathname.
    let cwd = PathBuf::from(format!("/proc/{postmaster}/cwd"));
    let current_data = std::fs::metadata(&cwd)
        .map_err(|_| "selected PostgreSQL physical working directory unavailable")?;
    if (current_data.dev(), current_data.ino()) != (directory.device, directory.inode)
        || std::fs::read_link(&cwd).ok().as_deref() != Some(data)
    {
        return Err("selected PostgreSQL process uses a different physical data directory".into());
    }
    let backend_stat = std::fs::read_to_string(format!("/proc/{backend}/stat"))
        .map_err(|_| "selected database backend identity unavailable")?;
    if backend_stat
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(1))
        .and_then(|pid| pid.parse::<u32>().ok())
        != Some(postmaster)
    {
        return Err("selected database backend belongs to another PostgreSQL instance".into());
    }
    let status = std::fs::read_to_string(format!("/proc/{postmaster}/status"))
        .map_err(|_| "selected PostgreSQL service principal cannot be inspected")?;
    for (key, expected) in [("Uid:", account.uid), ("Gid:", account.gid)] {
        if status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .is_none_or(|values| {
                let values = values.split_whitespace().collect::<Vec<_>>();
                values.len() != 4
                    || values
                        .iter()
                        .any(|value| value.parse::<u32>().ok() != Some(expected))
            })
        {
            return Err(
                "selected PostgreSQL process does not use the approved service principal".into(),
            );
        }
    }
    if process_start(postmaster)? != start
        || file_proof(&pid_path, false, false)? != pid_file
        || observe(parent_path)? != parent
        || observe(data)? != directory
        || std::fs::metadata(&cwd).ok().is_none_or(|metadata| {
            (metadata.dev(), metadata.ino()) != (directory.device, directory.inode)
        })
    {
        return Err("selected PostgreSQL native identity changed during inspection".into());
    }
    Ok(DatabaseOwnerProof {
        parent,
        data: directory,
        uid: account.uid,
        gid: account.gid,
        postmaster,
        process_start: start,
        pid_file,
    })
}

fn authority(config: &Config, expected: &InstallManifest) -> Result<AuthorityProof, String> {
    let db_config = file_proof(&config.database_config, true, true)?;
    let selected =
        devcoordinator2_control::database::DatabaseConfig::from_file(&config.database_config)
            .map_err(|_| "selected private authority configuration invalid")?;
    let data = selected
        .data_directory
        .as_ref()
        .ok_or("selected authority configuration has no data directory")?;
    if data
        .parent()
        .map(|parent| parent.join("authority-current.json"))
        != Some(config.authority_marker.clone())
    {
        return Err("selected authority marker belongs to another data directory".into());
    }
    let database = devcoordinator2_control::database::Database::connect_existing(&selected)
        .map_err(|_| "selected authority cannot be independently observed")?;
    let (name,actual_data,backend)=database.read(|connection| {
        let name=connection.query_row("SELECT current_database()",[],|row|row.get::<_,String>(0))?;
        let backend=connection.query_row("SELECT pg_backend_pid()",[],|row|row.get::<_,i32>(0))?;
        let data=match connection.query_row("SHOW data_directory",[],|row|row.get::<_,String>(0)) {
            Ok(data)=>Some(data),
            Err(devcoordinator2_control::database::Error::Postgres(error)) if error.code().is_some_and(|code|code.code()=="42501")=>None,
            Err(error)=>return Err(error.into()),
        };
        Ok((name,data,backend))
    }).map_err(|_:devcoordinator2_control::database::DatabaseError|"selected authority identity cannot be read")?;
    if actual_data.as_deref().is_some_and(|actual| {
        Path::new(actual).canonicalize().ok().as_deref() != Some(data.as_path())
    }) {
        return Err("selected PostgreSQL process uses a different physical data directory".into());
    }
    let database_owner = database_owner(
        config,
        data,
        u32::try_from(backend).map_err(|_| "selected database backend identity invalid")?,
    )?;
    let marker = file_proof(&config.authority_marker, true, false)?;
    if marker.mode & 0o7777 != 0o600 || marker.bytes > 2 * 1024 * 1024 {
        return Err(
            "selected database marker must remain a bounded root-owned mode-0600 file".into(),
        );
    }
    let bytes = std::fs::read(&config.authority_marker)
        .map_err(|_| "selected database marker cannot be read")?;
    if hex(&Sha256::digest(&bytes)) != marker.sha256 {
        return Err("selected database marker changed".into());
    }
    let current: Value =
        serde_json::from_slice(&bytes).map_err(|_| "selected database marker invalid")?;
    let transaction = PathBuf::from(
        current["transaction_dir"]
            .as_str()
            .ok_or("current authority has no exact prior transaction")?,
    );
    if current["schema"] != 1 || current["source_commit"] != expected.source_commit {
        return Err("previous protected manifest and authority do not match".into());
    }
    let snapshot = crate::cutover::read_snapshot(&transaction, 0)?;
    if snapshot.schema != 3
        || snapshot.status != "committed"
        || snapshot.candidate_commit != expected.source_commit
    {
        return Err("current authority transaction has not committed its exact source".into());
    }
    let transaction_directories = transaction_directories(&transaction)?;
    let finalization_path = transaction.join("finalization.json");
    let pending_path = transaction.join("retirement-pending.json");
    let (completion, completion_kind) = if finalization_path.exists() {
        let (proof, finalized) = transaction_record(&transaction, "finalization.json")?;
        if finalized["schema"] != 1
            || finalized["status"] != "finalized"
            || finalized["source_commit"] != expected.source_commit
            || pending_path.exists()
        {
            return Err("current authority finalization is incomplete or inconsistent".into());
        }
        (proof, "finalized")
    } else {
        let (proof, pending) = transaction_record(&transaction, "retirement-pending.json")?;
        if pending["schema"] != 1
            || pending["source_commit"] != expected.source_commit
            || pending["database_name"] != current["database_name"]
            || pending["authority_marker"].as_str() != config.authority_marker.to_str()
            || pending["installed_manifest"].as_str() != config.installed_manifest.to_str()
            || pending["postgres_config"].as_str() != config.database_config.to_str()
            || pending["retirement_targets"]
                .as_array()
                .is_none_or(|targets| !targets.is_empty())
        {
            return Err(
                "pending authority activation does not match its exact zero-retirement binding"
                    .into(),
            );
        }
        (proof, "committed_pending")
    };
    let instance = file_proof(&config.instance_env, false, true)?;
    let edge = file_proof(&config.edge_env, false, true)?;
    if current["database_name"].as_str() != Some(&name) {
        return Err("selected database differs from the preserved authority marker".into());
    }
    let environment = std::fs::read_to_string(&config.instance_env)
        .map_err(|_| "instance authority pointer unavailable")?;
    if environment
        .lines()
        .filter_map(|line| line.strip_prefix("DEVCOORDINATOR2_DATABASE_CONFIG="))
        .collect::<Vec<_>>()
        != [config.database_config.to_string_lossy().as_ref()]
    {
        return Err("instance database selection differs from the preserved authority".into());
    }
    Ok(AuthorityProof {
        marker,
        database_config: db_config,
        instance_env: instance,
        edge_env: edge,
        transaction: transaction.clone(),
        snapshot: transaction_record(&transaction, "installation-snapshot.json")?.0,
        completion,
        completion_kind: completion_kind.into(),
        source_commit: expected.source_commit.clone(),
        database_name: name,
        transaction_directories,
        database_owner,
    })
}

fn snapshot(config: &Config, runner: &dyn CommandRunner) -> Result<Plan, String> {
    let reference = file_proof(&config.rebuilt_manifest, true, true)?;
    root_chain(&config.rebuilt_manifest, true)?;
    let declared: InstallManifest =
        serde_json::from_slice(&bounded_private(&config.rebuilt_manifest)?)
            .map_err(|_| "independent rebuilt manifest is invalid")?;
    for binary in &declared.binaries {
        file_proof(Path::new(&binary.path), false, true)?;
        root_chain(Path::new(&binary.path), true)?;
    }
    let rebuilt = read_and_verify_manifest_owned(&config.rebuilt_manifest, runner, 0)?;
    let canonical_commit = validate_live_checkout(Path::new(&rebuilt.source_root), false, runner)?;
    let canonical = exact_directory(Path::new(&rebuilt.source_root))?
        .metadata()
        .map_err(|_| "canonical source native identity unavailable")?;
    validate_source_commit(
        Path::new(&rebuilt.source_root),
        &rebuilt.source_commit,
        runner,
    )?;
    let references = rebuilt
        .binaries
        .iter()
        .map(|binary| file_proof(Path::new(&binary.path), false, true))
        .collect::<Result<Vec<_>, _>>()?;
    for file in &references {
        root_chain(&file.path, true)?;
    }
    let previous = file_proof(&config.installed_manifest, true, true)?;
    let old = read_and_verify_prior_manifest_owned(&config.installed_manifest, runner, 0)?;
    if old.source_root != rebuilt.source_root || old.source_commit == rebuilt.source_commit {
        return Err("runtime reconciliation requires one unchanged canonical source with distinct code and authority revisions".into());
    }
    validate_source_commit(Path::new(&old.source_root), &old.source_commit, runner)?;
    let previous_bytes = bounded_private(&config.installed_manifest)?;
    let authority = authority(config, &old)?;
    let (runtime, adopted) = active(config, &rebuilt, runner)?;
    let all = references
        .iter()
        .chain(&runtime.binaries)
        .map(|file| (file.device, file.inode))
        .collect::<BTreeSet<_>>();
    if all.len() != BINARY_NAMES.len() * 2 {
        return Err(
            "independent rebuilt binaries must be distinct native copies of every active file"
                .into(),
        );
    }
    Ok(Plan {
        schema: 1,
        config: config.clone(),
        previous_manifest: previous,
        previous_manifest_base64: BASE64.encode(previous_bytes),
        rebuilt_manifest: reference,
        reference_binaries: references,
        runtime,
        authority,
        adopted_manifest: adopted,
        canonical_commit,
        canonical_identity: (canonical.dev(), canonical.ino()),
    })
}

fn immutable(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if path.exists() {
        if bounded_private(path)? == bytes {
            return Ok(());
        }
        return Err("immutable runtime reconciliation evidence already differs".into());
    }
    let parent = path
        .parent()
        .ok_or("reconciliation evidence has no parent")?;
    root_chain(path, true)?;
    let temporary = parent.join(format!(".adoption-{}.tmp", crate::cutover::random_hex(8)?));
    atomic_file(&temporary, bytes, 0o600, Some((0, 0)))?;
    let directory = exact_directory(parent)?;
    let result: Result<(), String> = rustix::fs::renameat_with(
        &directory,
        temporary.file_name().ok_or("evidence temp has no name")?,
        &directory,
        path.file_name().ok_or("evidence target has no name")?,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|_| "immutable reconciliation evidence target already exists".into());
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result?;
    directory
        .sync_all()
        .map_err(|_| "reconciliation evidence cannot be synchronized".into())
}

pub fn plan(config: &Config, path: &Path, runner: &dyn CommandRunner) -> Result<Value, String> {
    require_root()?;
    let _window = crate::cutover::maintenance::Claim::acquire(
        &config.runtime_dir,
        (0, 0),
        crate::cutover::maintenance::Operation::RuntimeReview,
        None,
        None,
        None,
    )?;
    let _guard = crate::cutover::edge_maintenance_guard(&config.runtime_dir)?;
    let plan = snapshot(config, runner)?;
    let reviewed = digest(&plan)?;
    immutable(
        path,
        &serde_json::to_vec(&plan).map_err(|_| "plan cannot be encoded")?,
    )?;
    Ok(
        serde_json::json!({"schema":1,"status":"reviewable","plan_digest":reviewed,"runtime_source_commit":plan.adopted_manifest.source_commit,"preserved_authority_source_commit":plan.authority.source_commit,"binary_count":plan.runtime.binaries.len(),"restarts":false,"authority_changed":false}),
    )
}

pub fn apply(path: &Path, reviewed: &str, runner: &dyn CommandRunner) -> Result<Value, String> {
    apply_inner(path, reviewed, runner, false)
}

fn apply_inner(
    path: &Path,
    reviewed: &str,
    runner: &dyn CommandRunner,
    interrupt_after_receipt: bool,
) -> Result<Value, String> {
    require_root()?;
    let plan: Plan = serde_json::from_slice(&bounded_private(path)?)
        .map_err(|_| "reviewed runtime reconciliation plan invalid")?;
    if plan.schema != 1 || digest(&plan)? != reviewed {
        return Err("runtime reconciliation reviewed plan digest is stale".into());
    }
    let _window = crate::cutover::maintenance::Claim::acquire(
        &plan.config.runtime_dir,
        (0, 0),
        crate::cutover::maintenance::Operation::RuntimeReview,
        None,
        None,
        Some(&plan.adopted_manifest.source_commit),
    )?;
    let _guard = crate::cutover::edge_maintenance_guard(&plan.config.runtime_dir)?;
    let adopted_bytes = serde_json::to_vec_pretty(&plan.adopted_manifest)
        .map_err(|_| "adopted runtime manifest cannot be encoded")?;
    let installed_sha = hex(&Sha256::digest(&adopted_bytes));
    let directory = plan
        .config
        .installed_manifest
        .parent()
        .ok_or("protected manifest has no parent")?
        .join(ADOPTIONS)
        .join(reviewed);
    let receipt = directory.join(RECEIPT);
    if hash_file(&plan.config.installed_manifest)? == installed_sha {
        verify_adoption(
            &plan.config.installed_manifest,
            &plan.authority.marker.path,
            &plan.config.database_config,
            &plan.authority.source_commit,
            runner,
        )?;
        return Ok(
            serde_json::json!({"status":"adopted","plan_digest":reviewed,"receipt":receipt,"idempotent":true,"authority_changed":false}),
        );
    }
    if snapshot(&plan.config, runner)? != plan {
        return Err(
            "active runtime, source, links or authority changed after the reviewed plan".into(),
        );
    }
    ensure_owned_directory(&directory, 0o700, (0, 0))?;
    root_chain(&receipt, true)?;
    immutable(
        &directory.join("previous-install-manifest.json"),
        &BASE64
            .decode(&plan.previous_manifest_base64)
            .map_err(|_| "previous protected manifest proof invalid")?,
    )?;
    let adoption = Adoption {
        schema: 1,
        digest: reviewed.into(),
        plan: plan.clone(),
        installed_sha256: installed_sha.clone(),
    };
    immutable(
        &receipt,
        &serde_json::to_vec(&adoption).map_err(|_| "adoption receipt cannot be encoded")?,
    )?;
    if interrupt_after_receipt {
        return Err("injected interruption after immutable adoption receipt".into());
    }
    if snapshot(&plan.config, runner)? != plan {
        return Err("active installation changed before protected manifest replacement".into());
    }
    atomic_file(
        &plan.config.installed_manifest,
        &adopted_bytes,
        0o600,
        Some((0, 0)),
    )?;
    verify_adoption(
        &plan.config.installed_manifest,
        &plan.authority.marker.path,
        &plan.config.database_config,
        &plan.authority.source_commit,
        runner,
    )?;
    Ok(
        serde_json::json!({"status":"adopted","plan_digest":reviewed,"receipt":receipt,"idempotent":false,"authority_changed":false}),
    )
}

pub(crate) fn verify_adoption(
    installed: &Path,
    marker: &Path,
    database_config: &Path,
    authority_commit: &str,
    runner: &dyn CommandRunner,
) -> Result<InstallManifest, String> {
    let installed_sha = hash_file(installed)?;
    let manifest = read_and_verify_prior_manifest_owned(installed, runner, 0)?;
    let directory = installed
        .parent()
        .ok_or("protected manifest has no parent")?
        .join(ADOPTIONS);
    let entries = std::fs::read_dir(&directory).map_err(
        |_| "no protected code-only adoption binds the runtime to its preserved authority",
    )?;
    let mut found = None;
    let mut count = 0;
    for entry in entries {
        count += 1;
        if count > 64 {
            return Err("runtime adoption history exceeds its bounded receipt inventory".into());
        }
        let entry = entry.map_err(|_| "runtime adoption inventory unavailable")?;
        if !entry
            .file_type()
            .map_err(|_| "runtime adoption entry unavailable")?
            .is_dir()
        {
            continue;
        }
        let path = entry.path().join(RECEIPT);
        let adopted: Adoption = serde_json::from_slice(&bounded_private(&path)?)
            .map_err(|_| "protected adoption receipt invalid")?;
        if adopted.installed_sha256 != installed_sha {
            continue;
        }
        let plan = &adopted.plan;
        if adopted.schema != 1
            || plan.schema != 1
            || adopted.digest != digest(plan)?
            || entry.file_name().to_str() != Some(&adopted.digest)
            || plan.config.installed_manifest != installed
            || plan.authority.marker.path != marker
            || plan.config.database_config != database_config
            || plan.authority.source_commit != authority_commit
            || plan.adopted_manifest != manifest
        {
            return Err(
                "protected runtime adoption identity differs from this installation".into(),
            );
        }
        let old: InstallManifest = serde_json::from_slice(
            &BASE64
                .decode(&plan.previous_manifest_base64)
                .map_err(|_| "adoption previous manifest encoding invalid")?,
        )
        .map_err(|_| "adoption previous manifest invalid")?;
        if old.source_commit != authority_commit
            || hex(&Sha256::digest(
                BASE64
                    .decode(&plan.previous_manifest_base64)
                    .map_err(|_| "adoption previous manifest encoding invalid")?,
            )) != plan.previous_manifest.sha256
            || hash_file(&entry.path().join("previous-install-manifest.json"))?
                != plan.previous_manifest.sha256
        {
            return Err("adoption previous protected manifest changed".into());
        }
        if !authority(&plan.config, &old)?.same_contents(&plan.authority) {
            return Err(
                "preserved authority or prior finalization changed after runtime adoption".into(),
            );
        }
        if file_proof(&plan.config.rebuilt_manifest, true, true)? != plan.rebuilt_manifest {
            return Err("independent rebuilt manifest changed after runtime adoption".into());
        }
        validate_live_checkout(Path::new(&manifest.source_root), false, runner)?;
        validate_source_commit(
            Path::new(&manifest.source_root),
            &manifest.source_commit,
            runner,
        )?;
        for expected in &plan.runtime.binaries {
            if file_proof(&expected.path, false, false)? != *expected {
                return Err("adopted active binary identity changed".into());
            }
        }
        for expected in &plan.reference_binaries {
            if file_proof(&expected.path, false, true)? != *expected {
                return Err("independent rebuilt reference changed after runtime adoption".into());
            }
        }
        let rebuilt = read_and_verify_manifest_owned(&plan.config.rebuilt_manifest, runner, 0)?;
        if !active(&plan.config, &rebuilt, runner)?
            .0
            .same_selection(&plan.runtime)
        {
            return Err("adopted process, unit or installed pointer changed".into());
        }
        found = Some(old);
    }
    found.ok_or_else(|| {
        "no protected matching code-only adoption permits this authority/runtime revision pair"
            .into()
    })
}

#[cfg(test)]
mod tests;
