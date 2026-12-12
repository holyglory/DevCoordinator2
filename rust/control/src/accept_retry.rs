//! Shared admission boundary for the control and executor-capacity sockets.
use std::io;
use tokio::net::{UnixListener, UnixStream};

#[derive(Default)]
pub(crate) struct AcceptRetry {
    #[cfg(test)]
    faults: Option<tokio::sync::mpsc::UnboundedReceiver<InjectedError>>,
}
impl AcceptRetry {
    pub(crate) async fn accept(&mut self, listener: &UnixListener) -> io::Result<UnixStream> {
        self.next(listener).await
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
        self.0.send((errno.into(), tx)).expect("accept loop is present");
        tokio::time::timeout(std::time::Duration::from_secs(3), rx).await.expect("fault consumed").expect("fault acknowledged");
    }
}
