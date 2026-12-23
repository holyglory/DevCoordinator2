//! An optional one-round challenge on the existing authenticated Unix stream.
//! Normal v3 calls, the bridge, the web edge and an inline JSON assertion
//! cannot install a witness. No extra listener or reusable token is created.
use super::*;
use crate::daemon::PeerCredentials;
#[cfg(target_os = "linux")]
use devcoordinator2_api::MAX_RESPONSE_BYTES;
use devcoordinator2_api::{
    ClientContext, MAX_REQUEST_BYTES, PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope,
};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

const OPERATION: &str = "release.deliver_evidence";
const PREFIX: &str = "local-project-";
const WINDOW: Duration = Duration::from_secs(10);

// Only the installed, same-UID verifier gets a challenge. Keep the v1 envelope
// valid and bound the read deadline before waiting on a reply.
fn measurement_window(id: &str) -> Option<Duration> {
    let tail = id.strip_prefix(PREFIX)?;
    if canonical_digest(tail) {
        return Some(WINDOW);
    }
    let (timeout, nonce) = tail.split_once('-')?;
    let seconds = timeout.parse::<u64>().ok()?;
    (canonical_digest(nonce) && (1..=MAX_SECONDS).contains(&seconds))
        .then(|| Duration::from_secs(seconds))
}

pub(crate) fn requested(request: &RequestEnvelope) -> bool {
    request.operation == OPERATION
        && request.params["kind"] == "local-project"
        && measurement_window(&request.id).is_some()
}

pub(crate) fn image(path: &Path) -> Option<(u64, u64)> {
    let m = path.metadata().ok()?;
    m.is_file().then_some((m.dev(), m.ino()))
}

#[cfg(feature = "test-fixtures")]
pub(crate) fn test_image(path: &Path) -> (u64, u64) {
    image(path).expect("fixture verifier image")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    local_project_challenge: String,
}

async fn send(stream: &mut UnixStream, message: impl Serialize) -> Result<(), ProtocolError> {
    let mut bytes = serde_json::to_vec(&message).map_err(|_| refuse())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(refuse());
    }
    stream.write_all(&bytes).await.map_err(|_| refuse())
}

async fn line(stream: &mut UnixStream, limit: u64) -> Result<Vec<u8>, ProtocolError> {
    let mut bytes = vec![];
    BufReader::new(stream.take(limit + 1))
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| refuse())?;
    if bytes.len() as u64 > limit || bytes.last() != Some(&b'\n') {
        return Err(refuse());
    }
    Ok(bytes)
}

pub(crate) async fn challenge(
    stream: &mut UnixStream,
    request: &RequestEnvelope,
    peer: PeerCredentials,
    edge: Option<u32>,
    #[cfg(feature = "test-fixtures")] fixture_image: Option<(u64, u64)>,
) -> Result<Witness, ProtocolError> {
    if !cfg!(target_os = "linux")
        || peer.uid == 0
        || peer.pid <= 1
        || edge == Some(peer.uid)
        || request.client.identity.is_some()
    {
        return Err(refuse());
    }
    let expected = image(Path::new("/proc/self/exe"));
    #[cfg(feature = "test-fixtures")]
    let expected = fixture_image.or(expected);
    let executable = std::path::PathBuf::from(format!("/proc/{}/exe", peer.pid));
    if expected.is_none() || image(&executable) != expected {
        return Err(refuse());
    }
    timeout(measurement_window(&request.id).ok_or_else(refuse)?, async {
        let challenge = random_digest()?;
        send(
            stream,
            Challenge {
                local_project_challenge: challenge.clone(),
            },
        )
        .await?;
        let answer: String =
            serde_json::from_slice(&line(stream, 128).await?).map_err(|_| refuse())?;
        if !canonical_digest(&answer) || image(&executable) != expected {
            return Err(refuse());
        }
        Ok(Witness { challenge, answer })
    })
    .await
    .map_err(|_| refuse())?
}

#[cfg(target_os = "linux")]
fn answer(
    params: &Deliver,
    nonce: &str,
    project: &private::PrivateProject,
) -> Result<String, ProtocolError> {
    let worktree = Path::new(&params.path);
    let plan = super::observe::current_plan(
        worktree,
        &params.run_id,
        &params.check,
        &params.target,
        false,
    )
    .map_err(|_| {
        reason("Check the successful release run, its retained proof and the current source.")
    })?;
    let direct = super::direct_check(
        &plan,
        worktree,
        &params.run_id,
        &params.check,
        &params.target,
    )?;
    if project.release_id != params.release_id
        || plan.source_digest != params.source_sha256
        || direct.retained_artifacts[0].name != params.artifact
    {
        return Err(reason(
            "The release, source or artifact no longer matches the authorized run.",
        ));
    }
    let retained = Path::new(&plan.log_dir)
        .join("checks")
        .join(&params.check)
        .join("check/evidence/retained")
        .join(&params.artifact);
    let relative = retained
        .strip_prefix(worktree)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(refuse)?;
    let directory = private::output(worktree, relative)
        .map_err(|_| reason("The retained proof directory is absent or unsafe."))?;
    let file = private::beneath(&directory, PROJECT.as_ref(), rustix::fs::OFlags::empty())
        .map_err(|_| reason("The retained project proof is absent or unsafe."))?;
    let mut observation: Observation =
        serde_json::from_slice(&private::small_file(&file, 8192)?).map_err(|_| refuse())?;
    if observation.version != project.version {
        return Err(reason(
            "The profile version differs from the original proof.",
        ));
    }
    let retained = observation.generation.clone();
    observation.generation = project.measure()?.generation;
    observation.bind_inventory()?;
    if retained != observation.generation {
        return Err(reason(
            "The project, client or saved proof changed after the cold open.",
        ));
    }
    challenge_response(nonce, params, &plan.config_digest, &observation.generation)
}

/// Confirm the original generation as the local owner. This step never starts
/// the product or saves, updates, copies or exports any private project data.
pub async fn deliver(
    socket: &Path,
    params: Deliver,
    client: ClientContext,
) -> Result<ResponseEnvelope, ProtocolError> {
    uid()?;
    validate(&params)?;
    if client.identity.is_some() {
        return Err(refuse());
    }
    #[cfg(target_os = "linux")]
    let project = private::PrivateProject::open(&params.target, Path::new(&params.path))?;
    #[cfg(target_os = "linux")]
    let seconds = project.limits.recheck_timeout_seconds;
    #[cfg(not(target_os = "linux"))]
    let seconds = WINDOW.as_secs();
    let request = RequestEnvelope {
        protocol: PROTOCOL_VERSION,
        id: format!("{PREFIX}{seconds}-{}", random_digest()?),
        operation: OPERATION.into(),
        params: serde_json::to_value(&params).map_err(|_| refuse())?,
        client,
    };
    let mut stream = timeout(WINDOW, UnixStream::connect(socket))
        .await
        .map_err(|_| refuse())?
        .map_err(|_| refuse())?;
    let first = timeout(WINDOW, async {
        send(&mut stream, &request).await?;
        line(&mut stream, 8192).await
    })
    .await
    .map_err(|_| refuse())??;
    let message: Challenge = serde_json::from_slice(&first).map_err(|_| refuse())?;
    if !canonical_digest(&message.local_project_challenge) {
        return Err(refuse());
    }
    #[cfg(not(target_os = "linux"))]
    return Err(refuse());
    #[cfg(target_os = "linux")]
    {
        let response = timeout(
            Duration::from_secs(seconds),
            tokio::task::spawn_blocking(move || {
                answer(&params, &message.local_project_challenge, &project)
            }),
        )
        .await
        .map_err(|_| reason("The delivery recheck exceeded the profile's time limit."))?
        .map_err(|_| refuse())?
        .map_err(|e| phase_error("delivery recheck", e))?;
        let reply = timeout(WINDOW, async {
            send(&mut stream, response).await?;
            stream.shutdown().await.map_err(|_| refuse())?;
            line(&mut stream, MAX_RESPONSE_BYTES as u64).await
        })
        .await
        .map_err(|_| {
            ProtocolError::new(
                ErrorCode::DaemonUnavailable,
                "Check release.evidence_show before resubmitting this delivery",
            )
        })??;
        let receipt: ResponseEnvelope = serde_json::from_slice(&reply).map_err(|_| refuse())?;
        match &receipt {
            ResponseEnvelope::Success { id, .. } | ResponseEnvelope::Failure { id, .. }
                if id == &request.id =>
            {
                Ok(receipt)
            }
            _ => Err(refuse()),
        }
    }
}
