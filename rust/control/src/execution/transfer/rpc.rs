//! A single pinned worker service incarnation per stdio session. Only the
//! transport is a child of the origin. Closing it cannot cancel a running job.
use super::super::{Destination, account_command};
use devcoordinator2_worker::{Health, Reply, Request, VERSION};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

const FRAME: usize = 2 << 20;
const LOCAL: &str = ".devcoordinator2/worker";

pub(super) fn command(dest: &Destination, windows: bool) -> io::Result<Command> {
    // DC2-SSH-EXECUTION-ACCESS-20261218: use the registering account's
    // existing connection and permissions. Job content travels only on stdin.
    if dest.uid == 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "worker requires a user account",
        ));
    }
    #[cfg(test)]
    if let Some(root) = dest.target.strip_prefix("fixture/") {
        let binary = std::env::var_os("DEVCOORDINATOR2_TEST_WORKER").expect("candidate worker");
        let mut command = account_command(dest.uid, Path::new(&binary))?;
        command.arg("rpc").arg("--root").arg(root);
        return Ok(command);
    }
    if dest.target.is_empty() {
        let mut command = account_command(dest.uid, Path::new(LOCAL))?;
        command.arg("rpc");
        return Ok(command);
    }
    let mut command = account_command(dest.uid, Path::new("/usr/bin/ssh"))?;
    command.args([
        "-T",
        "-a",
        "-x",
        "-S",
        "none",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ConnectTimeout=7",
        "-o",
        "ClearAllForwardings=yes",
        "--",
        &dest.target,
        if windows {
            r".devcoordinator2\worker.exe rpc"
        } else {
            ".devcoordinator2/worker rpc"
        },
    ]);
    Ok(command)
}

pub(super) struct Session {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

fn validate(reply: Reply, expected: Option<&str>) -> io::Result<Health> {
    let health = reply
        .health
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing worker health"))?;
    if health.version != VERSION {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "incompatible worker protocol",
        ));
    }
    if health.worker_id.trim().is_empty()
        || health.worker_id.len() > 512
        || health.worker_id.chars().any(char::is_control)
        || expected.is_some_and(|id| id != health.worker_id)
    {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "worker identity mismatch",
        ));
    }
    Ok(health)
}

impl Session {
    pub(super) async fn open(
        mut command: Command,
        expected: Option<&str>,
    ) -> io::Result<(Self, Health)> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut session = Self {
            input: child.stdin.take().expect("piped input"),
            output: BufReader::new(child.stdout.take().expect("piped output")),
            child,
        };
        let health = validate(session.call(Request::Health).await?, expected)?;
        Ok((session, health))
    }

    pub(super) async fn pause(&mut self, paused: bool, expected: &str) -> io::Result<Health> {
        validate(self.call(Request::Pause { paused }).await?, Some(expected))
    }

    pub(super) async fn call(&mut self, request: Request) -> io::Result<Reply> {
        let budget = match request {
            Request::Health | Request::Pause { .. } => 15,
            // Submission hashes the complete source on the destination.
            Request::Submit { .. } => 125,
            _ => 30,
        };
        timeout(Duration::from_secs(budget), self.exchange(request))
            .await
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "worker response timed out"))?
    }

    async fn exchange(&mut self, request: Request) -> io::Result<Reply> {
        let mut frame =
            serde_json::to_vec(&request).map_err(|_| io::Error::other("invalid worker request"))?;
        frame.push(b'\n');
        if frame.len() > FRAME {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "worker request too large",
            ));
        }
        self.input.write_all(&frame).await?;
        self.input.flush().await?;
        frame.clear();
        (&mut self.output)
            .take(FRAME as u64)
            .read_until(b'\n', &mut frame)
            .await?;
        if !frame.ends_with(b"\n") {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "incomplete worker response",
            ));
        }
        let reply: Reply = serde_json::from_slice(&frame)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "malformed worker response"))?;
        if (reply.health.is_some() && !matches!(request, Request::Health | Request::Pause { .. }))
            || (!reply.data.is_empty() && !matches!(request, Request::Read { .. }))
        {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "unexpected worker response",
            ));
        }
        // Never propagate arbitrary remote errors or SSH output into job status.
        // Only a definitive rejection before submission can end automatic retries.
        match reply.error.as_deref() {
            None => Ok(reply),
            Some("invalid_job" | "different_job" | "invalid_request" | "request_too_large")
                if matches!(request, Request::Begin { .. }) =>
            {
                Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "worker rejected job definition",
                ))
            }
            Some("worker_offline" | "worker_restarted") => Err(io::Error::new(
                ErrorKind::NotConnected,
                "worker disconnected",
            )),
            Some("worker_timeout") => Err(io::Error::new(ErrorKind::TimedOut, "worker timed out")),
            Some("wrong_source_digest") => Err(io::Error::new(
                ErrorKind::InvalidData,
                "worker rejected source checksum",
            )),
            Some("wrong_result_digest") => Err(io::Error::new(
                ErrorKind::InvalidData,
                "worker rejected result checksum",
            )),
            Some(_) => Err(io::Error::other("worker request unsuccessful")),
        }
    }

    pub(super) async fn close(mut self) -> io::Result<()> {
        drop(self.input);
        let status = timeout(Duration::from_secs(2), self.child.wait())
            .await
            .map_err(|_| io::Error::new(ErrorKind::TimedOut, "worker transport did not close"))??;
        if !status.success() {
            return Err(io::Error::other("worker transport closed unexpectedly"));
        }
        Ok(())
    }
}
