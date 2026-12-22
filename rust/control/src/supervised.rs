//! Private continuation on the same authenticated Unix request. An API field
//! selects the leaf, but never substitutes for the operator's descriptors.
use crate::daemon::PeerCredentials;
use crate::local_project::transport::image;
use devcoordinator2_api::{ErrorCode, ProtocolError, RequestEnvelope};
use devcoordinator2_executor_core::supervised::{Handoff, unavailable};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;

const WINDOW: Duration = Duration::from_secs(30);

pub(crate) fn refuse() -> ProtocolError {
    ProtocolError::new(ErrorCode::PermissionDenied, unavailable().to_string())
}

pub(crate) fn requested(request: &RequestEnvelope) -> bool {
    matches!(request.operation.as_str(), "test.start" | "test.retry")
        && !request.params["supervised_check"].is_null()
}

pub(crate) async fn submit(socket: &mut UnixStream, input: &Handoff) -> Result<(), ProtocolError> {
    let peer = socket.peer_cred().map_err(|_| refuse())?;
    if peer.uid() != 0
        && !(cfg!(feature = "test-fixtures") && peer.uid() == rustix::process::getuid().as_raw())
    {
        return Err(refuse());
    }
    timeout(WINDOW, async {
        if socket.read_u8().await.map_err(|_| refuse())? != b'I' {
            return Err(refuse());
        }
        // This commitment comes from the original call, including after waits.
        socket
            .write_all(input.binding().binding_id.as_bytes())
            .await
            .map_err(|_| refuse())?;
        input.send(socket).await.map_err(|_| refuse())
    })
    .await
    .map_err(|_| refuse())?
}

pub(crate) async fn challenge(
    socket: &mut UnixStream,
    request: &RequestEnvelope,
    peer: PeerCredentials,
    edge: Option<u32>,
    #[cfg(feature = "test-fixtures")] fixture_image: Option<(u64, u64)>,
) -> Option<Handoff> {
    if !cfg!(target_os = "linux")
        || peer.uid == 0
        || peer.pid <= 1
        || edge == Some(peer.uid)
        || request.client.identity.is_some()
    {
        return None;
    }
    let expected = image(Path::new("/proc/self/exe"));
    #[cfg(feature = "test-fixtures")]
    let expected = fixture_image.or(expected);
    let executable = std::path::PathBuf::from(format!("/proc/{}/exe", peer.pid));
    if expected.is_none() || image(&executable) != expected {
        return None;
    }
    timeout(WINDOW, async {
        socket.write_all(b"I").await.ok()?;
        let mut stamp = [0; 64];
        socket.read_exact(&mut stamp).await.ok()?;
        let input = Handoff::receive(socket, peer.uid).await.ok()?;
        (stamp == input.binding().binding_id.as_bytes()
            && request.params["supervised_check"] == input.binding().check
            && image(&executable) == expected)
            .then_some(input)
    })
    .await
    .ok()
    .flatten()
}
