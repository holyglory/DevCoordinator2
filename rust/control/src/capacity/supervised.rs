//! Single-use handoff on an ordinary local capacity permit. Neither the run
//! and check names nor a plan digest on their own establish custody.
use super::*;
use devcoordinator2_executor_core::supervised::Handoff;
use tokio::net::unix::UCred;

type VerifyExecutor = dyn Fn(u32, &AtomicBool) -> bool + Send + Sync;

pub(crate) struct LocalInput {
    input: Arc<Handoff>,
    gid: u32,
    digest: String,
    verify: Box<VerifyExecutor>,
    claimed: AtomicBool,
    delivered: AtomicBool,
}

impl std::fmt::Debug for LocalInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalInput").finish_non_exhaustive()
    }
}

impl CapacityBroker {
    pub(crate) fn register_input(
        &self,
        run: &str,
        gid: u32,
        digest: String,
        input: Arc<Handoff>,
        verify: impl Fn(u32, &AtomicBool) -> bool + Send + Sync + 'static,
    ) -> Result<(), ProtocolError> {
        let mut state = self.state()?;
        if state.stopping
            || !state.registered_runs.contains_key(run)
            || state.native_runs.contains_key(run)
            || state.remote.runs.contains_key(run)
            || state.inputs.contains_key(run)
        {
            return Err(crate::supervised::refuse());
        }
        state.inputs.insert(
            run.to_owned(),
            Arc::new(LocalInput {
                input,
                gid,
                digest,
                verify: Box::new(verify),
                claimed: AtomicBool::new(false),
                delivered: AtomicBool::new(false),
            }),
        );
        Ok(())
    }

    pub(crate) fn input_delivered(&self, run: &str) -> bool {
        self.state()
            .ok()
            .and_then(|state| {
                state
                    .inputs
                    .get(run)
                    .map(|input| input.delivered.load(Ordering::Acquire))
            })
            .unwrap_or(false)
    }

    pub(super) async fn verify_input(
        &self,
        request: &AcquireRequest,
        peer: &UCred,
        stream: &mut UnixStream,
        permit: &str,
    ) -> Result<Option<Arc<LocalInput>>, ProtocolError> {
        let input = {
            let state = self.state()?;
            let Some(input) = state.inputs.get(&request.run_id) else {
                return Ok(None);
            };
            if request.leaf_id != input.input.binding().check {
                return Ok(None);
            }
            if state.registered_runs.get(&request.run_id) != Some(&peer.uid())
                || peer.gid() != input.gid
                || request.plan_digest.as_ref() != Some(&input.digest)
                || input.claimed.load(Ordering::Acquire)
            {
                return Err(crate::supervised::refuse());
            }
            Arc::clone(input)
        };
        let pid = peer
            .pid()
            .and_then(|p| u32::try_from(p).ok())
            .ok_or_else(crate::supervised::refuse)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let _stop = PeerCancellation(cancelled.clone());
        let check = Arc::clone(&input);
        let uid = peer.uid();
        let verify = tokio::task::spawn_blocking(move || {
            (check.verify)(pid, &cancelled) && check.input.verify(uid).is_ok()
        });
        let mut early = [0u8; 1];
        let verified = tokio::select! {
            result=verify=>result.unwrap_or(false),
            _=stream.read(&mut early)=>false,
        };
        if !verified || !self.is_active(permit)? {
            return Err(crate::supervised::refuse());
        }
        Ok(Some(input))
    }

    pub(super) async fn send_input(
        &self,
        input: &LocalInput,
        stream: &mut UnixStream,
        permit: &str,
    ) -> std::io::Result<()> {
        // Never send before the executor has finished the permit frame.
        // Closing the connection releases the permit even on a lost reply.
        if timeout(READ_DEADLINE, stream.read_u8()).await?? != b'I'
            || !self.is_active(permit).map_err(protocol_io)?
            || input.claimed.swap(true, Ordering::AcqRel)
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        timeout(WRITE_DEADLINE, input.input.send(stream))
            .await?
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::PermissionDenied))?;
        input.delivered.store(true, Ordering::Release);
        Ok(())
    }
}
