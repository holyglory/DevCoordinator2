//! Reviewed root-local operator aid, deliberately outside the daemon and installed CLI.
//! See docs/mounted-source-host-runbook.md. Never accepts a cached state as rollback authority.
use clap::{Parser, Subcommand};
use devcoordinator2_api::project::relocation::{Prepare, Receipt};
use devcoordinator2_control::{repository::OfflineSourceRelocation, storage::fs::open_directory};
use devcoordinator2_tooling::install::{CommandRequest, CommandRunner, HostRunner};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsString},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    Plan {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        journal: PathBuf,
    },
    Forward {
        #[arg(long)]
        journal: PathBuf,
    },
    Restore {
        #[arg(long)]
        journal: PathBuf,
    },
    Finish {
        #[arg(long)]
        journal: PathBuf,
    },
    Status {
        #[arg(long)]
        journal: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Native {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileProof {
    native: Native,
    bytes: u64,
    sha256: String,
    attributes: Vec<(Vec<u8>, Vec<u8>)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    prepare: Prepare,
    /// Canonical exact verified normal protocol client, never a shell command.
    client: PathBuf,
    backing: PathBuf,
    git_uid: u32,
    git_gid: u32,
    /// Independently observed uncovered directory, including S_IFDIR in mode.
    mountpoint: Native,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: u32,
    request: Request,
    receipt: Receipt,
    client: FileProof,
    backing: String,
    parents: [String; 3],
    before: FileProof,
    after: FileProof,
    restored: FileProof,
    forward_file: PathBuf,
    restore_file: PathBuf,
    units: [String; 4],
    stage: String,
}

#[derive(Clone)]
enum Manager {
    Host,
    #[cfg(test)]
    Fixture(PathBuf),
}

struct Operator {
    directory: PathBuf,
    fstab: PathBuf,
    manager: Manager,
    journal: Journal,
}

fn native(meta: &std::fs::Metadata) -> Native {
    Native {
        dev: meta.dev(),
        ino: meta.ino(),
        mode: meta.mode(),
        uid: meta.uid(),
        gid: meta.gid(),
    }
}

fn fail<T>(message: &str) -> Result<T> {
    Err(message.into())
}

fn physical(path: &Path) -> Result<String> {
    OfflineSourceRelocation::physical_identity(path)
        .map_err(|_| "native directory identity unavailable".into())
}

fn attributes(file: &File) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let size = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
    if !(0..=1_048_576).contains(&size) {
        return fail("cannot capture complete file ACL and attributes");
    }
    let mut names = vec![0_u8; size as usize];
    if unsafe { libc::flistxattr(file.as_raw_fd(), names.as_mut_ptr().cast(), names.len()) } != size
    {
        return fail("file attributes changed");
    }
    let mut values = Vec::new();
    for name in names.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let key = CString::new(name).map_err(|_| "invalid attribute name")?;
        let size =
            unsafe { libc::fgetxattr(file.as_raw_fd(), key.as_ptr(), std::ptr::null_mut(), 0) };
        if !(0..=1_048_576).contains(&size) {
            return fail("cannot capture file attribute");
        }
        let mut bytes = vec![0_u8; size as usize];
        if unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                key.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        } != size
        {
            return fail("file attribute changed");
        }
        values.push((name.to_vec(), bytes));
    }
    values.sort();
    Ok(values)
}

fn file_proof(path: &Path) -> Result<(FileProof, Vec<u8>)> {
    open_directory(path.parent().ok_or("file has no parent")?)
        .map_err(|_| "file parent is not canonical")?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "cannot open exact file")?;
    let before = file.metadata().map_err(|_| "cannot inspect file")?;
    if !before.is_file() || before.nlink() != 1 || before.len() > 256 * 1024 * 1024 {
        return fail("file type, aliases or size is unsupported");
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| "cannot read exact file")?;
    let attributes = attributes(&file)?;
    let after = file.metadata().map_err(|_| "cannot recheck file")?;
    if native(&before) != native(&after)
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return fail("file changed during observation");
    }
    Ok((
        FileProof {
            native: native(&before),
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            attributes,
        },
        bytes,
    ))
}

fn protected(path: &Path) -> Result<Vec<u8>> {
    let (proof, bytes) = file_proof(path)?;
    if proof.native.uid != 0 || proof.native.mode & 0o777 != 0o600 {
        return fail("private input must be root-owned mode 0600");
    }
    Ok(bytes)
}

fn create(path: &Path, bytes: &[u8], mode: u32, template: Option<&FileProof>) -> Result<FileProof> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "cannot create new exact operation file")?;
    file.write_all(bytes)
        .map_err(|_| "cannot persist operation file")?;
    if let Some(proof) = template {
        if unsafe { libc::fchown(file.as_raw_fd(), proof.native.uid, proof.native.gid) } != 0 {
            return fail("cannot preserve fstab owner");
        }
        for (name, value) in &proof.attributes {
            let name = CString::new(name.as_slice()).map_err(|_| "invalid attribute name")?;
            if unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    name.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            } != 0
            {
                return fail("cannot preserve complete fstab ACL and attributes");
            }
        }
    }
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o7777))
        .map_err(|_| "cannot preserve file mode")?;
    file.sync_all().map_err(|_| "cannot sync operation file")?;
    open_directory(path.parent().ok_or("file has no parent")?)
        .map_err(|_| "cannot open operation parent")?
        .sync_all()
        .map_err(|_| "cannot sync operation parent")?;
    let (proof, _) = file_proof(path)?;
    if let Some(template) = template
        && (proof.native.uid != template.native.uid
            || proof.native.gid != template.native.gid
            || proof.native.mode != template.native.mode
            || proof.attributes != template.attributes)
    {
        return fail("fstab metadata was not preserved exactly");
    }
    Ok(proof)
}

fn run(
    program: &Path,
    args: Vec<OsString>,
    environment: BTreeMap<OsString, OsString>,
) -> Result<String> {
    let result = HostRunner.run(&CommandRequest {
        program: program.into(),
        args,
        environment,
        clear_environment: true,
    })?;
    if !result.success || result.stdout_truncated || result.stderr_truncated {
        return fail("operator subprocess failed; no private output disclosed");
    }
    Ok(result.stdout)
}

fn systemctl(args: &[&str]) -> Result<String> {
    run(
        Path::new("/usr/bin/systemctl"),
        args.iter().map(OsString::from).collect(),
        BTreeMap::new(),
    )
}

fn units(path: &str) -> Result<[String; 2]> {
    let mut result = Vec::new();
    for suffix in ["automount", "mount"] {
        let value = run(
            Path::new("/usr/bin/systemd-escape"),
            vec![
                "--path".into(),
                format!("--suffix={suffix}").into(),
                path.into(),
            ],
            BTreeMap::new(),
        )?;
        let value = value.trim();
        if value.is_empty() || value.contains(['\n', '/', ' ']) {
            return fail("invalid exact systemd unit name");
        }
        result.push(value.into());
    }
    Ok(result.try_into().unwrap())
}

/// Replace only the target token; all other bytes, comments and unrelated rows survive.
fn retarget(bytes: &[u8], request: &Request) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes).map_err(|_| "fstab is not supported UTF-8")?;
    let mut result = Vec::new();
    let mut matched = 0;
    for line in text.split_inclusive('\n') {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.first().is_some_and(|s| !s.starts_with('#')) && fields.len() >= 2 {
            if fields[1] == request.prepare.new_path {
                return fail("destination already has a persistent declaration");
            }
            if fields[1] == request.prepare.old_path {
                if fields.len() != 6
                    || Path::new(fields[0]) != request.backing
                    || fields[2] != "none"
                    || !fields[3].split(',').any(|s| s == "bind")
                    || !fields[3].split(',').any(|s| s == "x-systemd.automount")
                    || fields[3]
                        .split(',')
                        .any(|s| matches!(s, "rbind" | "move" | "remount"))
                {
                    return fail(
                        "source is not the exact reviewed persistent local automount bind",
                    );
                }
                let first =
                    line.find(fields[0]).ok_or("cannot locate source token")? + fields[0].len();
                let start = first
                    + line[first..]
                        .find(fields[1])
                        .ok_or("cannot locate target token")?;
                result.extend_from_slice(&line.as_bytes()[..start]);
                result.extend_from_slice(request.prepare.new_path.as_bytes());
                result.extend_from_slice(&line.as_bytes()[start + fields[1].len()..]);
                matched += 1;
                continue;
            }
        }
        result.extend_from_slice(line.as_bytes());
    }
    if matched != 1 {
        return fail("fstab must contain exactly the prepared old bind");
    }
    Ok(result)
}

fn replay(directory: &Path, request: &Request, client: &FileProof) -> Result<Receipt> {
    if file_proof(&request.client)?.0 != *client {
        return fail("verified protocol client changed");
    }
    let stdout = run(
        &request.client,
        vec![
            "--client".into(),
            "human".into(),
            "call".into(),
            "project.checkout.relocate.prepare".into(),
            "--params-file".into(),
            directory.join("prepare.json").into_os_string(),
        ],
        BTreeMap::new(),
    )?;
    let envelope: serde_json::Value =
        serde_json::from_str(&stdout).map_err(|_| "protocol replay did not return JSON")?;
    if envelope.get("ok") != Some(&serde_json::Value::Bool(true)) {
        return fail("Coordinator refused the exact prepare replay; preserve both endpoints");
    }
    serde_json::from_value(
        envelope
            .get("data")
            .cloned()
            .ok_or("protocol receipt missing")?,
    )
    .map_err(|_| "invalid relocation receipt".into())
}

fn receipt_matches(receipt: &Receipt, request: &Request) -> bool {
    receipt.project_id == request.prepare.project_id
        && receipt.repository_id == request.prepare.repository_id
        && receipt.worktree_id == request.prepare.worktree_id
        && receipt.old_path == request.prepare.old_path
        && receipt.new_path == request.prepare.new_path
        && receipt.method == "retarget_bind_mount"
}

impl Operator {
    fn plan(
        directory: &Path,
        fstab: &Path,
        manager: Manager,
        request: Request,
        refresh: impl FnOnce(&Path, &Request, &FileProof) -> Result<Receipt>,
    ) -> Result<Self> {
        if unsafe { libc::geteuid() } != 0 {
            return fail("operator helper requires root");
        }
        for path in [&request.prepare.old_path, &request.prepare.new_path] {
            if !Path::new(path).is_absolute()
                || path.contains(['\\', ' ', '\n', '\t'])
                || Path::new(path).components().any(|c| {
                    !matches!(
                        c,
                        std::path::Component::RootDir | std::path::Component::Normal(_)
                    )
                })
            {
                return fail("bind endpoints must be canonical absolute unescaped paths");
            }
        }
        if request.git_uid == 0
            || request.mountpoint.uid != 0
            || request.mountpoint.mode != libc::S_IFDIR
        {
            return fail(
                "requires the existing non-root Git owner and independently observed empty root-owned mode-000 mountpoint",
            );
        }
        let before = file_proof(fstab)?;
        if before.0.native.uid != 0 || before.0.native.mode & 0o022 != 0 {
            return fail("fstab is not root-owned and protected");
        }
        let after_bytes = retarget(&before.1, &request)?;
        let client = file_proof(&request.client)?.0;
        if !directory.is_absolute() {
            return fail("operation directory must be absolute");
        }
        open_directory(directory.parent().ok_or("operation has no parent")?)
            .map_err(|_| "operation parent is not canonical")?;
        std::fs::create_dir(directory).map_err(|_| "operation directory must be new")?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "cannot protect journal")?;
        create(
            &directory.join("prepare.json"),
            &serde_json::to_vec(&request.prepare).map_err(|_| "invalid prepare request")?,
            0o600,
            None,
        )?;
        let receipt = refresh(directory, &request, &client)?;
        if !receipt_matches(&receipt, &request)
            || !matches!(receipt.state.as_str(), "prepared" | "verified")
        {
            return fail("only the exact pending prepared bind can be planned");
        }
        let old = Path::new(&request.prepare.old_path);
        let new = Path::new(&request.prepare.new_path);
        if std::fs::symlink_metadata(new).is_ok() || physical(old)? != physical(&request.backing)? {
            return fail("mounted source or absent destination changed");
        }
        let old_units = units(&request.prepare.old_path)?;
        let new_units = units(&request.prepare.new_path)?;
        let parents = [
            physical(old.parent().unwrap())?,
            physical(new.parent().ok_or("destination has no parent")?)?,
            physical(fstab.parent().unwrap())?,
        ];
        let marker = directory
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid operation marker")?;
        if !marker.starts_with("dc2-bind-")
            || !marker
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return fail("operation leaf requires a unique dc2-bind- marker");
        }
        let forward_file = fstab.with_file_name(format!(".{marker}.fstab-forward"));
        let restore_file = fstab.with_file_name(format!(".{marker}.fstab-restore"));
        create(&directory.join("fstab-before"), &before.1, 0o600, None)?;
        create(&directory.join("fstab-after"), &after_bytes, 0o600, None)?;
        let after = create(
            &forward_file,
            &after_bytes,
            before.0.native.mode,
            Some(&before.0),
        )?;
        let restored = create(
            &restore_file,
            &before.1,
            before.0.native.mode,
            Some(&before.0),
        )?;
        let operator = Self {
            directory: directory.into(),
            fstab: fstab.into(),
            manager,
            journal: Journal {
                schema: 1,
                backing: physical(&request.backing)?,
                request,
                receipt,
                client,
                parents,
                before: before.0,
                after,
                restored,
                forward_file,
                restore_file,
                units: [
                    old_units[0].clone(),
                    old_units[1].clone(),
                    new_units[0].clone(),
                    new_units[1].clone(),
                ],
                stage: "planned".into(),
            },
        };
        operator.save()?;
        operator.manager.verify(&operator, false)?;
        if file_proof(fstab)?.0 != operator.journal.before {
            return fail("fstab changed during plan; preserve the private evidence");
        }
        Ok(operator)
    }

    fn load(directory: &Path) -> Result<Self> {
        let metadata =
            std::fs::symlink_metadata(directory).map_err(|_| "operation journal missing")?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o777 != 0o700 {
            return fail("operation journal is not root-private");
        }
        let journal: Journal = serde_json::from_slice(&protected(&directory.join("journal.json"))?)
            .map_err(|_| "invalid operator journal")?;
        if journal.schema != 1 {
            return fail("unknown operator journal version");
        }
        Ok(Self {
            directory: directory.into(),
            fstab: "/etc/fstab".into(),
            manager: Manager::Host,
            journal,
        })
    }

    fn save(&self) -> Result<()> {
        let temp = self.directory.join("journal.next");
        // Only the journal replacement file is disposable; endpoints and fstab never use unlink.
        if temp.exists() {
            protected(&temp)?;
            std::fs::remove_file(&temp)
                .map_err(|_| "cannot replace interrupted journal staging")?;
        }
        create(
            &temp,
            &serde_json::to_vec_pretty(&self.journal).map_err(|_| "cannot serialize journal")?,
            0o600,
            None,
        )?;
        std::fs::rename(&temp, self.directory.join("journal.json"))
            .map_err(|_| "cannot publish operator journal")?;
        open_directory(&self.directory)
            .map_err(|_| "journal directory changed")?
            .sync_all()
            .map_err(|_| "cannot sync journal".into())
    }

    fn check(
        &self,
        refresh: impl FnOnce(&Path, &Request, &FileProof) -> Result<Receipt>,
        committed: bool,
    ) -> Result<Receipt> {
        let request = &self.journal.request;
        if physical(Path::new(&request.prepare.old_path).parent().unwrap())?
            != self.journal.parents[0]
            || physical(Path::new(&request.prepare.new_path).parent().unwrap())?
                != self.journal.parents[1]
            || physical(self.fstab.parent().unwrap())? != self.journal.parents[2]
            || physical(&request.backing)? != self.journal.backing
        {
            return fail("endpoint, fstab parent or permanent backing identity changed");
        }
        if protected(&self.directory.join("prepare.json"))?
            != serde_json::to_vec(&request.prepare).map_err(|_| "invalid original prepare")?
        {
            return fail("original immutable prepare request changed");
        }
        let receipt = refresh(&self.directory, request, &self.journal.client)?;
        if !receipt_matches(&receipt, request)
            || receipt.relocation_id != self.journal.receipt.relocation_id
            || receipt.fingerprint != self.journal.receipt.fingerprint
        {
            return fail("fresh Coordinator receipt differs from exact prepared relocation");
        }
        if committed && receipt.state != "committed" {
            return fail("finish requires a freshly observed durable commit");
        }
        if !committed && !matches!(receipt.state.as_str(), "prepared" | "verified") {
            return fail("fresh relocation is not pending; do not reverse a committed move");
        }
        Ok(receipt)
    }

    fn switch(
        &mut self,
        forward: bool,
        refresh: impl FnOnce(&Path, &Request, &FileProof) -> Result<Receipt>,
        interrupt_after_rename: bool,
    ) -> Result<()> {
        if self.journal.stage == "committed"
            || (forward && self.journal.stage.starts_with("restore"))
        {
            return fail("operator history is terminal for this direction");
        }
        self.check(refresh, false)?;
        let current = file_proof(&self.fstab)?.0;
        if current != self.journal.before
            && current != self.journal.after
            && current != self.journal.restored
        {
            return fail("fstab changed; preserve all evidence and reconcile its unrelated edit");
        }
        self.journal.stage = if forward {
            "forward_intent"
        } else {
            "restore_intent"
        }
        .into();
        self.save()?;
        self.manager.stop(self)?;
        self.move_mountpoint(forward)?;
        if interrupt_after_rename {
            return fail("fixture interruption after mountpoint rename; durable intent retained");
        }
        self.publish_fstab(forward)?;
        self.manager.reload(self)?;
        self.manager.verify(self, forward)?;
        self.manager.start(self, forward)?;
        self.repair(forward)?;
        self.journal.stage = if forward { "forward_ready" } else { "restored" }.into();
        self.save()
    }

    fn move_mountpoint(&self, forward: bool) -> Result<()> {
        let old = Path::new(&self.journal.request.prepare.old_path);
        let new = Path::new(&self.journal.request.prepare.new_path);
        no_endpoint_mounts(old, new)?;
        let bare = |p: &Path| -> Result<bool> {
            match std::fs::symlink_metadata(p) {
                Ok(m)
                    if native(&m) == self.journal.request.mountpoint
                        && std::fs::read_dir(p)
                            .map_err(|_| "cannot inspect uncovered mountpoint")?
                            .next()
                            .is_none() =>
                {
                    Ok(true)
                }
                Ok(_) => fail("endpoint was replaced or uncovered mountpoint is not exactly empty"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(_) => fail("cannot inspect uncovered endpoint"),
            }
        };
        let (source, target) = if forward { (old, new) } else { (new, old) };
        match (bare(source)?, bare(target)?) {
            (false, true) => Ok(()), // rename completed before progress was saved
            (true, false) => {
                let from = open_directory(source.parent().unwrap())
                    .map_err(|_| "source parent changed")?;
                let to = open_directory(target.parent().unwrap())
                    .map_err(|_| "target parent changed")?;
                rustix::fs::renameat_with(
                    &from,
                    source.file_name().unwrap(),
                    &to,
                    target.file_name().unwrap(),
                    rustix::fs::RenameFlags::NOREPLACE,
                )
                .map_err(
                    |_| "no-replace empty mountpoint rename refused; preserve both endpoints",
                )?;
                from.sync_all()
                    .and_then(|_| to.sync_all())
                    .map_err(|_| "mountpoint rename sync failed".into())
            }
            _ => fail("mountpoint custody is ambiguous; preserve both endpoints"),
        }
    }

    fn publish_fstab(&self, forward: bool) -> Result<()> {
        let proof = file_proof(&self.fstab)?.0;
        let target = if forward {
            &self.journal.after
        } else {
            &self.journal.restored
        };
        if proof == *target {
            return Ok(());
        }
        if proof != self.journal.before && (forward || proof != self.journal.after) {
            return fail("fstab exact native compare-and-swap refused");
        }
        // Restore before any forward publication needs no fstab write.
        if !forward && proof == self.journal.before {
            return Ok(());
        }
        let source = if forward {
            &self.journal.forward_file
        } else {
            &self.journal.restore_file
        };
        if file_proof(source)?.0 != *target {
            return fail("private staged fstab identity changed");
        }
        let parent =
            open_directory(self.fstab.parent().unwrap()).map_err(|_| "fstab parent changed")?;
        // Both native identities were just checked under the root-local single-operator window.
        rustix::fs::renameat(
            &parent,
            source.file_name().unwrap(),
            &parent,
            self.fstab.file_name().unwrap(),
        )
        .map_err(|_| "fstab atomic publication failed")?;
        parent
            .sync_all()
            .map_err(|_| "fstab publication sync failed")?;
        if file_proof(&self.fstab)?.0 != *target {
            return fail("published fstab identity differs");
        }
        Ok(())
    }

    fn repair(&self, forward: bool) -> Result<()> {
        let request = &self.journal.request;
        let path = if forward {
            &request.prepare.new_path
        } else {
            &request.prepare.old_path
        };
        if physical(Path::new(path))? != self.journal.backing {
            return fail("active logical checkout does not expose the prepared backing identity");
        }
        run(
            Path::new("/usr/bin/setpriv"),
            vec![
                format!("--reuid={}", request.git_uid).into(),
                format!("--regid={}", request.git_gid).into(),
                "--init-groups".into(),
                "--reset-env".into(),
                "--".into(),
                "/usr/bin/git".into(),
                "-C".into(),
                path.into(),
                "-c".into(),
                "core.hooksPath=/dev/null".into(),
                "-c".into(),
                "core.fsmonitor=false".into(),
                "-c".into(),
                "safe.directory=*".into(),
                "worktree".into(),
                "repair".into(),
            ],
            BTreeMap::new(),
        )?;
        Ok(())
    }

    fn finish(
        &mut self,
        refresh: impl FnOnce(&Path, &Request, &FileProof) -> Result<Receipt>,
    ) -> Result<()> {
        self.check(refresh, true)?;
        if file_proof(&self.fstab)?.0 != self.journal.after {
            return fail("committed fstab is not the exact verified forward file");
        }
        self.manager.verify(self, true)?;
        self.journal.stage = "committed".into();
        self.save()?;
        for (path, proof) in [
            (&self.journal.forward_file, &self.journal.after),
            (&self.journal.restore_file, &self.journal.restored),
        ] {
            if path.exists() {
                if file_proof(path)?.0 != *proof {
                    return fail("unused fstab staging was replaced; preserve it");
                }
                std::fs::remove_file(path)
                    .map_err(|_| "cannot retire exact unused fstab staging")?;
            }
        }
        open_directory(self.fstab.parent().unwrap())
            .map_err(|_| "fstab parent changed")?
            .sync_all()
            .map_err(|_| "cannot sync staging retirement".into())
    }
}

fn no_endpoint_mounts(old: &Path, new: &Path) -> Result<()> {
    // PID 1 and this operator must agree; daemon/other namespace aliases are independently
    // fenced by the pending relocation's native inspection before verify and commit.
    for path in ["/proc/self/mountinfo", "/proc/1/mountinfo"] {
        let text = std::fs::read_to_string(path).map_err(|_| "cannot inspect mount topology")?;
        for line in text.lines() {
            if let Some(target) = line.split_whitespace().nth(4) {
                let target = devcoordinator2_control::storage::fs::unescape_mount(target);
                if Path::new(&target) == old || Path::new(&target) == new {
                    return fail("endpoint is still mounted; never force or lazily detach it");
                }
            }
        }
    }
    Ok(())
}

impl Manager {
    fn stop(&self, operator: &Operator) -> Result<()> {
        for unit in &operator.journal.units {
            let values = show(unit)?;
            if values.get("LoadState").is_some_and(|v| v == "not-found") {
                continue;
            }
            self.verify_unit(operator, unit)?;
            systemctl(&["stop", unit])?;
        }
        Ok(())
    }

    fn reload(&self, _operator: &Operator) -> Result<()> {
        #[cfg(test)]
        if let Self::Fixture(root) = self {
            return fixture::generate(root, _operator);
        }
        systemctl(&["daemon-reload"])?;
        Ok(())
    }

    fn verify_unit(&self, operator: &Operator, unit: &str) -> Result<()> {
        let values = show(unit)?;
        let is_new = operator.journal.units[2..].iter().any(|s| s == unit);
        let endpoint = if is_new {
            &operator.journal.request.prepare.new_path
        } else {
            &operator.journal.request.prepare.old_path
        };
        let fragment = values
            .get("FragmentPath")
            .ok_or("unit fragment unavailable")?;
        let prefix = match self {
            Self::Host => Path::new("/run/systemd/generator"),
            #[cfg(test)]
            Self::Fixture(_) => Path::new("/run/systemd/system"),
        };
        if values.get("LoadState").map(String::as_str) != Some("loaded")
            || !values.get("DropInPaths").is_some_and(String::is_empty)
            || values.get("SourcePath").map(Path::new) != Some(operator.fstab.as_path())
            || values.get("Where") != Some(endpoint)
            || Path::new(fragment) != prefix.join(unit)
        {
            return fail(
                "effective generated unit selection changed; no custom or foreign unit is authorized",
            );
        }
        let metadata =
            std::fs::symlink_metadata(fragment).map_err(|_| "generated fragment missing")?;
        if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return fail("generated unit is untrusted");
        }
        if unit.ends_with(".mount") {
            // For an active bind systemd can report its underlying filesystem
            // as What. The generated fragment retains the actual bind source.
            let (_, bytes) = file_proof(Path::new(fragment))?;
            let text =
                std::str::from_utf8(&bytes).map_err(|_| "invalid generated mount fragment")?;
            let declarations: Vec<_> = text
                .lines()
                .filter_map(|s| s.strip_prefix("What="))
                .collect();
            let options: Vec<_> = text
                .lines()
                .filter_map(|s| s.strip_prefix("Options="))
                .collect();
            // A crash after fstab publication can leave old units loaded.
            // Each endpoint must retain its original immutable policy.
            let snapshot = operator.directory.join(if is_new {
                "fstab-after"
            } else {
                "fstab-before"
            });
            let bytes = protected(&snapshot)?;
            let expected = if is_new {
                &operator.journal.after.sha256
            } else {
                &operator.journal.before.sha256
            };
            let hash: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if &hash != expected {
                return fail("immutable fstab policy snapshot changed");
            }
            let fstab = std::str::from_utf8(&bytes).map_err(|_| "invalid policy snapshot")?;
            let policy: Vec<_> = fstab
                .lines()
                .map(|s| s.split_whitespace().collect::<Vec<_>>())
                .filter(|s| s.len() == 6 && s[1] == endpoint)
                .map(|s| s[3])
                .collect();
            if declarations
                != [operator
                    .journal
                    .request
                    .backing
                    .to_str()
                    .ok_or("invalid backing path")?]
                || policy.len() != 1
                || options != policy
            {
                return fail("generated mount source or policy differs from the exact declaration");
            }
        }
        Ok(())
    }

    fn verify(&self, operator: &Operator, forward: bool) -> Result<()> {
        let selected = if forward { 2 } else { 0 };
        for unit in &operator.journal.units[selected..selected + 2] {
            self.verify_unit(operator, unit)?;
        }
        for unit in &operator.journal.units[2 - selected..4 - selected] {
            if show(unit)?.get("LoadState").map(String::as_str) != Some("not-found") {
                return fail("inactive endpoint still has a loaded unit");
            }
        }
        Ok(())
    }

    fn start(&self, operator: &Operator, forward: bool) -> Result<()> {
        let selected = if forward { 2 } else { 0 };
        systemctl(&["start", &operator.journal.units[selected]])?;
        let active = if forward {
            &operator.journal.request.prepare.new_path
        } else {
            &operator.journal.request.prepare.old_path
        };
        // Opening this directory triggers the real automount.
        if physical(Path::new(active))? != operator.journal.backing {
            return fail("automount exposes different backing storage");
        }
        for unit in &operator.journal.units[selected..selected + 2] {
            if systemctl(&["show", unit, "--property=ActiveState", "--value"])?.trim() != "active" {
                return fail("selected automount or mount is not active");
            }
        }
        Ok(())
    }
}

fn show(unit: &str) -> Result<BTreeMap<String, String>> {
    let result = HostRunner.run(&CommandRequest {
        program: "/usr/bin/systemctl".into(),
        args: [
            "show",
            unit,
            "--property=LoadState,FragmentPath,DropInPaths,SourcePath,Where,What",
            "--no-pager",
        ]
        .iter()
        .map(OsString::from)
        .collect(),
        environment: BTreeMap::new(),
        clear_environment: true,
    })?;
    let values: BTreeMap<_, _> = result
        .stdout
        .lines()
        .filter_map(|line| line.split_once('=').map(|(k, v)| (k.into(), v.into())))
        .collect();
    if result.stdout_truncated
        || result.stderr_truncated
        || (!result.success && values.get("LoadState").map(String::as_str) != Some("not-found"))
    {
        return fail("cannot inspect exact effective systemd unit");
    }
    Ok(values)
}

fn lock(directory: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("operator.lock"))
        .map_err(|_| "cannot open exact operator lock")?;
    let meta = file
        .metadata()
        .map_err(|_| "cannot inspect operator lock")?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != 0 || meta.mode() & 0o777 != 0o600 {
        return fail("operator lock is not root-private");
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return fail("another operator is using this exact journal");
    }
    Ok(file)
}

fn main() {
    let result = (|| -> Result<String> {
        if unsafe { libc::geteuid() } != 0 {
            return fail("operator helper requires root");
        }
        let cli = Cli::parse();
        let global = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/run/devcoordinator2-mounted-source.lock")
            .map_err(|_| "cannot open mounted-source operator lock")?;
        let meta = global
            .metadata()
            .map_err(|_| "cannot inspect mounted-source operator lock")?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != 0
            || meta.mode() & 0o777 != 0o600
            || unsafe { libc::flock(global.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
        {
            return fail("mounted-source operator lock is unavailable or untrusted");
        }
        match cli.command {
            Action::Plan { request, journal } => {
                let request = serde_json::from_slice(&protected(&request)?)
                    .map_err(|_| "invalid private operator request")?;
                Operator::plan(
                    &journal,
                    Path::new("/etc/fstab"),
                    Manager::Host,
                    request,
                    replay,
                )?;
                Ok("planned: private exact-bind history retained".into())
            }
            Action::Forward { journal } => {
                let mut o = Operator::load(&journal)?;
                let _lock = lock(&journal)?;
                o.switch(true, replay, false)?;
                Ok("forward_ready: parent must verify and commit the exact relocation".into())
            }
            Action::Restore { journal } => {
                let mut o = Operator::load(&journal)?;
                let _lock = lock(&journal)?;
                o.switch(false, replay, false)?;
                Ok("restored: parent must verify original paths and cancel the exact pending relocation".into())
            }
            Action::Finish { journal } => {
                let mut o = Operator::load(&journal)?;
                let _lock = lock(&journal)?;
                o.finish(replay)?;
                Ok("committed: private recovery history retained".into())
            }
            Action::Status { journal } => Ok(format!(
                "operator stage: {}",
                Operator::load(&journal)?.journal.stage
            )),
        }
    })();
    match result {
        Ok(message) => println!("{message}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
#[path = "mounted_source_operator/fixture.rs"]
mod fixture;
