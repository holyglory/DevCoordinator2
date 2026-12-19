//! Direct release-check command. All project interaction runs as the owner.
use super::private::PrivateProject;
use super::*;
use crate::test_state::TestRunStore;
use devcoordinator2_api::{
    completion::Manifest,
    delivery::{Verification, VerificationObservation},
    results::TestStatus,
};
use devcoordinator2_executor_protocol::ExecutionPlan;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Pid, WaitId, WaitIdOptions};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt},
    process::CommandExt,
};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

fn now() -> Result<u64, ProtocolError> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| d.as_millis().try_into().ok())
        .ok_or_else(refuse)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Opened {
    version: u8,
    phase: String,
    pid: u32,
    generation_sha256: String,
    response_sha256: String,
    #[serde(default)]
    saved_source_sha256: Option<String>,
    #[serde(default)]
    working_sha256: Option<String>,
    #[serde(default)]
    children_sha256: Option<String>,
}

async fn interact(
    project: &PrivateProject,
    phase: &str,
    prior_pids: &mut Vec<u32>,
) -> Result<(private::Measurement, Step), ProtocolError> {
    project.unchanged_bindings()?;
    let challenge = random_digest()?;
    let mut request = serde_json::json!({
        "version":project.version, "phase":phase, "challenge":challenge
    });
    if project.version == 3 {
        request["children"] = serde_json::json!(
            project
                .children
                .iter()
                .map(|child| child.version())
                .collect::<Vec<_>>()
        );
    }
    let mut input = serde_json::to_vec(&request).map_err(|_| refuse())?;
    input.push(b'\n');
    // Pin above the entire destination range, including the 16 child slots,
    // so dup2 never overwrites a source before the next iteration.
    let pinned = rustix::io::fcntl_dupfd_cloexec(&project.client, 32).map_err(|_| refuse())?;
    let directories = std::iter::once(&project.root)
        .chain(project.children.iter().map(|c| &c.root))
        .map(|directory| rustix::io::fcntl_dupfd_cloexec(directory, 32).map_err(|_| refuse()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut command = Command::new(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // SAFETY: this pre-exec hook makes only direct Linux syscalls. The
    // pinned project descriptors live through spawn. No service handles
    // or inherited completion channels are passed to the product.
    unsafe {
        command.as_std_mut().pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(
                    libc::SYS_close_range,
                    4u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            for (index, directory) in directories.iter().enumerate() {
                if libc::dup2(directory.as_raw_fd(), 3 + index as i32) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|_| reason("The pinned client did not start."))?;
    let pid = child.id().ok_or_else(refuse)?;
    if prior_pids.contains(&pid) {
        return Err(refuse());
    }
    prior_pids.push(pid);
    let read = async {
        let mut stdin = child.stdin.take().ok_or_else(refuse)?;
        stdin.write_all(&input).await.map_err(|_| refuse())?;
        drop(stdin);
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .ok_or_else(refuse)?
            .take(1025)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| refuse())?;
        if bytes.len() > 1024 || !child.wait().await.is_ok_and(|status| status.success()) {
            return Err(reason("The client failed or exceeded its reply limit."));
        }
        serde_json::from_slice::<Opened>(&bytes)
            .map_err(|_| reason("The client returned an invalid reply."))
    };
    let opened = tokio::time::timeout(
        Duration::from_secs(project.limits.client_timeout_seconds),
        read,
    )
    .await
    .map_err(|_| reason("The client exceeded the configured time limit."))??;
    // The direct child was reaped above. Any adopted helper, including one
    // still shutting down, prevents us from proving a cold reopen.
    if !matches!(
        rustix::process::waitid(
            WaitId::All,
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT
        ),
        Err(rustix::io::Errno::CHILD)
    ) {
        return Err(reason(
            "A client helper was still running after the operation.",
        ));
    }
    let measured = project.measure()?;
    let generation = &measured.generation;
    if opened.version != project.version
        || opened.phase != phase
        || opened.pid != pid
        || generation.bytes == 0
        || opened.generation_sha256 != generation.generation_sha256
        || opened.saved_source_sha256 != generation.saved_source_sha256
        || opened.working_sha256 != generation.working_sha256
        || opened.children_sha256 != generation.children_sha256
        || opened.response_sha256
            != response(
                project.version,
                phase,
                &challenge,
                &generation.generation_sha256,
            )
    {
        return Err(reason(
            "The client reply did not match the independently measured project.",
        ));
    }
    let step = Step {
        phase: phase.to_owned(),
        challenge,
        generation_sha256: opened.generation_sha256,
        response_sha256: opened.response_sha256,
        at_ms: now()?,
    };
    Ok((measured, step))
}

fn publish(directory: &File, name: &str, bytes: &[u8]) -> Result<(), ProtocolError> {
    if bytes.len() > 8192 {
        return Err(refuse());
    }
    let mut output = File::from(
        rustix::fs::openat(
            directory,
            name,
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| refuse())?,
    );
    output
        .write_all(bytes)
        .and_then(|_| output.sync_all())
        .map_err(|_| refuse())
}

/// A saved "running" summary, even with a matching caller and command,
/// cannot authorize the verifier to perform an ungoverned product save.
fn executor_context(
    root: &Path,
    plan: &ExecutionPlan,
    check: &str,
    running: bool,
) -> Result<(), ProtocolError> {
    let path = Path::new(&plan.log_dir);
    let relative = path
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(refuse)?;
    let log = private::output(root, relative)?;
    let lease = private::beneath(&log, "active.lock".as_ref(), OFlags::empty())?;
    let meta = lease.metadata().map_err(|_| refuse())?;
    if !meta.is_file()
        || meta.uid() != uid()?
        || meta.nlink() != 1
        || meta.len() != 0
        || meta.mode() & 0o077 != 0
    {
        return Err(refuse());
    }
    let lock = rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockShared);
    if !running {
        lock.map_err(|_| refuse())?;
        return match rustix::fs::statat(
            &log,
            "finalization.pending",
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(rustix::io::Errno::NOENT) => Ok(()),
            _ => Err(refuse()),
        };
    }
    let evidence = path.join("checks").join(check).join("check/evidence");
    let fd = std::env::var("DEVCOORDINATOR_DIAGNOSTIC_FD")
        .ok()
        .and_then(|fd| fd.parse::<u32>().ok())
        .filter(|fd| *fd > 2)
        .ok_or_else(refuse)?;
    if lock != Err(rustix::io::Errno::WOULDBLOCK)
        || std::env::var_os("DEVCOORDINATOR_EVIDENCE_DIR").as_deref() != Some(evidence.as_os_str())
        || !std::fs::metadata(format!("/proc/self/fd/{fd}")).is_ok_and(|m| m.file_type().is_fifo())
    {
        return Err(refuse());
    }
    Ok(())
}

pub(super) fn current_plan(
    root: &Path,
    run_id: &str,
    check: &str,
    target: &str,
    running: bool,
) -> Result<ExecutionPlan, ProtocolError> {
    let owner = uid()?;
    let store = TestRunStore;
    let (dir, summary) = store
        .open_proof_run(root, run_id, running)
        .ok()
        .flatten()
        .ok_or_else(refuse)?;
    let plan = store
        .read_current_plan(&dir)
        .ok()
        .flatten()
        .ok_or_else(refuse)?;
    let direct = super::direct_check(&plan, root, run_id, check, target)?;
    executor_context(root, &plan, check, running)?;
    let command = direct.command.as_ref().ok_or_else(refuse)?;
    let configured = std::fs::metadata(&command[0]).map_err(|_| refuse())?;
    let actual = std::fs::metadata("/proc/self/exe").map_err(|_| refuse())?;
    let spec =
        crate::repository_config::load_test_spec(root, Some(&plan.test)).map_err(|_| refuse())?;
    if (configured.dev(), configured.ino()) != (actual.dev(), actual.ino())
        || store.owner(&dir).map_err(|_| refuse())?.0 != owner
        || summary.caller_uid != owner
        || summary.execution_uid.unwrap_or(owner) != owner
        || summary.run_id != run_id
        || summary.test != plan.test
        || !summary.readiness_eligible
        || summary.status
            != if running {
                TestStatus::Running
            } else {
                TestStatus::Passed
            }
        || spec.config_digest != plan.config_digest
        || spec.checks.len() != plan.checks.len()
        || !spec.checks.iter().all(|configured| {
            plan.checks.iter().any(|planned| {
                configured.name == planned.name
                    && configured.command == planned.command
                    && configured.role == planned.role
                    && configured.tier == planned.tier
            })
        })
        || !spec.checks.iter().any(|c| {
            c.name == check
                && c.command.as_ref() == Some(command)
                && c.retained_artifacts == direct.retained_artifacts
                && c.cwd == root.to_string_lossy()
        })
        || devcoordinator2_executor_core::source_digest(root).map_err(|_| refuse())?
            != plan.source_digest
    {
        return Err(refuse());
    }
    Ok(plan)
}

pub(super) async fn run(target: String, output: String) -> Result<(), ProtocolError> {
    let root = std::env::current_dir().map_err(|_| refuse())?;
    let run_id = std::env::var("DEVCOORDINATOR_RUN_ID").map_err(|_| refuse())?;
    let check = std::env::var("DEVCOORDINATOR_CHECK_NAME").map_err(|_| refuse())?;
    let plan = current_plan(&root, &run_id, &check, &target, true).map_err(|_| {
        reason("Before saving, start the configured release check in its authorized checkout.")
    })?;
    let direct = super::direct_check(&plan, &root, &run_id, &check, &target)?;
    if direct.retained_artifacts[0].path != output {
        return Err(refuse());
    }
    let project = PrivateProject::open(&target, &root)?;
    let directory = private::output(&root, &output).map_err(|_| {
        reason("Before saving, create the declared proof directory in the checkout.")
    })?;
    let contents = || {
        private::small_file(
            &private::beneath(&directory, COMPLETION.as_ref(), OFlags::empty())?,
            32 * 1024,
        )
    };
    let completion = contents().map_err(|_| {
        reason("Before saving, prepare the completion record in the proof directory.")
    })?;
    let manifest: Manifest = serde_json::from_slice(&completion)
        .map_err(|_| reason("Before saving, check the completion record format."))?;
    if !super::covers(&manifest, &run_id, &check, &plan)
        || rustix::fs::Dir::read_from(&directory)
            .map_err(|_| refuse())?
            .any(|entry| {
                !entry.is_ok_and(|entry| {
                    matches!(
                        entry.file_name().to_bytes(),
                        b"." | b".." | b"completion.json"
                    )
                })
            })
    {
        return Err(reason(
            "Before saving, the proof directory must contain only the completion record for this run.",
        ));
    }
    let initial = project
        .measure()
        .map_err(|e| phase_error("before save", e))?;
    // Keep the client and its helpers in the executor's dedicated process
    // group for cancellation and error cleanup. This one-command observer
    // adopts any orphaned helpers so each phase can verify a complete exit.
    if rustix::process::getpgrp() != rustix::process::getpid() {
        return Err(refuse());
    }
    rustix::process::set_child_subreaper(Some(Pid::INIT)).map_err(|_| refuse())?;
    let mut pids = vec![];
    let (saved, save) = interact(&project, "save", &mut pids)
        .await
        .map_err(|e| phase_error("save", e))?;
    // Neither updating the runtime nor committing the original files is a save.
    if initial.design == saved.design || initial.registration != saved.registration {
        return Err(reason(
            "Save did not change the design or changed its registration.",
        ));
    }
    if initial.children_identity != saved.children_identity {
        return Err(reason(
            "An authorized child project changed during the save.",
        ));
    }
    let (first, open) = interact(&project, "open", &mut pids)
        .await
        .map_err(|e| phase_error("open", e))?;
    if first != saved || open.at_ms <= save.at_ms {
        return Err(reason(
            "The first open did not confirm the same saved project and a later time.",
        ));
    }
    let (cold, cold_open) = interact(&project, "cold_open", &mut pids)
        .await
        .map_err(|e| phase_error("cold open", e))?;
    if cold != saved || cold_open.at_ms <= open.at_ms || contents()? != completion {
        return Err(reason(
            "The cold open did not confirm the same project, completion record and a later time.",
        ));
    }
    let checked_at_ms = cold_open.at_ms;
    let mut proof = Observation {
        version: project.version,
        release_id: project.release_id,
        run_id,
        check,
        target: target.clone(),
        source_sha256: plan.source_digest.clone(),
        config_sha256: plan.config_digest,
        completion_sha256: digest(completion),
        limitations: LIMITS.map(str::to_owned),
        generation: saved.generation,
        steps: [save, open, cold_open],
    };
    proof.bind_inventory()?;
    let bytes = serde_json::to_vec(&proof).map_err(|_| refuse())?;
    let verification = Verification {
        version: 1,
        kind: Kind::LocalProject,
        target,
        source_sha256: plan.source_digest,
        file: PROJECT.into(),
        observed_sha256: digest(&bytes),
        checked_at_ms,
        access: ACCESS.into(),
        observation: VerificationObservation::LocalProjectReopened,
        deployment: None,
        native_console: None,
    };
    publish(&directory, PROJECT, &bytes).map_err(|_| {
        reason("The save and opens finished, but the project proof could not be written.")
    })?;
    publish(
        &directory,
        VERIFICATION,
        &serde_json::to_vec(&verification).map_err(|_| refuse())?,
    )
    .map_err(|_| {
        reason("The save and opens finished, but the delivery record could not be written.")
    })?;
    directory
        .sync_all()
        .map_err(|_| reason("The proof directory could not be synchronized."))
}
