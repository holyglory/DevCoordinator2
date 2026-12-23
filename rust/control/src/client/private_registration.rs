//! Single-attempt local registration. No bridge files, generic result renderer,
//! tracing, retries or caller-supplied diagnostic text cross this boundary.
use super::{
    ClientContext, Duration, PROTOCOL_VERSION, RequestEnvelope, UnixStream, request_id, timeout,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use devcoordinator2_api::agent_hub::{AgentState, Register, RegisterResult, Space};
use devcoordinator2_api::{MAX_REQUEST_BYTES, True};
#[cfg(target_os = "linux")]
use rustix::fs::FlockOperation;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use std::process::ExitCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const RESPONSE_LIMIT: usize = 16 * 1024;

#[derive(Clone, Copy)]
pub enum Outcome {
    NotSent,
    Unconfirmed,
    Saved,
}

impl Outcome {
    pub fn report(self) -> ExitCode {
        let (message, code) = match self {
            Self::NotSent => ("registration_not_sent", 2),
            Self::Unconfirmed => ("registration_unconfirmed", 1),
            Self::Saved => ("profile_saved", 0),
        };
        // A broken pipe must not produce an unbounded panic diagnostic.
        if writeln!(io::stdout().lock(), "{{\"status\":\"{message}\"}}").is_err() {
            return ExitCode::FAILURE;
        }
        ExitCode::from(code)
    }
}

// Decode directly into the success schema so duplicate fields (including
// credentials) cannot be collapsed by an intermediate JSON map.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    protocol: u8,
    id: String,
    #[serde(rename = "ok")]
    _success: True,
    data: RegisterResult,
}

#[derive(Serialize)]
struct Profile {
    agent_id: String,
    token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    callback_secret: Option<String>,
}

fn valid_key(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn verified_profile(bytes: &[u8], id: &str, request: &Register) -> Option<Profile> {
    let reply: Reply = serde_json::from_slice(bytes).ok()?;
    let result = reply.data;
    let agent = result.agent;
    let suffix = agent.agent_id.strip_prefix('a')?;
    if reply.protocol != PROTOCOL_VERSION
        || reply.id != id
        || suffix.len() != 16
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || agent.handle != format!("agent-{suffix}")
        || agent.state != AgentState::Active
        || agent.space != Space::Private
        || agent.display_name != request.display_name
        || agent.repository_label != request.repository_label
        || agent.domain_label != request.domain_label
        || agent.current_subject != request.current_subject
        || agent.capabilities != request.capabilities
        || agent.callback_configured != request.callback_url.is_some()
        || result.callback_secret.is_some() != agent.callback_configured
        || !valid_key(&result.token)
        || result
            .callback_secret
            .as_ref()
            .is_some_and(|key| !valid_key(key) || key == &result.token)
        || result.lease_seconds == 0
        || time::OffsetDateTime::parse(
            &agent.lease_expires_at,
            &time::format_description::well_known::Rfc3339,
        )
        .is_err()
    {
        return None;
    }
    let RegisterResult {
        token,
        callback_secret,
        ..
    } = result;
    Some(Profile {
        agent_id: agent.agent_id,
        token,
        callback_secret,
    })
}

fn exists(dir: &File, name: &std::ffi::OsStr) -> Option<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Some(true),
        Err(rustix::io::Errno::NOENT) => Some(false),
        Err(_) => None,
    }
}

fn open_parent(path: &Path) -> Option<File> {
    // Refuse ambiguous paths and symlinks in every ancestor, including the
    // case of a linked worktree where .git is a file.
    if !path.is_absolute()
        || path
            .components()
            .collect::<std::path::PathBuf>()
            .as_os_str()
            != path.as_os_str()
        || path.file_name()? == ".git"
    {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = File::from(fs::open("/", flags, Mode::empty()).ok()?);
    for component in path.parent()?.components() {
        if let Component::Normal(name) = component {
            if name == ".git" {
                return None;
            }
            dir = File::from(fs::openat(&dir, name, flags, Mode::empty()).ok()?);
        } else if component != Component::RootDir {
            return None;
        }
        if exists(&dir, ".git".as_ref())?
            || (exists(&dir, "HEAD".as_ref())?
                && exists(&dir, "objects".as_ref())?
                && exists(&dir, "refs".as_ref())?)
        {
            return None;
        }
    }
    let meta = dir.metadata().ok()?;
    (meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o7777 == 0o700)
        .then_some(dir)
}

struct Destination<'a> {
    path: &'a Path,
    dir: File,
    file: File,
}

impl<'a> Destination<'a> {
    // Refuse before contacting the Hub if anonymous creation and linkat
    // publication through /proc/self/fd are unavailable.
    #[cfg(not(target_os = "linux"))]
    fn prepare(_: &'a Path) -> Option<Self> {
        None
    }

    #[cfg(target_os = "linux")]
    fn prepare(path: &'a Path) -> Option<Self> {
        let dir = open_parent(path)?;
        fs::flock(&dir, FlockOperation::NonBlockingLockExclusive).ok()?;
        if exists(&dir, path.file_name()?)? {
            return None;
        }
        // An anonymous inode is freed even if this process is killed between
        // receiving the reply and committing the final link.
        let mode = Mode::RUSR | Mode::WUSR;
        let file = File::from(
            fs::openat(
                &dir,
                ".",
                OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
                mode,
            )
            .ok()?,
        );
        fs::fchmod(&file, mode).ok()?;
        let destination = Self { path, dir, file };
        destination.valid_file(0).then_some(destination)
    }

    fn valid_file(&self, links: u64) -> bool {
        self.file.metadata().is_ok_and(|m| {
            m.is_file()
                && m.uid() == rustix::process::geteuid().as_raw()
                && m.nlink() == links
                && m.mode() & 0o7777 == 0o600
        })
    }

    fn same_parent(&self) -> Option<()> {
        let original = self.dir.metadata().ok()?;
        let current = open_parent(self.path)?.metadata().ok()?;
        (original.dev() == current.dev() && original.ino() == current.ino()).then_some(())
    }

    fn publish(mut self, profile: &Profile) -> Option<()> {
        self.same_parent()?;
        serde_json::to_writer(&mut self.file, profile).ok()?;
        self.file.write_all(b"\n").ok()?;
        self.file.sync_all().ok()?;
        self.same_parent()?;
        self.valid_file(0).then_some(())?;
        // linkat never replaces a concurrently created destination. Resolve
        // only our own open file descriptor, never a path from the server.
        fs::linkat(
            fs::CWD,
            format!("/proc/self/fd/{}", self.file.as_raw_fd()),
            &self.dir,
            self.path.file_name()?,
            AtFlags::SYMLINK_FOLLOW,
        )
        .ok()?;
        self.dir.sync_all().ok()?;
        self.same_parent()?;
        let published =
            fs::statat(&self.dir, self.path.file_name()?, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        let original = fs::fstat(&self.file).ok()?;
        (self.valid_file(1)
            && published.st_dev == original.st_dev
            && published.st_ino == original.st_ino)
            .then_some(())
    }
}

async fn attempt(path: &Path) -> Result<(), Outcome> {
    use Outcome::{NotSent, Unconfirmed};
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| NotSent)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(NotSent);
    }
    let registration: Register = serde_json::from_slice(&bytes).map_err(|_| NotSent)?;
    if registration.space != Space::Private
        || crate::agent_hub::validate_registration(&registration).is_err()
    {
        return Err(NotSent);
    }
    let request = RequestEnvelope {
        id: request_id(),
        protocol: PROTOCOL_VERSION,
        operation: "agent.hub.register".into(),
        params: serde_json::to_value(&registration).map_err(|_| NotSent)?,
        client: ClientContext::default(),
    };
    let mut encoded = serde_json::to_vec(&request).map_err(|_| NotSent)?;
    encoded.push(b'\n');
    if encoded.len() > MAX_REQUEST_BYTES {
        return Err(NotSent);
    }
    let destination = Destination::prepare(path).ok_or(NotSent)?;
    let socket = crate::config::Config::load()
        .map_err(|_| NotSent)?
        .socket_path;
    let mut stream = timeout(Duration::from_secs(5), UnixStream::connect(socket))
        .await
        .map_err(|_| NotSent)?
        .map_err(|_| NotSent)?;
    // From the first write onward there is no safe automatic retry.
    let bytes = timeout(Duration::from_secs(30), async {
        stream.write_all(&encoded).await?;
        stream.shutdown().await?;
        let mut reply = Vec::new();
        stream
            .take((RESPONSE_LIMIT + 1) as u64)
            .read_to_end(&mut reply)
            .await?;
        io::Result::Ok(reply)
    })
    .await
    .map_err(|_| Unconfirmed)?
    .map_err(|_| Unconfirmed)?;
    if bytes.len() > RESPONSE_LIMIT {
        return Err(Unconfirmed);
    }
    let profile = verified_profile(&bytes, &request.id, &registration).ok_or(Unconfirmed)?;
    destination.publish(&profile).ok_or(Unconfirmed)
}

pub async fn register(path: &Path) -> ExitCode {
    attempt(path)
        .await
        .map_or_else(|outcome| outcome, |()| Outcome::Saved)
        .report()
}
