//! Shared destination scheduling policy and the SSH worker wire contract.
pub mod wire;
pub use wire::*;
mod metrics;
mod policy;
pub use metrics::MetricsSampler;
pub use policy::{CPU_HOT, CPU_WINDOW, QUIET_CPU, QUIET_WINDOW, Scheduler, WARMUP};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn digest_file(path: &Path) -> io::Result<String> {
    let mut sha = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
    }
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
pub fn fresh_id() -> io::Result<String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(io::Error::other)?;
    Ok(format!("{:032x}", u128::from_be_bytes(id)))
}
pub mod archive;

#[cfg(unix)]
fn broker(request: serde_json::Value) -> io::Result<serde_json::Value> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("/usr/local/bin/devcoordinator2")
        .args(["call", "execution.broker", "--params-file", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let payload = serde_json::to_vec(&request)?;
    let sent = child.stdin.take().unwrap().write_all(&payload);
    let response = child.wait_with_output()?;
    sent?;
    if !response.status.success() {
        return Err(io::Error::other("Coordinator admission unavailable"));
    }
    let mut envelope: serde_json::Value = serde_json::from_slice(&response.stdout)?;
    if envelope["ok"] != true {
        return Err(io::Error::other("Coordinator admission refused"));
    }
    Ok(envelope["data"].take())
}
#[cfg(not(unix))]
fn broker(_: serde_json::Value) -> io::Result<serde_json::Value> {
    Err(io::Error::other("Local Coordinator unavailable"))
}

pub fn coordinator_sync(active: &[QueueItem]) -> io::Result<Health> {
    let mut result = broker(serde_json::json!({"action":"sync","active":active}))?;
    Ok(serde_json::from_value(result["health"].take())?)
}
pub fn coordinator_admit(item: &QueueItem) -> io::Result<bool> {
    let result = broker(serde_json::json!({"action":"admit","item":item}))?;
    Ok(result["granted"] == true)
}
