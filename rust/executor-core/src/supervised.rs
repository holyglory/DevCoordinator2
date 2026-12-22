//! Explicit local descriptor custody. Only a public comparison receipt enters
//! a plan. The file, executable and independent approval stay close-on-exec.
use crate::{
    ExecutorError,
    protocol::{CheckPlan, SupervisedInput},
};
use std::{fs::File, path::Path};
use tokio::net::UnixStream;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::Handoff;

pub fn unavailable() -> ExecutorError {
    ExecutorError::new(
        "Supervised input unavailable or changed. Recheck the original read-only file, independent approval and exact local executable.",
    )
}

#[cfg(not(target_os = "linux"))]
pub struct Handoff;

#[cfg(not(target_os = "linux"))]
impl Handoff {
    pub fn from_cli(_: i32) -> Result<Self, ExecutorError> {
        Err(unavailable())
    }
    pub fn verify(&self, _: u32) -> Result<(), ExecutorError> {
        Err(unavailable())
    }
    pub fn binding(&self) -> &SupervisedInput {
        unreachable!()
    }
    pub fn matches(&self, _: &Path, _: &str, _: &str, _: &CheckPlan) -> bool {
        false
    }
    pub async fn send(&self, _: &UnixStream) -> Result<(), ExecutorError> {
        Err(unavailable())
    }
    pub async fn receive(_: &UnixStream, _: u32) -> Result<Self, ExecutorError> {
        Err(unavailable())
    }
    pub(crate) fn child_files(&self) -> Result<(File, File), ExecutorError> {
        Err(unavailable())
    }
}
