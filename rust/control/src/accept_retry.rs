//! Shared admission boundary for the control and executor-capacity sockets.
use std::{io, time::Duration};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::{Instant, sleep_until};

pub(crate) struct AcceptRetry {
    name: &'static str,
    // Keep the deadline outside the accept future: endpoint changes, connection
    // completions and capacity sampling can cancel that future in select!.
    retry: Option<(Instant, Duration)>,
    #[cfg(test)]
    faults: Option<tokio::sync::mpsc::UnboundedReceiver<InjectedError>>,
}
impl AcceptRetry {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            retry: None,
            #[cfg(test)]
            faults: None,
        }
    }

    pub(crate) async fn accept(&mut self, listener: &UnixListener) -> io::Result<UnixStream> {
        loop {
            if let Some((deadline, _)) = self.retry {
                sleep_until(deadline).await;
            }
            match self.next(listener).await {
                Ok(stream) => {
                    if self.retry.take().is_some() {
                        tracing::info!(
                            listener = self.name,
                            "socket acceptance resumed after descriptor pressure"
                        );
                    }
                    return Ok(stream);
                }
                Err(error) if self.defer_descriptor_error(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn defer_descriptor_error(&mut self, error: &io::Error) -> bool {
        if !matches!(
            rustix::io::Errno::from_io_error(error),
            Some(rustix::io::Errno::MFILE | rustix::io::Errno::NFILE)
        ) {
            return false;
        }
        let delay = match self.retry {
            Some((_, previous)) => (previous * 2).min(Duration::from_secs(1)),
            None => {
                tracing::warn!(listener = self.name, %error, "socket acceptance deferred under descriptor pressure");
                Duration::from_millis(50)
            }
        };
        self.retry = Some((Instant::now() + delay, delay));
        true
    }
    async fn next(&mut self, listener: &UnixListener) -> io::Result<UnixStream> {
        #[cfg(test)]
        if let Some(faults) = &mut self.faults {
            return tokio::select! {
                Some((error, seen)) = faults.recv() => {
                    let _ = seen.send(());
                    Err(error)
                }
                result = listener.accept() => result.map(|(stream, _)| stream),
            };
        }
        listener.accept().await.map(|(stream, _)| stream)
    }
    #[cfg(test)]
    pub(crate) fn inject(&mut self) -> FaultInjector {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.faults = Some(receiver);
        FaultInjector(sender)
    }
}
#[cfg(test)]
type InjectedError = (io::Error, tokio::sync::oneshot::Sender<()>);
#[cfg(test)]
pub(crate) struct FaultInjector(tokio::sync::mpsc::UnboundedSender<InjectedError>);
#[cfg(test)]
impl FaultInjector {
    pub(crate) async fn send(&self, errno: rustix::io::Errno) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.0
            .send((errno.into(), tx))
            .expect("accept loop is present");
        tokio::time::timeout(std::time::Duration::from_secs(3), rx)
            .await
            .expect("fault consumed")
            .expect("fault acknowledged");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn repeated_descriptor_errors_keep_a_capped_deadline_across_cancelled_accepts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("retry.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _client = UnixStream::connect(&path).await.unwrap();
        let mut accepts = AcceptRetry::new("fixture");
        for ms in [50, 100, 200, 400, 800, 1000, 1000] {
            assert!(accepts.defer_descriptor_error(&rustix::io::Errno::MFILE.into()));
            let (until, delay) = accepts.retry.unwrap();
            assert_eq!(delay, Duration::from_millis(ms));
            assert_eq!(until, Instant::now() + delay);
        }
        let start = Instant::now();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), accepts.accept(&listener))
                .await
                .is_err()
        );
        assert_eq!(accepts.retry.unwrap().0, start + Duration::from_secs(1));
        accepts.accept(&listener).await.unwrap();
        assert_eq!(Instant::now(), start + Duration::from_secs(1));
        assert!(accepts.retry.is_none());
        assert!(!accepts.defer_descriptor_error(&rustix::io::Errno::BADF.into()));
    }
}
