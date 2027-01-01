//! Filesystem cleanup is Linux-native; other clients keep the typed interface.
/// Only an already bound managed compiler target gets the larger aggregate
/// walk. Source snapshots, discovery and the per-directory name limit stay
/// independent of this allowance.
#[derive(Clone, Copy)]
pub(crate) enum TreeScope {
    Ordinary,
    ManagedBuild,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Measurement {
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub newest_modified_ns: i128,
    pub entries: usize,
    pub nested_git: bool,
    pub protected_metadata: bool,
    pub multiply_linked: bool,
    /// Private evidence from the nofollow directory walk. Checkout snapshots
    /// use their own content proof and never supply this observation.
    #[serde(skip)]
    pub(crate) directory_baseline: Option<[u8; 32]>,
}

/// A zero-byte regular `.git` is neither a Git directory nor a gitdir pointer.
/// Pass mode/size from nofollow metadata. This predicate classifies an entry;
/// it does not authorize deletion or relax a caller's cache-context checks.
#[cfg(target_os = "linux")]
pub(crate) fn inert_empty_git_marker(name: &std::ffi::OsStr, mode: u32, size: u64) -> bool {
    name == ".git" && mode & libc::S_IFMT == libc::S_IFREG && size == 0
}

pub(crate) fn protected_metadata_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|n| n.strip_prefix("checkout-recovery-"))
        .is_some_and(crate::storage::lifecycle::valid_copy_id)
        || matches!(
            name.to_str(),
            Some(
                ".ssh"
                    | ".aws"
                    | ".gnupg"
                    | "sessions"
                    | "archived_sessions"
                    | ".env"
                    | ".netrc"
                    | ".npmrc"
                    | "auth.json"
                    | "credentials.json"
                    | "id_rsa"
                    | "id_ed25519"
            )
        )
}

/// Reuse the existing ignored-file review scope for checkout removal. Parent
/// directories of allowed metadata remain traversable; retained logs, chat
/// histories and other data are protected. The root Git store is separately
/// reviewed through every ref/stash before an independent clone is removed.
#[cfg(target_os = "linux")]
pub(crate) fn checkout_entry_protected(relative: &std::path::Path, is_directory: bool) -> bool {
    use std::path::Component;
    let components = relative.components().collect::<Vec<_>>();
    if components
        .first()
        .is_some_and(|part| matches!(part,Component::Normal(name) if *name==".git"))
    {
        return false;
    }
    let metadata = components
        .iter()
        .position(|part| matches!(part,Component::Normal(name) if *name==".devcoordinator"));
    let scoped = metadata
        .map(|index| components[index..].iter().collect::<std::path::PathBuf>())
        .unwrap_or_else(|| relative.to_path_buf());
    if is_directory
        && matches!(
            scoped.to_str(),
            Some(".devcoordinator" | ".devcoordinator/test" | ".devcoordinator/test/current")
        )
    {
        return false;
    }
    !super::native::HostBackend::ignored_review_path_allowed(&scoped)
}

#[cfg(target_os = "linux")]
#[path = "fs_linux.rs"]
mod platform;
#[cfg(not(target_os = "linux"))]
#[path = "fs_unavailable.rs"]
mod platform;
pub use platform::*;
