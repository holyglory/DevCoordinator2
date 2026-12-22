use super::{CheckPlan, ExecutorError, File, Path, SupervisedInput, UnixStream, unavailable};
use rustix::fs::{Mode, OFlags, ResolveFlags};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use sha2::{Digest, Sha256};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use tokio::io::Interest;

const MAX_APPROVAL: u64 = 8192;
const MAX_INPUT: u64 = 64 * 1024 * 1024;
const MAX_PROGRAM: u64 = 512 * 1024 * 1024;

// No Debug or serialization. Files remain pinned through admission. The
// independently held approval is never an argument or part of repository state.
pub struct Handoff {
    worktree: PathBuf,
    files: [File; 3],
    binding: SupervisedInput,
    test: String,
    config: String,
    program: String,
}

struct Approval {
    digest: [u8; 32],
    worktree: PathBuf,
    input: String,
    executable: String,
    config: String,
    test: String,
    check: String,
    program: String,
}

fn path(file: &File) -> Option<PathBuf> {
    let name = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
    let actual = file.metadata().ok()?;
    let visible = std::fs::symlink_metadata(&name).ok()?;
    (name.is_absolute() && actual.dev() == visible.dev() && actual.ino() == visible.ino())
        .then_some(name)
}

fn private_path(name: &Path) -> bool {
    name.ancestors().skip(1).all(|p| {
        matches!(std::fs::symlink_metadata(p.join(".git")),Err(e) if e.kind()==io::ErrorKind::NotFound)
        && !p.ends_with(".devcoordinator")
    })
}

fn stamp(file: &File, uid: u32, limit: u64, program: bool) -> Option<[u64; 6]> {
    let flags = rustix::fs::fcntl_getfl(file).ok()?;
    let m = file.metadata().ok()?;
    if flags.intersects(OFlags::WRONLY | OFlags::RDWR | OFlags::PATH)
        || !m.is_file()
        || m.len() == 0
        || m.len() > limit
        || uid == 0
        || (if program {
            (m.uid() != uid && m.uid() != 0) || m.mode() & 0o6022 != 0 || m.mode() & 0o111 == 0
        } else {
            m.uid() != uid || m.mode() & 0o7777 != 0o400 || m.nlink() != 1
        })
    {
        return None;
    }
    Some([
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime() as u64,
        m.ctime_nsec() as u64,
        m.uid() as u64,
    ])
}

fn independent(file: &File, uid: u32) -> Option<Approval> {
    let state = stamp(file, uid, MAX_APPROVAL, false)?;
    if !private_path(&path(file)?) {
        return None;
    }
    let mut bytes = vec![0u8; state[2] as usize];
    file.read_exact_at(&mut bytes, 0).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut lines = text.lines();
    let result = Approval {
        digest: Sha256::digest(&bytes).into(),
        input: lines.next()?.into(),
        executable: lines.next()?.into(),
        config: lines.next()?.into(),
        test: lines.next()?.into(),
        check: lines.next()?.into(),
        program: lines.next()?.into(),
        worktree: lines.next()?.into(),
    };
    (lines.next().is_none()
        && stamp(file, uid, MAX_APPROVAL, false)? == state
        && Path::new(&result.program).is_absolute()
        && [&result.input, &result.executable, &result.config]
            .iter()
            .all(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }))
    .then_some(result)
}

fn digest(file: &File, len: u64) -> Option<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut pos = 0;
    while pos < len {
        let n = (len - pos).min(buffer.len() as u64) as usize;
        file.read_exact_at(&mut buffer[..n], pos).ok()?;
        hash.update(&buffer[..n]);
        pos += n as u64;
    }
    Some(crate::evidence::lower_hex(&hash.finalize()))
}

// Verify the inherited open mode *before* opening a new file description.
// This also gives each child an independent offset, including on retry.
fn inherited(fd: i32) -> Option<File> {
    // SAFETY: F_GETFL just tests an integer descriptor, including EBADF.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let name = format!("/proc/self/fd/{fd}");
    if flags < 0
        || flags & (libc::O_ACCMODE | libc::O_PATH) != libc::O_RDONLY
        || !std::fs::metadata(&name).ok()?.is_file()
    {
        return None;
    }
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(name)
        .ok()
}

impl Handoff {
    pub fn from_cli(approval_fd: i32) -> Result<Self, ExecutorError> {
        let uid = rustix::process::getuid().as_raw();
        if approval_fd < 3 {
            return Err(unavailable());
        }
        let input = inherited(0).ok_or_else(unavailable)?;
        let approval = inherited(approval_fd).ok_or_else(unavailable)?;
        let approved = independent(&approval, uid).ok_or_else(unavailable)?;
        // Inspect the inode without opening a device or FIFO for reading.
        // Only reopen that exact pinned inode after checking its type.
        let pinned = rustix::fs::openat2(
            rustix::fs::CWD,
            &approved.program,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map(File::from)
        .map_err(|_| unavailable())?;
        if !pinned.metadata().is_ok_and(|m| m.is_file()) {
            return Err(unavailable());
        }
        let program = File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
            .map_err(|_| unavailable())?;
        Self::inspect([input, approval, program], uid).ok_or_else(unavailable)
    }

    fn inspect(files: [File; 3], uid: u32) -> Option<Self> {
        let [input, approval, program] = &files;
        let stamps = || {
            Some([
                stamp(input, uid, MAX_INPUT, false)?,
                stamp(approval, uid, MAX_APPROVAL, false)?,
                stamp(program, uid, MAX_PROGRAM, true)?,
            ])
        };
        let original = stamps()?;
        let grant = independent(approval, uid)?;
        let executable = path(program)?;
        let mut magic = [0; 4];
        program.read_exact_at(&mut magic, 0).ok()?;
        if original[0] == original[1]
            || !private_path(&path(input)?)
            || magic != *b"\x7fELF"
            || executable.as_os_str() != grant.program.as_str()
            || matches!(
                executable.file_name()?.to_str()?,
                "cargo"
                    | "rustup"
                    | "sh"
                    | "bash"
                    | "env"
                    | "devcoordinator2-tooling"
                    | "devcoordinator2-executor"
                    | "devcoordinator2-worker"
                    | "devcoordinator2"
            )
            || digest(input, original[0][2])? != grant.input
            || digest(program, original[2][2])? != grant.executable
            || stamps()? != original
        {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(b"supervised-input-v1");
        for stamp in original {
            for part in stamp {
                hash.update(part.to_be_bytes());
            }
        }
        hash.update(grant.digest);
        Some(Self {
            files,
            worktree: grant.worktree,
            binding: SupervisedInput {
                check: grant.check,
                binding_id: crate::evidence::lower_hex(&hash.finalize()),
            },
            config: grant.config,
            test: grant.test,
            program: grant.program,
        })
    }

    pub fn verify(&self, uid: u32) -> Result<(), ExecutorError> {
        let [input, approval, program] = &self.files;
        let files = [input, approval, program].map(|f| f.try_clone().map_err(|_| unavailable()));
        let [a, b, c] = files;
        let current = Self::inspect([a?, b?, c?], uid).ok_or_else(unavailable)?;
        if current.binding != self.binding {
            return Err(unavailable());
        }
        Ok(())
    }

    pub fn binding(&self) -> &SupervisedInput {
        &self.binding
    }

    pub fn matches(&self, worktree: &Path, test: &str, config: &str, check: &CheckPlan) -> bool {
        self.worktree == worktree
            && self.test == test
            && self.config == config
            && check.name == self.binding.check
            && check.supports_supervision()
            && self.files[..2]
                .iter()
                .all(|f| path(f).is_some_and(|p| !p.starts_with(worktree)))
            && check
                .command
                .as_ref()
                .and_then(|c| c.first())
                .is_some_and(|c| c == &self.program)
    }

    pub(crate) fn child_files(&self) -> Result<(File, File), ExecutorError> {
        self.verify(rustix::process::getuid().as_raw())?;
        let input = inherited(self.files[0].as_raw_fd()).ok_or_else(unavailable)?;
        // Keep above reserved diagnostic/event descriptor numbers.
        let executable =
            rustix::io::fcntl_dupfd_cloexec(&self.files[2], 200).map_err(|_| unavailable())?;
        Ok((input, File::from(executable)))
    }

    pub async fn send(&self, socket: &UnixStream) -> Result<(), ExecutorError> {
        socket
            .async_io(Interest::WRITABLE, || {
                let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
                let mut buffer = SendAncillaryBuffer::new(&mut space);
                let fds = self.files.each_ref().map(AsFd::as_fd);
                if !buffer.push(SendAncillaryMessage::ScmRights(&fds)) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                let n = sendmsg(
                    socket,
                    &[IoSlice::new(b"I")],
                    &mut buffer,
                    SendFlags::NOSIGNAL,
                )?;
                if n != 1 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                Ok(())
            })
            .await
            .map_err(|_| unavailable())
    }

    pub async fn receive(socket: &UnixStream, uid: u32) -> Result<Self, ExecutorError> {
        let files = socket
            .async_io(Interest::READABLE, || {
                let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
                let mut buffer = RecvAncillaryBuffer::new(&mut space);
                let mut byte = [0];
                let result = recvmsg(
                    socket,
                    &mut [IoSliceMut::new(&mut byte)],
                    &mut buffer,
                    RecvFlags::CMSG_CLOEXEC,
                )?;
                if result.bytes != 1
                    || byte != *b"I"
                    || result
                        .flags
                        .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let mut fds = Vec::new();
                for message in buffer.drain() {
                    let RecvAncillaryMessage::ScmRights(rights) = message else {
                        return Err(io::ErrorKind::InvalidData.into());
                    };
                    fds.extend(rights.map(File::from));
                }
                fds.try_into()
                    .map_err(|_| io::ErrorKind::InvalidData.into())
            })
            .await
            .map_err(|_| unavailable())?;
        tokio::task::spawn_blocking(move || Self::inspect(files, uid))
            .await
            .ok()
            .flatten()
            .ok_or_else(unavailable)
    }
}
