//! Permanent registered identities and explicit verified source relocation.
//! Paths locate a current source; neither historical paths nor Git config grant
//! authority. The external operator moves/repairs Git between prepare and verify.

use super::*;
use crate::access::Caller;
use devcoordinator2_api::project::relocation as api;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(crate) mod cohort;
mod cwd_reader;
pub mod installer;
mod mounted;
mod project_data;
mod retained_history;
mod terminal_lineage;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct NativeIdentity {
    repository_root: String,
    common: String,
    worktree_root: String,
    // A data-only historical row has no Git directory to bind.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    git: String,
    git_relative: String,
}

fn blocked(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, message)
}

fn db_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        other => super::database_error(other),
    }
}

pub(crate) fn verification_uid(
    database: &Database,
    repository_id: &str,
    root: &Path,
    registered_uid: u32,
    caller_uid: Option<u32>,
) -> Result<u32, ProtocolError> {
    if registered_uid != 0 {
        return Ok(registered_uid);
    }
    if let Some(uid) = caller_uid.filter(|uid| *uid != 0) {
        return Ok(uid);
    }
    // For ownerless background observations, use the owner of the pinned physical
    // repository. A replacement at its old path cannot select a new Git principal.
    let directory = crate::storage::fs::open_directory(root)?;
    let metadata = directory
        .metadata()
        .map_err(|_| blocked("checkout owner is unavailable"))?;
    let identity = open_directory_identity(&directory, &metadata)?;
    let pinned = database.read(|connection| {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM repository_native_identities WHERE repository_id=$1 AND root_identity=$2)",
            (repository_id, &identity),
            |row| row.get::<_, bool>(0),
        ).map_err(DatabaseError::from)
    }).map_err(db_error)?;
    if pinned && metadata.uid() != 0 {
        return Ok(metadata.uid());
    }
    Err(ProtocolError::new(
        ErrorCode::PermissionDenied,
        "a verified non-root Git execution account is required",
    ))
}

pub(crate) fn directory_identity(path: &Path) -> Result<String, ProtocolError> {
    if path.canonicalize().ok().as_deref() != Some(path) {
        return Err(blocked(
            "source identity requires an exact physical directory without symlinks",
        ));
    }
    // Open every component without following symlinks, then obtain both the
    // filesystem metadata and generation-bearing handle from this one FD.
    let directory = crate::storage::fs::open_directory(path)?;
    let metadata = directory
        .metadata()
        .map_err(|_| blocked("registered source is unavailable"))?;
    open_directory_identity(&directory, &metadata)
}

pub(super) fn open_directory_identity(
    directory: &std::fs::File,
    metadata: &std::fs::Metadata,
) -> Result<String, ProtocolError> {
    let handle = directory_handle(directory)?;
    Ok(format!(
        "linux-handle-v1:{:x}:{:x}:{handle}",
        metadata.dev(),
        metadata.ino()
    ))
}

#[cfg(target_os = "linux")]
fn directory_handle(directory: &std::fs::File) -> Result<String, ProtocolError> {
    const MAX_HANDLE_BYTES: usize = 128;
    #[repr(C)]
    struct BoundedFileHandle {
        handle_bytes: libc::c_uint,
        handle_type: libc::c_int,
        bytes: [u8; MAX_HANDLE_BYTES],
    }
    let mut handle = BoundedFileHandle {
        handle_bytes: MAX_HANDLE_BYTES as libc::c_uint,
        handle_type: 0,
        bytes: [0; MAX_HANDLE_BYTES],
    };
    let mut mount_id = 0;
    // Linux file handles include the inode generation on ext4 and tmpfs.
    // They survive rename/content changes but distinguish inode reuse; ctime,
    // birthtime and dev/inode alone do not provide that guarantee.
    // SAFETY: repr(C) preserves the file_handle header followed by 128 writable
    // bytes. The live nofollow directory FD and empty NUL-terminated path make
    // AT_EMPTY_PATH identify that FD rather than resolving the pathname again.
    let result = unsafe {
        libc::name_to_handle_at(
            directory.as_raw_fd(),
            c"".as_ptr(),
            std::ptr::from_mut(&mut handle).cast::<libc::file_handle>(),
            &mut mount_id,
            libc::AT_EMPTY_PATH,
        )
    };
    let length = handle.handle_bytes as usize;
    if result != 0 || length == 0 || length > MAX_HANDLE_BYTES {
        return Err(blocked("source generation-bearing file handle unavailable"));
    }
    let bytes: String = handle.bytes[..length]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("{:x}:{bytes}", handle.handle_type))
}

#[cfg(not(target_os = "linux"))]
fn directory_handle(_: &std::fs::File) -> Result<String, ProtocolError> {
    Err(blocked(
        "source generation-bearing file handle unavailable on this platform",
    ))
}

fn native_identity(info: &WorktreeInfo) -> Result<NativeIdentity, ProtocolError> {
    let repository_root = directory_identity(&info.repository_root)?;
    let common_path = info.repository_root.join(".git");
    let common = directory_identity(&common_path)?;
    let worktree_root = directory_identity(&info.worktree_root)?;
    let marker = info.worktree_root.join(".git");
    let git_path = if info.repository_root == info.worktree_root {
        common_path.clone()
    } else {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&marker)
            .map_err(|_| blocked("linked worktree Git identity cannot be verified"))?;
        if !file
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 4096)
        {
            return Err(blocked("linked worktree Git marker is invalid"));
        }
        let mut value = String::new();
        file.take(4097)
            .read_to_string(&mut value)
            .map_err(|_| blocked("linked worktree Git marker is invalid"))?;
        if value.len() > 4096 {
            return Err(blocked("linked worktree Git marker exceeds its bound"));
        }
        let relative = value
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or_else(|| blocked("linked worktree Git marker is invalid"))?;
        let git = info
            .worktree_root
            .join(relative)
            .canonicalize()
            .map_err(|_| blocked("linked worktree Git directory is unavailable"))?;
        if !git.starts_with(common_path.join("worktrees")) {
            return Err(blocked(
                "linked worktree does not use its registered Git common directory",
            ));
        }
        git
    };
    let git = directory_identity(&git_path)?;
    let git_relative = git_path
        .strip_prefix(&common_path)
        .map_err(|_| blocked("Git identity escaped its common directory"))?
        .to_string_lossy()
        .into_owned();
    Ok(NativeIdentity {
        repository_root,
        common,
        worktree_root,
        git,
        git_relative,
    })
}

pub(super) fn matches_pinned_checkout(
    info: &WorktreeInfo,
    repository: &str,
    common: &str,
    worktree: &str,
    git: &str,
) -> bool {
    native_identity(info).is_ok_and(|observed| {
        observed.repository_root == repository
            && observed.common == common
            && observed.worktree_root == worktree
            && observed.git == git
    })
}

/// A sealed terminal test plan keeps its original path across moves. Require an unambiguous
/// succession of committed revisions for this checkout, without opening any historical path.
pub(crate) fn terminal_origin_matches(
    connection: &Connection,
    worktree_id: &str,
    repository_id: &str,
    current: &str,
    origin: &str,
) -> Result<bool, DatabaseError> {
    Ok(connection.query_row(
        "WITH RECURSIVE chain(path, revision) AS (
                SELECT $4::text, 0::bigint FROM worktrees
                WHERE worktree_id=$1 AND repository_id=$2 AND worktree_path=$3
                UNION ALL
                SELECT a.new_path, m.checkout_revision FROM chain c
                JOIN registry_path_aliases a ON a.old_path=c.path
                    AND a.worktree_id=$1 AND a.repository_id=$2
                JOIN repository_relocations m ON m.relocation_id=a.relocation_id
                    AND m.worktree_id=a.worktree_id AND m.repository_id=a.repository_id
                    AND m.old_path=a.old_path AND m.new_path=a.new_path
                    AND m.state='committed' AND m.committed_at IS NOT NULL
                    AND m.checkout_revision>c.revision
                WHERE c.path<>$3
                    AND NOT EXISTS (SELECT 1 FROM worktrees w WHERE w.worktree_path=c.path)
                    AND NOT EXISTS (SELECT 1 FROM registry_path_aliases other
                        WHERE other.worktree_id=a.worktree_id AND other.new_path=a.new_path
                            AND other.old_path<>a.old_path)
             )
             SELECT EXISTS (SELECT 1 FROM chain WHERE path=$3)
                 AND ($3=$4 OR NOT EXISTS (SELECT 1 FROM registry_path_aliases WHERE old_path=$3))",
        (worktree_id, repository_id, current, origin),
        |row| row.get::<_, bool>(0),
    )?)
}

fn pending(connection: &Connection, repository_id: &str) -> Result<bool, DatabaseError> {
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_relocations WHERE repository_id=$1 AND state IN ('prepared','verified')) OR EXISTS(SELECT 1 FROM relocation_module_members g JOIN repository_relocations m USING(relocation_id) WHERE g.module_repository_id=$1 AND m.state IN('prepared','verified'))",[repository_id],|row|row.get(0))?)
}

/// Legacy plans fenced the whole repository. New linked plans reserve only the
/// checkout they move; moving the common Git directory still fences siblings.
fn pending_for(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
) -> Result<bool, DatabaseError> {
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_relocations WHERE repository_id=$1 AND state IN ('prepared','verified') AND (moves_repository_root OR worktree_id=$2 OR coalesce((native_json->>'fingerprint_version')::bigint,1)<3)) OR EXISTS(SELECT 1 FROM relocation_consumers c JOIN repository_relocations m USING(relocation_id) JOIN deployments d USING(deployment_id) WHERE d.repository_id=$1 AND d.worktree_id=$2 AND m.state IN('prepared','verified')) OR EXISTS(SELECT 1 FROM relocation_module_members g JOIN repository_relocations m USING(relocation_id) WHERE g.module_repository_id=$1 AND m.state IN('prepared','verified'))",(repository_id,worktree_id),|row|row.get(0))?)
}

fn validate_native_bindings(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    native: &NativeIdentity,
) -> Result<(bool, bool), DatabaseError> {
    let repository = connection.query_row("SELECT root_identity,common_identity FROM repository_native_identities WHERE repository_id=$1",[repository_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).optional()?;
    let repository_bound = repository.is_some();
    if let Some((root, common)) = repository {
        if root != native.repository_root || common != native.common {
            return Err(blocked("the registered Git repository was replaced; relocation cannot be inferred from a path").into());
        }
    } else {
        let elsewhere:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_native_identities WHERE root_identity=$1 OR common_identity=$2)",(&native.repository_root,&native.common),|row|row.get(0))?;
        if elsewhere {
            return Err(blocked("this Git repository already has a registered identity; complete its explicit relocation").into());
        }
    }
    let worktree = connection.query_row("SELECT root_identity,git_identity FROM worktree_native_identities WHERE worktree_id=$1",[worktree_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).optional()?;
    let worktree_bound = worktree.is_some();
    if let Some((root, git)) = worktree {
        if root != native.worktree_root || git != native.git {
            return Err(blocked(
                "the registered checkout was replaced; its old path cannot grant its identity",
            )
            .into());
        }
    } else {
        let elsewhere:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktree_native_identities WHERE root_identity=$1 OR git_identity=$2)",(&native.worktree_root,&native.git),|row|row.get(0))?;
        if elsewhere {
            return Err(blocked(
                "this checkout already has an identity; complete its explicit relocation",
            )
            .into());
        }
    }
    Ok((repository_bound, worktree_bound))
}

fn bind_native(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    native: &NativeIdentity,
    now: &str,
) -> Result<(), DatabaseError> {
    let (repository_bound, worktree_bound) =
        validate_native_bindings(connection, repository_id, worktree_id, native)?;
    if !repository_bound {
        connection.execute("INSERT INTO repository_native_identities(repository_id,root_identity,common_identity,bound_at) VALUES($1,$2,$3,$4)",(repository_id,&native.repository_root,&native.common,now))?;
    }
    if !worktree_bound {
        connection.execute("INSERT INTO worktree_native_identities(worktree_id,root_identity,git_identity,bound_at) VALUES($1,$2,$3,$4)",(worktree_id,&native.worktree_root,&native.git,now))?;
    }
    Ok(())
}

fn registration_for_info(
    connection: &Connection,
    info: &WorktreeInfo,
    native: &NativeIdentity,
    write: Option<(u32, &str)>,
) -> Result<RegisteredRepository, DatabaseError> {
    let root_path = path_text(&info.repository_root).map_err(DatabaseError::Domain)?;
    let worktree_path = path_text(&info.worktree_root).map_err(DatabaseError::Domain)?;
    let allocated_repository_id = ids::repository_id(&info.repository_root)
        .map_err(id_error)
        .map_err(DatabaseError::Domain)?;
    let allocated_worktree_id = ids::worktree_id(&info.worktree_root)
        .map_err(id_error)
        .map_err(DatabaseError::Domain)?;
    let display_name = info
        .repository_root
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_owned();
    let reserved:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_relocations WHERE state IN ('prepared','verified') AND (new_path=$1 OR new_path=$2 OR strpos($2,new_path||'/')=1))",(&root_path,&worktree_path),|row|row.get(0))?;
    if reserved {
        return Err(blocked("relocation destination is reserved; verify and commit its original identity before registration").into());
    }
    let aliases: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_path_aliases WHERE old_path=$1 OR old_path=$2)",
        (&root_path, &worktree_path),
        |row| row.get(0),
    )?;
    if aliases {
        return Err(
            blocked("a historical source path cannot register a replacement checkout").into(),
        );
    }
    let repository = connection
        .query_row(
            "SELECT repository_id,display_name,archived_at FROM repositories WHERE root_path=$1",
            [&root_path],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let (repository_id, display_name, registered) = if let Some((id, name, archived)) = repository {
        if archived.is_some() {
            return Err(ProtocolError::new(
                ErrorCode::RepositoryArchived,
                "repository is archived",
            )
            .into());
        }
        (id, name, false)
    } else {
        let collision:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM repositories WHERE repository_id=$1) OR EXISTS(SELECT 1 FROM repository_native_identities WHERE root_identity=$2 OR common_identity=$3)",(&allocated_repository_id,&native.repository_root,&native.common),|row|row.get(0))?;
        if collision {
            return Err(blocked(
                "registered repository identity requires an explicit relocation commit",
            )
            .into());
        }
        if let Some((uid, now)) = write {
            connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,$2,$3,$4,$5,$4)",(&allocated_repository_id,&root_path,&display_name,now,i64::from(uid)))?;
        }
        (allocated_repository_id, display_name, true)
    };
    let worktree = connection
        .query_row(
            "SELECT worktree_id,repository_id FROM worktrees WHERE worktree_path=$1",
            [&worktree_path],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let worktree_id = if let Some((id, owner)) = worktree {
        if owner != repository_id {
            return Err(
                blocked("checkout path belongs to a different registered repository").into(),
            );
        }
        id
    } else {
        let collision:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_id=$1) OR EXISTS(SELECT 1 FROM worktree_native_identities WHERE root_identity=$2 OR git_identity=$3)",(&allocated_worktree_id,&native.worktree_root,&native.git),|row|row.get(0))?;
        if collision {
            return Err(blocked(
                "registered checkout identity requires an explicit relocation commit",
            )
            .into());
        }
        if let Some((_, now)) = write {
            connection.execute("INSERT INTO worktrees(worktree_id,repository_id,worktree_path,registered_at,last_seen_at) VALUES($1,$2,$3,$4,$4)",(&allocated_worktree_id,&repository_id,&worktree_path,now))?;
        }
        allocated_worktree_id
    };
    if pending_for(connection, &repository_id, &worktree_id)? {
        return Err(blocked(
            "source relocation is prepared; finish or cancel it before starting execution",
        )
        .into());
    }
    if let Some((_, now)) = write {
        bind_native(connection, &repository_id, &worktree_id, native, now)?;
        mark_seen(connection, &repository_id, &worktree_id, now)?;
    } else {
        validate_native_bindings(connection, &repository_id, &worktree_id, native)?;
    }
    Ok(RegisteredRepository {
        repository_id,
        worktree_id,
        root_path,
        worktree_path,
        display_name,
        registered,
    })
}

fn mark_seen(
    connection: &Connection,
    repository_id: &str,
    worktree_id: &str,
    now: &str,
) -> Result<(), DatabaseError> {
    connection.execute(
        "UPDATE repositories SET last_seen_at=$1 WHERE repository_id=$2",
        (now, repository_id),
    )?;
    connection.execute(
        "UPDATE worktrees SET last_seen_at=$1 WHERE worktree_id=$2",
        (now, worktree_id),
    )?;
    Ok(())
}

/// Reuse fully bound identities under the same shared fence as final
/// admission. Only the timestamps can change here. A missing pin or a new
/// checkout must restart under the exclusive allocation fence.
fn refresh_bound_registration(
    connection: &Connection,
    info: &WorktreeInfo,
    native: &NativeIdentity,
    now: &str,
) -> Result<Option<RegisteredRepository>, DatabaseError> {
    connection.query_row(
        "SELECT pg_advisory_xact_lock_shared(29162844963183719)",
        [],
        |_| Ok(()),
    )?;
    let root = path_text(&info.repository_root).map_err(DatabaseError::Domain)?;
    let path = path_text(&info.worktree_root).map_err(DatabaseError::Domain)?;
    let bound = connection
        .query_row(
            "SELECT r.repository_id,w.worktree_id FROM repositories r
         JOIN worktrees w ON w.repository_id=r.repository_id
         JOIN repository_native_identities rn ON rn.repository_id=r.repository_id
         JOIN worktree_native_identities wn ON wn.worktree_id=w.worktree_id
         WHERE r.root_path=$1 AND w.worktree_path=$2
         FOR KEY SHARE OF r,w,rn,wn",
            (&root, &path),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((repository_id, worktree_id)) = bound else {
        return Ok(None);
    };
    // The full read-only registration path rejects aliases, reservations,
    // archived repositories, wrong owners and replaced native Git identities.
    let observed = registration_for_info(connection, info, native, None)?;
    if observed.registered
        || observed.repository_id != repository_id
        || observed.worktree_id != worktree_id
    {
        return Err(blocked("the bound checkout identity changed during registration").into());
    }
    mark_seen(connection, &repository_id, &worktree_id, now)?;
    Ok(Some(observed))
}

pub(super) fn register(
    registry: &Registry,
    path: &Path,
    uid: u32,
    gid: u32,
) -> Result<RegisteredRepository, ProtocolError> {
    validate_absolute_path(path)?;
    let info = resolve_worktree(path, Some((uid, gid)))?;
    let native = native_identity(&info)?;
    let now = timestamp()?;
    if let Some(existing) = registry
        .database
        .transaction(|connection| refresh_bound_registration(connection, &info, &native, &now))
        .map_err(|error| registration_error(registry, &info.worktree_root, error))?
    {
        return Ok(existing);
    }
    // Release the shared guard before taking the exclusive guard. Two
    // simultaneous first registrations must never deadlock on an upgrade.
    registry
        .database
        .transaction(|connection| {
            connection.query_row(
                "SELECT pg_advisory_xact_lock(29162844963183719)",
                [],
                |_| Ok(()),
            )?;
            registration_for_info(connection, &info, &native, Some((uid, &now)))
        })
        .map_err(|error| registration_error(registry, &info.worktree_root, error))
}

/// A denied source transaction cannot launch work. Preserve domain refusals
/// and classify PostgreSQL failures without exposing SQL, paths or values.
fn registration_error(registry: &Registry, path: &Path, error: DatabaseError) -> ProtocolError {
    use crate::database::Error;
    use devcoordinator2_api::recovery::{Action, Class, Guidance, RecoveryOption};
    let DatabaseError::Query(error) = error else {
        return db_error(error);
    };
    let code = match &error {
        Error::Postgres(error) => error.code().map(|state| state.code()),
        _ => None,
    };
    let busy = error.is_timeout()
        || matches!(code, Some("40P01" | "40001"))
        || matches!(error, Error::Pool(_));
    let full = code == Some("53100");
    let (kind, state, reason, action, operation, effect) = if busy {
        (
            ErrorCode::Busy,
            "repository_registration_busy",
            "The repository registration or relocation check could not acquire database capacity in time.",
            Action::Retry,
            None,
            "Retry the same request after the competing transaction finishes.",
        )
    } else if full {
        (
            ErrorCode::StorageUnavailable,
            "storage_exhausted",
            "Repository registration cannot write to the full database filesystem.",
            Action::Inspect,
            Some("storage.capacity"),
            "Inspect storage pressure and restore writable space before resubmitting.",
        )
    } else if error.is_constraint_violation() {
        (
            ErrorCode::ConfigurationConflict,
            "repository_registration_conflict",
            "The repository registration conflicts with an existing identity or database constraint.",
            Action::Inspect,
            Some("repository.status"),
            "Verify the current registered checkout and its relocation state before retrying.",
        )
    } else {
        return ProtocolError::new(
            ErrorCode::InternalError,
            "repository registration database check failed",
        )
        .with_detail(format!("SQLSTATE {}", code.unwrap_or("unavailable")));
    };
    let mut guidance = Guidance::transient(reason, state);
    if !busy {
        guidance.class = if full {
            Class::External
        } else {
            Class::Conflict
        };
    }
    guidance.retryable = busy;
    guidance.waitable = false;
    let registered = registry.registered_worktree(path).ok().flatten();
    guidance.repository_id = registered.as_ref().map(|r| r.repository_id.clone());
    guidance.options.push(RecoveryOption {
        id: state.into(),
        action,
        operation: operation.map(str::to_owned),
        effect: effect.into(),
        target: guidance.repository_id.clone(),
        cost: busy.then(|| "bounded backoff".into()),
        risk: None,
        prerequisites: vec![],
        independent_work_safe: true,
        user_action_required: false,
    });
    // This is a read of an existing binding, never authority to run code.
    // A caller resuming after lock contention can now require this exact
    // worktree. A first registration has no identity to pin yet.
    if busy && let Some(registered) = registered {
        guidance.options.push(RecoveryOption {
            id: "inspect-worktree".into(),
            action: Action::Inspect,
            operation: Some("repository.status".into()),
            effect: "Check the registered worktree identity before continuing.".into(),
            target: Some(registered.worktree_id),
            cost: None,
            risk: None,
            prerequisites: vec!["use the original worktree path".into()],
            independent_work_safe: true,
            user_action_required: false,
        });
    }
    ProtocolError::new(kind, reason).with_recovery(guidance)
}

fn current_registered_identity(
    connection: &Connection,
    info: &WorktreeInfo,
) -> Result<(String, String), DatabaseError> {
    let root = path_text(&info.repository_root).map_err(DatabaseError::Domain)?;
    let path = path_text(&info.worktree_root).map_err(DatabaseError::Domain)?;
    let (repository_id,worktree_id)=connection.query_row("SELECT r.repository_id,w.worktree_id FROM repositories r JOIN worktrees w USING(repository_id) WHERE r.root_path=$1 AND w.worktree_path=$2",(&root,&path),|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).optional()?.ok_or_else(||DatabaseError::Domain(repository_not_found("no current registered checkout matches this physical source")))?;
    if pending_for(connection, &repository_id, &worktree_id)? {
        return Err(blocked(
            "source relocation is prepared; finish or cancel it before starting execution",
        )
        .into());
    }
    Ok((repository_id, worktree_id))
}

impl Registry {
    /// A stopped deployment may consume a moved checkout indirectly through a
    /// retained generation, origin or binding while its own worktree is elsewhere.
    /// Fence the exact retained consumer ID as well as direct source membership.
    pub(crate) fn ensure_deployment_execution_available(
        &self,
        repository_id: &str,
        worktree_id: &str,
        deployment_id: &str,
    ) -> Result<(), ProtocolError> {
        self.database.read(|connection| {
            let pending:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM repository_relocations WHERE state IN ('prepared','verified') AND ((repository_id=$1 AND (moves_repository_root OR worktree_id=$2 OR coalesce((native_json->>'fingerprint_version')::bigint,1)<3)) OR coalesce(native_json->'consumers','[]'::jsonb) @> jsonb_build_array(jsonb_build_object('deployment_id',$3::text)))) OR EXISTS(SELECT 1 FROM relocation_module_members g JOIN repository_relocations m USING(relocation_id) WHERE g.module_repository_id=$1 AND m.state IN('prepared','verified'))",(repository_id,worktree_id,deployment_id),|row| row.get(0))?;
            if pending {return Err(blocked("source relocation is pending for this deployment; stop remains available and execution must wait").into());}
            Ok(())
        }).map_err(db_error)
    }

    pub(crate) fn ensure_checkout_execution_available(
        &self,
        repository_id: &str,
        worktree_id: &str,
    ) -> Result<(), ProtocolError> {
        self.database
            .read(|connection| {
                if pending_for(connection, repository_id, worktree_id)? {
                    return Err(blocked("source relocation is pending; stop remains available and execution must wait").into());
                }
                Ok(())
            })
            .map_err(db_error)
    }

    /// A test-only retained reference fences tests on its exact input roots,
    /// while an unrelated running application keeps its ordinary lifecycle.
    pub(crate) fn ensure_test_input_execution_available(
        &self,
        path: &Path,
    ) -> Result<(), ProtocolError> {
        let (device, inode) = crate::storage::fs::identity(path)?;
        let resource = format!("fs:{device}:{inode}");
        let path = path_text(path)?;
        self.database.transaction(|connection| {
            // Share the final relocation admission lock. The test lifecycle
            // publishes its running summary before its final check, so either
            // relocation sees that reader or the reader sees the pending move.
            connection.query_row("SELECT pg_advisory_xact_lock_shared(29162844963183719)", [], |_| Ok(()))?;
            // The checkout-removal worker commits its exact inode lock before its
            // fresh running-summary read. Test admission publishes that summary
            // before this final query, so either side observes the other.
            let (pending,removing)=connection.query_row("SELECT
                EXISTS(SELECT 1 FROM repository_relocations r CROSS JOIN LATERAL
                  jsonb_array_elements(coalesce(r.native_json->'test_input_references','[]'::jsonb)) reference
                  WHERE r.state IN ('prepared','verified') AND reference->'roots' @> jsonb_build_array($1::text)),
                EXISTS(SELECT 1 FROM storage_resource_locks l JOIN storage_jobs j USING(job_id)
                  WHERE l.resource_key=$2 AND l.exclusive=1 AND j.kind='cleanup' AND j.state='running'
                    AND j.request_json ? 'project_id')",
                crate::database::params![path,resource], |row|Ok((row.get::<_,bool>(0)?,row.get::<_,bool>(1)?)))?;
            if removing {return Err(blocked("the selected checkout is being removed").into());}
            if pending { return Err(blocked("a retained test input is being relocated; finish or cancel that move before starting tests").into()); }
            Ok(())
        }).map_err(|error| registration_error(self, Path::new(&path), error))
    }

    /// Preview desired-source IDs without registering a new checkout. Execution
    /// still registers it, and recorded generation origins remain strict.
    pub(crate) fn preview_source_identity(
        &self,
        info: &WorktreeInfo,
    ) -> Result<(String, String), ProtocolError> {
        let native = native_identity(info)?;
        self.database
            .read(|connection| {
                let candidate = registration_for_info(connection, info, &native, None)?;
                Ok((candidate.repository_id, candidate.worktree_id))
            })
            .map_err(db_error)
    }

    /// Resolve immutable generation provenance through an explicit committed
    /// alias. This returns a locator only; the caller still verifies native Git.
    pub(crate) fn current_origin_path(
        &self,
        repository_id: &str,
        worktree_id: &str,
        recorded: &Path,
    ) -> Result<PathBuf, ProtocolError> {
        let repository_id = repository_id.to_owned();
        let worktree_id = worktree_id.to_owned();
        let recorded = path_text(recorded)?;
        self.database.read(move|connection|{
            let current:Option<String>=connection.query_row("SELECT worktree_path FROM worktrees WHERE repository_id=$1 AND worktree_id=$2",(&repository_id,&worktree_id),|row|row.get(0)).optional()?;
            let current=current.ok_or_else(||DatabaseError::Domain(repository_not_found("recorded source identity is no longer registered")))?;
            if recorded!=current {
                let alias:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM registry_path_aliases WHERE repository_id=$1 AND worktree_id=$2 AND old_path=$3)",(&repository_id,&worktree_id,&recorded),|row|row.get(0))?;
                if !alias {return Err(blocked("recorded source path has no committed relocation binding").into());}
            }
            Ok(PathBuf::from(current))
        }).map_err(db_error)
    }

    /// Verify a registered source without recording an initial native pin.
    /// Existing pins, relocation admission and physical Git membership still
    /// apply; an observation never waits for the action/write connection lane.
    pub(crate) fn observed_identity_for_info(
        &self,
        info: &WorktreeInfo,
    ) -> Result<(String, String), ProtocolError> {
        let native = native_identity(info)?;
        self.database
            .read(|connection| {
                let (repository_id, worktree_id) = current_registered_identity(connection, info)?;
                validate_native_bindings(connection, &repository_id, &worktree_id, &native)?;
                Ok((repository_id, worktree_id))
            })
            .map_err(db_error)
    }

    /// Pin a verified registered source before an action uses it. New source
    /// allocation belongs to explicit registration, never to this lookup.
    pub(crate) fn identity_for_info(
        &self,
        info: &WorktreeInfo,
    ) -> Result<(String, String), ProtocolError> {
        let native = native_identity(info)?;
        let now = timestamp()?;
        self.database
            .transaction(move |connection| {
                let (repository_id, worktree_id) = current_registered_identity(connection, info)?;
                bind_native(connection, &repository_id, &worktree_id, &native, &now)?;
                Ok((repository_id, worktree_id))
            })
            .map_err(|error| registration_error(self, &info.worktree_root, error))
    }

    /// Historical paths support metadata links only. Existing replacement paths
    /// are rejected and this method is never an execution-source resolver.
    pub(crate) fn historical_path(
        &self,
        path: &Path,
    ) -> Result<Option<RegisteredRepository>, ProtocolError> {
        if std::fs::symlink_metadata(path).is_ok() {
            return Ok(None);
        }
        let path = path_text(path)?;
        self.database.read(move|connection|{
            connection.query_row("SELECT r.repository_id,r.root_path,r.display_name,w.worktree_id,w.worktree_path FROM registry_path_aliases a JOIN worktrees w USING(worktree_id) JOIN repositories r ON r.repository_id=w.repository_id WHERE a.old_path=$1",[path],|row|Ok(RegisteredRepository{repository_id:row.get(0)?,root_path:row.get(1)?,display_name:row.get(2)?,worktree_id:row.get(3)?,worktree_path:row.get(4)?,registered:false})).optional().map_err(DatabaseError::from)
        }).map_err(db_error)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct DeploymentInputContext {
    deployments: PathBuf,
    secrets: PathBuf,
    #[serde(default)]
    unit_prefix: Option<String>,
}

impl DeploymentInputContext {
    pub(crate) fn from_config(config: &crate::config::Config) -> Self {
        Self {
            deployments: config.deployments_dir(),
            secrets: config.secrets_dir(),
            unit_prefix: Some(config.deploy_unit_prefix()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct PreparedNative {
    identity: NativeIdentity,
    repository_root: PathBuf,
    owner_uid: u32,
    owner_gid: u32,
    moves_repository_root: bool,
    linked: Vec<(String, PathBuf, NativeIdentity)>,
    #[serde(default)]
    installer_snapshots: Vec<(PathBuf, NativeIdentity)>,
    #[serde(default)]
    copied: bool,
    #[serde(default)]
    bind: Option<mounted::Binding>,
    #[serde(default)]
    copy_proof: Option<copy_transfer::Proof>,
    #[serde(default = "legacy_fingerprint_version")]
    fingerprint_version: u32,
    #[serde(default)]
    target: Option<VerifiedTarget>,
    #[serde(default)]
    consumers: Vec<RelocationConsumer>,
    #[serde(default)]
    allow_compose_rebind: bool,
    #[serde(default)]
    compose_rebind_journals: Vec<serde_json::Value>,
    #[serde(default)]
    allow_unapplied_draft: bool,
    #[serde(default)]
    deployment_inputs: Option<DeploymentInputContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    module_group: Option<cohort::Plan>,
    #[serde(default)]
    scoped_configuration_inputs: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pin_test_aliases: bool,
    #[serde(default)]
    test_input_references: Vec<consumers::TestReference>,
    #[serde(default)]
    retained_history: Vec<retained_history::History>,
    #[serde(default)]
    allow_unbound_failed_process: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention_receipt: Option<crate::storage::evidence::expired_run::Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_origin: Option<terminal_lineage::Origin>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    preserve_idle_test_fifos: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linked_private_submodule: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    preserve_external_environment_reads: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    preserve_stopped_source_environment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd_reader: Option<cwd_reader::Readers>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_git_fixtures: Option<api::TerminalGitFixtures>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retained_git_input_manifest: Option<(PathBuf, api::RetainedGitInputManifest)>,
    #[serde(default)]
    preserve_inactive_finite_compose: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    data_read_alias: bool,
}

impl PreparedNative {
    fn fingerprint(
        &self,
        source: &Path,
        repository_root: &Path,
        identity: &NativeIdentity,
    ) -> Result<String, ProtocolError> {
        if (self.fingerprint_version == project_data::VERSION) != identity.git.is_empty()
            || (self.data_read_alias && self.fingerprint_version != project_data::VERSION)
        {
            return Err(blocked(
                "stored project data relocation identity is inconsistent",
            ));
        }
        if self.fingerprint_version == project_data::VERSION {
            let (digest, lookup) = project_data::fingerprint(source)?;
            if self.copied
                || self.bind.is_some()
                || self.moves_repository_root
                || self.cwd_reader.is_some()
                || lookup != self.data_read_alias
            {
                return Err(blocked(
                    "retained project directory or its path dependencies changed",
                ));
            }
            return Ok(digest);
        }
        if (self.fingerprint_version == 10) != self.terminal_git_fixtures.is_some() {
            return Err(blocked("stored terminal Git fixture scope changed"));
        }
        if let Some(fixtures) = &self.terminal_git_fixtures {
            if self.moves_repository_root
                || self.copied
                || self.bind.is_some()
                || self.module_group.is_some()
                || self.retention_receipt.is_some()
                || self.linked_private_submodule.is_some()
            {
                return Err(blocked(
                    "terminal Git fixtures need an isolated linked rename",
                ));
            }
            return fingerprint_v3::fingerprint_fixtures(
                source,
                repository_root,
                identity,
                (self.owner_uid, self.owner_gid),
                fixtures,
            );
        }
        if (self.fingerprint_version == 11) != self.retained_git_input_manifest.is_some() {
            return Err(blocked("stored retained manifest scope changed"));
        }
        if let Some((original, manifest)) = &self.retained_git_input_manifest {
            if self.terminal_git_fixtures.is_some()
                || self.retention_receipt.is_some()
                || self.moves_repository_root
                || self.copied
                || self.bind.is_some()
                || self.module_group.is_some()
                || self.linked_private_submodule.is_some()
                || self.fingerprint_version != 11
            {
                return Err(blocked("stored terminal input manifest scope changed"));
            }
            return fingerprint_v3::fingerprint_manifest(
                source,
                repository_root,
                identity,
                (self.owner_uid, self.owner_gid),
                original,
                manifest,
            );
        }
        if let Some(module) = &self.linked_private_submodule {
            if self.moves_repository_root
                || self.copied
                || self.bind.is_some()
                || self.module_group.is_some()
                || !matches!(self.fingerprint_version, 6 | 9)
            {
                return Err(blocked("stored linked module scope changed"));
            }
            return fingerprint_v3::fingerprint_private_module(
                source,
                repository_root,
                identity,
                (self.owner_uid, self.owner_gid),
                self.fingerprint_version,
                module,
                self.terminal_origin.as_ref(),
            );
        }
        if (self.fingerprint_version == 7) != self.module_group.is_some() {
            return Err(blocked("stored module cohort profile is inconsistent"));
        }
        #[cfg(target_os = "linux")]
        if self.fingerprint_version == 6 {
            return fingerprint_v3::fingerprint_terminal(
                source,
                repository_root,
                identity,
                (self.owner_uid, self.owner_gid),
                self.terminal_origin.as_ref(),
            );
        }
        if let Some(group) = &self.module_group {
            if self.fingerprint_version != 7
                || self.copied
                || self.bind.is_some()
                || !self.moves_repository_root
                || self.retention_receipt.is_some()
                || !self.retained_history.is_empty()
            {
                return Err(blocked("stored module cohort profile is inconsistent"));
            }
            fingerprint_v3::fingerprint_cohort(source, group, (self.owner_uid, self.owner_gid))
        } else {
            relocation_fingerprint(
                source,
                repository_root,
                identity,
                self.fingerprint_version,
                (self.owner_uid, self.owner_gid),
            )
        }
    }

    fn requires_original_read_alias(&self) -> bool {
        self.data_read_alias
            || self.preserve_external_environment_reads
            || self.preserve_stopped_source_environment
            || self.preserve_inactive_finite_compose
            || self.cwd_reader.is_some()
    }

    fn verify_previous_read_alias(&self, old: &Path, new: &Path) -> Result<String, ProtocolError> {
        if let Some(reader) = &self.cwd_reader {
            reader.check(old, new, true)?;
        }
        let alias = std::fs::symlink_metadata(old)
            .map_err(|_| blocked("the exact previous source read locator is missing"))?;
        if !alias.is_symlink()
            || alias.uid() != self.owner_uid
            || std::fs::read_link(old).ok().as_deref() != Some(new)
            || new.canonicalize().ok().as_deref() != Some(new)
            || self.copied
            || self.bind.is_some()
            || (!self.moves_repository_root && !self.data_read_alias && self.cwd_reader.is_none())
            || (!self.data_read_alias
                && self.cwd_reader.is_none()
                && !self.consumers.iter().any(|c| {
                    (self.preserve_external_environment_reads && c.snapshot_version == 4)
                        || (self.preserve_stopped_source_environment && c.snapshot_version == 6)
                        || (self.preserve_inactive_finite_compose && c.snapshot_version == 5)
                }))
        {
            return Err(blocked(
                "the old source read locator must be the same owner's direct symlink to the exact new repository",
            ));
        }
        Ok(format!("fs:{}:{}", alias.dev(), alias.ino()))
    }

    fn draft_policy<'a>(&'a self, destination: &'a Path) -> consumers::DraftPolicy<'a> {
        consumers::DraftPolicy {
            enabled: self.allow_unapplied_draft,
            destination: Some(destination),
            inputs: self.deployment_inputs.as_ref(),
            scoped_configuration: self.scoped_configuration_inputs,
            pin_test_aliases: self.pin_test_aliases,
            test_references: None,
            expected_test_references: self
                .scoped_configuration_inputs
                .then_some(&self.test_input_references),
            allow_unbound_failed_process: self.allow_unbound_failed_process,
            preserve_external_environment_reads: self.preserve_external_environment_reads,
            preserve_stopped_source_environment: self.preserve_stopped_source_environment,
            preserve_inactive_finite_compose: self.preserve_inactive_finite_compose,
        }
    }

    fn method(&self) -> &'static str {
        if self.bind.is_some() {
            "retarget_bind_mount"
        } else if self.copied {
            "verified_copy"
        } else {
            "rename"
        }
    }
}

fn legacy_fingerprint_version() -> u32 {
    1
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct VerifiedTarget {
    identity: NativeIdentity,
    linked: Vec<(String, PathBuf, NativeIdentity)>,
}

pub(crate) mod consumers;
mod copy_transfer;
#[cfg(target_os = "linux")]
pub(crate) use copy_transfer::tree::attributes as copy_attributes;
#[cfg(test)]
mod deployment_fence_tests;
use consumers::RelocationConsumer;
pub(crate) mod compose_rebind;

#[derive(Clone)]
struct StoredRelocation {
    receipt: api::Receipt,
    native: PreparedNative,
}

fn require_local(caller: &Caller) -> Result<(), ProtocolError> {
    if !caller.is_local() || caller.via_edge {
        return Err(ProtocolError::new(
            ErrorCode::PermissionDenied,
            "checkout relocation requires a trusted local caller",
        ));
    }
    Ok(())
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn load_relocation(connection: &Connection, id: &str) -> Result<StoredRelocation, DatabaseError> {
    let (mut receipt,native):(api::Receipt,String)=connection.query_row("SELECT relocation_id,project_id,repository_id,worktree_id,old_path,new_path,fingerprint,state,checkout_revision,prepared_at,verified_at,committed_at,native_json FROM repository_relocations WHERE relocation_id=$1",[id],|row|Ok((api::Receipt{relocation_id:row.get(0)?,project_id:row.get(1)?,repository_id:row.get(2)?,worktree_id:row.get(3)?,old_path:row.get(4)?,new_path:row.get(5)?,fingerprint:row.get(6)?,method:String::new(),retained_data_requires_old_path:None,pending_deployments:Vec::new(),module_members:Vec::new(),module_history:Vec::new(),state:row.get(7)?,checkout_revision:row.get(8)?,prepared_at:row.get(9)?,verified_at:row.get(10)?,committed_at:row.get(11)?},row.get(12)?))).optional()?.ok_or_else(||DatabaseError::Domain(repository_not_found("relocation plan does not exist")))?;
    let native: PreparedNative = serde_json::from_str(&native)
        .map_err(|_| DatabaseError::Domain(blocked("stored relocation identity is invalid")))?;
    receipt.method = native.method().into();
    receipt.retained_data_requires_old_path =
        (native.fingerprint_version == project_data::VERSION).then_some(native.data_read_alias);
    if let Some(group) = &native.module_group {
        (receipt.module_members, receipt.module_history) =
            group.receipt_members().map_err(DatabaseError::Domain)?;
    }
    let mut query=connection.prepare("SELECT deployment_id FROM relocation_consumers WHERE relocation_id=$1 AND state<>'rebound' ORDER BY deployment_id")?;
    receipt.pending_deployments = query
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if matches!(receipt.state.as_str(), "prepared" | "verified") {
        receipt.pending_deployments.extend(
            native
                .consumers
                .iter()
                .map(|consumer| consumer.deployment_id.clone()),
        );
        receipt.pending_deployments.sort();
        receipt.pending_deployments.dedup();
    }
    Ok(StoredRelocation { receipt, native })
}

fn existing_request(
    connection: &Connection,
    request: &api::Prepare,
) -> Result<Option<api::Receipt>, DatabaseError> {
    let found:Option<(String,String)>=connection.query_row("SELECT relocation_id,request_json FROM repository_relocations WHERE project_id=$1 AND idempotency_key=$2",(&request.project_id,&request.idempotency_key),|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
    let Some((id, stored)) = found else {
        return Ok(None);
    };
    let stored: api::Prepare = serde_json::from_str(&stored)
        .map_err(|_| DatabaseError::Domain(blocked("stored relocation request is invalid")))?;
    if stored != *request {
        return Err(
            blocked("relocation idempotency key already names a different exact move").into(),
        );
    }
    let existing = load_relocation(connection, &id)?;
    if matches!(existing.receipt.state.as_str(), "prepared" | "verified") {
        retained_authority(connection, &existing.receipt, &existing.native)?;
        if let Some(proof) = &existing.native.retention_receipt {
            let old = Path::new(&existing.receipt.old_path);
            let source = if crate::storage::fs::absent(old).map_err(DatabaseError::Domain)? {
                Path::new(&existing.receipt.new_path)
            } else {
                old
            };
            terminal_ipc::assert_retained_run_absent(source, &proof.run_id)
                .map_err(DatabaseError::Domain)?;
        }
    }
    Ok(Some(existing.receipt))
}

fn retained_authority(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
) -> Result<(), DatabaseError> {
    terminal_lineage::verify(connection, receipt, native)?;
    if (native.fingerprint_version == 8) != native.retention_receipt.is_some() {
        return Err(blocked("stored retained terminal run profile is inconsistent").into());
    }
    if let Some(proof) = &native.retention_receipt {
        if native.copied
            || native.bind.is_some()
            || proof.repository_id != receipt.repository_id
            || proof.worktree_id != receipt.worktree_id
            || proof.original_root != Path::new(&receipt.old_path)
        {
            return Err(
                blocked("retained terminal run identity differs from the relocation").into(),
            );
        }
        crate::storage::evidence::expired_run::unchanged(connection, proof)?;
    }
    Ok(())
}

// A terminal evidence receipt is settled. A previously removed artifact can
// also return under the same catalog ID at a newer revision. Check the worker's
// exact terminal job and item records before excluding that historical intent.
// Locks and live leases remain independent interests in both callers.
macro_rules! relocation_storage_query {
    ($rest:literal) => {
        concat!(
            "WITH unsettled_intents AS MATERIALIZED (
                SELECT i.artifact_id,i.job_id FROM storage_item_intents i
                WHERE NOT EXISTS (
                    SELECT 1 FROM storage_jobs j
                    JOIN storage_item_receipts r ON r.job_id=j.job_id
                    JOIN storage_artifacts a ON a.artifact_id=r.artifact_id
                    WHERE j.job_id=i.job_id AND r.artifact_id=i.artifact_id
                      AND j.kind='cleanup'
                      AND (a.kind='evidence' OR (
                          a.revision>i.revision
                          AND r.receipt_json->>'status'='removed'
                          AND j.job_json->>'job_id'=j.job_id
                          AND j.job_json->>'kind'=j.kind
                          AND j.job_json->>'state'=j.state
                          AND jsonb_typeof(j.job_json->'completed_at_ms')='number'
                          AND jsonb_typeof(r.receipt_json->'removed_at_ms')='number'
                          AND r.receipt_json->'removed_at_ms'<=j.job_json->'completed_at_ms'
                          AND r.step>=0
                          AND j.job_json #> ARRAY['receipts',r.step::text]=r.receipt_json
                      ))
                      AND j.state IN ('completed','partial','failed','cancelled')
                      AND r.receipt_json->>'artifact_id'=i.artifact_id
                )
            ) ",
            $rest
        )
    };
}

fn inactive(connection: &Connection, repository_id: &str) -> Result<(), DatabaseError> {
    consumers::collect(connection, repository_id)?;
    let project_job:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_jobs j JOIN project_repository_memberships m USING(project_id) WHERE m.physical_repository_id=$1 AND j.state IN ('queued','running'))",[repository_id],|row|row.get(0))?;
    if project_job {
        return Err(
            blocked("a project refresh is still queued or running for this repository").into(),
        );
    }
    // Storage admission owns the detailed resource graph. Refuse overlapping
    // owners/ancestors, leases, intents and native bind mounts conservatively.
    let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    let storage:bool=connection.query_row(relocation_storage_query!("SELECT EXISTS(SELECT 1 FROM storage_artifacts a WHERE a.repository_id=$1 AND a.removed_at_ms IS NULL AND (EXISTS(SELECT 1 FROM storage_resource_locks l WHERE l.resource_key=a.projection_resource_key OR a.projection_ancestors ? l.resource_key) OR EXISTS(SELECT 1 FROM unsettled_intents i WHERE i.artifact_id=a.artifact_id) OR EXISTS(SELECT 1 FROM dc2_storage_lease_artifacts x WHERE x.artifact_id=a.artifact_id AND x.expires_at_ms>$2)))"),(repository_id,now as i64),|row|row.get(0))?;
    if storage {
        return Err(blocked(
            "storage cleanup or an active resource lease still uses this repository",
        )
        .into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
// The host catalog can be large while only a few resources have active use.
// Materialize actual interest before expanding private paths and aliases. The
// correlated OFFSET 0 keeps primary-key/resource lookups driven by those IDs
// (and zero locks from scanning artifacts), rather than a full-catalog join.
// Shared claims stamp selected descendants; they do not exclusively own every
// sibling below that ancestor. Match storage::locks::ensure_tree_editable:
// any exact claim protects a moved root, only exclusive claims cover ancestors.
const STORAGE_INTEREST_QUERY: &str = relocation_storage_query!(
    r#"
, scopes AS MATERIALIZED (
    SELECT * FROM jsonb_to_recordset($3::jsonb)
      scope(path text,include_ancestors boolean,resource_key text,ancestor_keys jsonb)
), native_locks AS MATERIALIZED (
    SELECT l.resource_key,l.job_id,l.exclusive
    FROM storage_resource_locks l
    WHERE EXISTS(SELECT 1 FROM scopes s WHERE l.resource_key=s.resource_key
        OR (l.exclusive=1 AND s.ancestor_keys ? l.resource_key))
    LIMIT 1
), active_ids AS MATERIALIZED (
    SELECT artifact_id FROM unsettled_intents
    UNION
    SELECT artifact_id FROM dc2_storage_lease_artifacts WHERE expires_at_ms > $4
    UNION
    SELECT a.artifact_id
    FROM storage_resource_locks l
    CROSS JOIN LATERAL (
        SELECT x.artifact_id
        FROM storage_artifacts x
        WHERE x.removed_at_ms IS NULL
          AND (x.projection_resource_key = l.resource_key
               OR (l.exclusive=1 AND x.projection_ancestors ? l.resource_key))
        OFFSET 0
    ) a
), active_records AS MATERIALIZED (
    SELECT a.*,
      EXISTS(SELECT 1 FROM unsettled_intents i WHERE i.artifact_id=a.artifact_id) has_intent,
      EXISTS(SELECT 1 FROM dc2_storage_lease_artifacts x
             WHERE x.artifact_id=a.artifact_id AND x.expires_at_ms>$4) has_lease,
      EXISTS(SELECT 1 FROM storage_resource_locks l WHERE l.exclusive=1
             AND (l.resource_key=a.projection_resource_key
                  OR a.projection_ancestors ? l.resource_key)) has_exclusive_lock
    FROM active_ids i
    CROSS JOIN LATERAL (
        SELECT x.* FROM storage_artifacts x
        WHERE x.artifact_id = i.artifact_id AND x.removed_at_ms IS NULL
        OFFSET 0
    ) a
), affected AS MATERIALIZED (
    SELECT a.artifact_id,a.projection_resource_key,a.projection_ancestors,
           a.has_intent,a.has_lease,a.has_exclusive_lock
    FROM active_records a
    WHERE ($1 AND a.repository_id=$2
               AND (a.has_intent OR a.has_lease OR a.has_exclusive_lock))
       OR EXISTS(SELECT 1 FROM scopes scope
         CROSS JOIN LATERAL (
           SELECT location FROM (VALUES(a.record_json#>>'{locator,path}'),
             (a.record_json#>>'{locator,source}'),(a.record_json#>>'{locator,target}'),
             (a.record_json#>>'{locator,worktree}')) locations(location)
           UNION ALL SELECT value FROM jsonb_array_elements_text(
             coalesce(a.record_json->'private_aliases','[]'::jsonb))
         ) locations
         WHERE location=scope.path OR strpos(location,scope.path||'/')=1
            OR (((scope.include_ancestors AND a.has_lease)
                  OR a.has_intent OR a.has_exclusive_lock)
                 AND strpos(scope.path,location||'/')=1))
    LIMIT 1
), observation AS MATERIALIZED (
    SELECT (SELECT a.artifact_id FROM storage_artifacts a
             WHERE a.removed_at_ms IS NULL
               AND a.projection_resource_key=l.resource_key LIMIT 1) artifact_id,
           l.job_id,CASE WHEN l.exclusive=1 THEN 'exclusive_lock' ELSE 'shared_lock' END interest
    FROM native_locks l
    UNION ALL
    SELECT a.artifact_id,
      CASE WHEN a.has_intent THEN (SELECT i.job_id FROM unsettled_intents i
                                   WHERE i.artifact_id=a.artifact_id LIMIT 1)
           WHEN a.has_exclusive_lock THEN (SELECT l.job_id FROM storage_resource_locks l
             WHERE l.exclusive=1 AND (l.resource_key=a.projection_resource_key
                  OR a.projection_ancestors ? l.resource_key) LIMIT 1)
           WHEN NOT a.has_lease THEN (SELECT l.job_id FROM storage_resource_locks l
             WHERE l.resource_key=a.projection_resource_key LIMIT 1) END job_id,
      CASE WHEN a.has_intent THEN 'cleanup_intent'
           WHEN a.has_exclusive_lock THEN 'exclusive_lock'
           WHEN a.has_lease THEN 'active_lease' ELSE 'shared_lock' END interest
    FROM affected a
)
SELECT EXISTS(SELECT 1 FROM observation),
       (SELECT jsonb_build_object('artifact_id',artifact_id,'job_id',job_id,
                                  'interest',interest)::text FROM observation LIMIT 1)
"#
);

fn storage_scopes(
    paths: &[PathBuf],
    moves_repository_root: bool,
    alias: Option<(&Path, String)>,
) -> Result<Vec<serde_json::Value>, DatabaseError> {
    fn key(
        observed: &mut std::collections::BTreeMap<PathBuf, Option<String>>,
        path: &Path,
    ) -> Result<Option<String>, DatabaseError> {
        if let Some(value) = observed.get(path) {
            return Ok(value.clone());
        }
        if path != Path::new("/")
            && crate::storage::fs::absent(path).map_err(DatabaseError::Domain)?
        {
            observed.insert(path.to_owned(), None);
            return Ok(None);
        }
        let (device, inode) = crate::storage::fs::identity(path).map_err(DatabaseError::Domain)?;
        let value = Some(format!("fs:{device}:{inode}"));
        observed.insert(path.to_owned(), value.clone());
        Ok(value)
    }
    // Directory lineage only, never a tree scan. Large registered sibling sets
    // share these parents; inspect each unique path once inside this guard.
    let mut observed = std::collections::BTreeMap::new();
    // Both endpoints and both ancestor lineages are still checked. The old
    // locator now names a pinned symlink inode and the new path names the original directory.
    if let Some((path, key)) = alias {
        observed.insert(path.to_owned(), Some(key));
    }
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let resource = key(&mut observed, path)?;
            let ancestors = path
                .ancestors()
                .skip(1)
                .map(|path| key(&mut observed, path))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            Ok(
                serde_json::json!({"path":path,"include_ancestors":moves_repository_root || index<2,
                              "resource_key":resource,"ancestor_keys":ancestors}),
            )
        })
        .collect()
}

fn storage_interest_refusal(observation: Option<&str>) -> ProtocolError {
    // Only bounded opaque IDs and a closed interest enum cross this boundary.
    // Never forward record JSON, locator paths, aliases, jobs or private input.
    let value = observation
        .filter(|text| text.len() <= 4096)
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    let id = |field: &str| {
        value
            .as_ref()
            .and_then(|v| v.get(field))
            .and_then(|v| v.as_str())
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
            })
    };
    let interest = value
        .as_ref()
        .and_then(|v| v.get("interest"))
        .and_then(|v| v.as_str())
        .filter(|kind| {
            matches!(
                *kind,
                "exclusive_lock" | "shared_lock" | "cleanup_intent" | "active_lease"
            )
        })
        .unwrap_or("unavailable");
    blocked("storage cleanup or an active resource lease still uses this checkout")
        .with_detail(serde_json::json!({"artifact_id":id("artifact_id"),"job_id":id("job_id"),"interest":interest}).to_string())
}

fn inactive_resources(
    connection: &Connection,
    repository_id: &str,
    moves_repository_root: bool,
    paths: &[PathBuf],
) -> Result<(), DatabaseError> {
    inactive_resources_with_read_alias(
        connection,
        repository_id,
        moves_repository_root,
        paths,
        None,
    )
}

fn inactive_resources_with_read_alias(
    connection: &Connection,
    repository_id: &str,
    moves_repository_root: bool,
    paths: &[PathBuf],
    alias: Option<(&Path, String)>,
) -> Result<(), DatabaseError> {
    let project_job:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM project_jobs j JOIN project_repository_memberships m USING(project_id) WHERE m.physical_repository_id=$1 AND j.state IN ('queued','running'))",[repository_id],|row|row.get(0))?;
    if project_job {
        return Err(
            blocked("a project refresh is still queued or running for this repository").into(),
        );
    }
    // A source-use lease on another checkout does not own this checkout's
    // private Git directory. Exact metadata leases and broad mutation locks do.
    let scoped_paths = storage_scopes(paths, moves_repository_root, alias)?;
    let paths = serde_json::to_string(&scoped_paths)
        .map_err(|_| DatabaseError::Domain(blocked("relocation paths cannot be retained")))?;
    let now = (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    let (storage, observation): (bool, Option<String>) = connection.query_row(
        STORAGE_INTEREST_QUERY,
        (moves_repository_root, repository_id, paths, now),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if storage {
        return Err(storage_interest_refusal(observation.as_deref()).into());
    }
    Ok(())
}

// A parent-only receipt cannot rewrite another checkout's recorded identity.
// Keep such nested interests intact until they have an explicit shared move.
fn nested_registration_interest(
    connection: &Connection,
    worktree_id: &str,
    old: &Path,
    new: &Path,
    module_group: Option<&cohort::Plan>,
) -> Result<(), DatabaseError> {
    if let Some(group) = module_group {
        let (repositories, worktrees) = group.permitted_nested_ids(connection)?;
        let repositories = serde_json::to_string(&repositories).map_err(|_| {
            DatabaseError::Domain(blocked("module native scope cannot be retained"))
        })?;
        let worktrees = serde_json::to_string(&worktrees).map_err(|_| {
            DatabaseError::Domain(blocked("module native scope cannot be retained"))
        })?;
        let nested:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees w JOIN repositories r USING(repository_id) WHERE w.worktree_id<>$1 AND r.archived_at IS NULL AND w.repository_id<>(SELECT repository_id FROM worktrees WHERE worktree_id=$1) AND (strpos(w.worktree_path,$2||'/')=1 OR strpos(w.worktree_path,$3||'/')=1) AND w.worktree_id NOT IN(SELECT jsonb_array_elements_text($4::jsonb)) UNION ALL SELECT 1 FROM repositories WHERE archived_at IS NULL AND (strpos(root_path,$2||'/')=1 OR strpos(root_path,$3||'/')=1) AND repository_id NOT IN(SELECT jsonb_array_elements_text($5::jsonb)))",(worktree_id,path_text(old).map_err(DatabaseError::Domain)?,path_text(new).map_err(DatabaseError::Domain)?,worktrees,repositories),|row|row.get(0))?;
        if nested {
            return Err(blocked(
                "an unapproved registered nested source is outside the closed module cohort",
            )
            .into());
        }
        return Ok(());
    }
    let nested: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM worktrees w JOIN repositories r USING(repository_id) WHERE w.worktree_id<>$1 AND r.archived_at IS NULL AND w.repository_id<>(SELECT repository_id FROM worktrees WHERE worktree_id=$1) AND (strpos(w.worktree_path,$2||'/')=1 OR strpos(w.worktree_path,$3||'/')=1) UNION ALL SELECT 1 FROM repositories WHERE archived_at IS NULL AND (strpos(root_path,$2||'/')=1 OR strpos(root_path,$3||'/')=1))",
        (worktree_id, old.to_string_lossy().into_owned(), new.to_string_lossy().into_owned()),
        |row|row.get(0),
    )?;
    if nested {
        return Err(blocked("a registered nested checkout requires its own coordinated identity-preserving relocation").into());
    }
    Ok(())
}

fn affected_paths(old: &Path, new: &Path, native: &PreparedNative) -> Vec<PathBuf> {
    let mut affected = vec![old.to_owned(), new.to_owned()];
    if let Some(bind) = &native.bind {
        affected.push(bind.backing().to_owned());
    }
    affected.extend(native.linked.iter().map(|(_, path, _)| path.clone()));
    affected.extend(
        native
            .installer_snapshots
            .iter()
            .map(|(path, _)| path.clone()),
    );
    if let Some(group) = &native.module_group {
        affected.extend(group.affected_paths());
    }
    if native.fingerprint_version >= 3
        && !native.moves_repository_root
        && native.fingerprint_version != project_data::VERSION
    {
        affected.push(
            native
                .repository_root
                .join(".git")
                .join(&native.identity.git_relative),
        );
    }
    affected
}

fn inactive_native(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
) -> Result<(), DatabaseError> {
    retained_authority(connection, receipt, native)?;
    if native.fingerprint_version < 3 {
        inactive(connection, &receipt.repository_id)?;
        return consumers::assert_unchanged(connection, &receipt.repository_id, &native.consumers);
    }
    inactive_at(connection, receipt, native, Path::new(&receipt.new_path))
}

fn inactive_at(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
    physical_target: &Path,
) -> Result<(), DatabaseError> {
    if let Some(group) = &native.module_group {
        group.assert_reservation(connection, &receipt.relocation_id, &receipt.project_id)?;
        group.assert_idle(connection)?;
    }
    if !native.retained_history.is_empty()
        && (native.fingerprint_version < 5
            || native.fingerprint_version == 7
            || !native.moves_repository_root
            || native.copied
            || native.bind.is_some())
    {
        return Err(blocked(
            "retained checkout history requires its prepared same-filesystem parent rename",
        )
        .into());
    }
    if native.fingerprint_version >= 5 {
        nested_registration_interest(
            connection,
            &receipt.worktree_id,
            Path::new(&receipt.old_path),
            Path::new(&receipt.new_path),
            native.module_group.as_ref(),
        )?;
        if native.moves_repository_root
            && !native.copied
            && native.bind.is_none()
            && native.module_group.is_none()
        {
            retained_history::unchanged(
                connection,
                retained_history::Context {
                    project: &receipt.project_id,
                    repository: &receipt.repository_id,
                    worktree: &receipt.worktree_id,
                    old: Path::new(&receipt.old_path),
                    new: Path::new(&receipt.new_path),
                    physical: physical_target,
                    owner: native.owner_uid,
                },
                &native.retained_history,
            )?;
        }
    }
    let observed = consumers::collect_with_draft(
        connection,
        &receipt.repository_id,
        &receipt.worktree_id,
        Path::new(&receipt.old_path),
        native.moves_repository_root,
        Some(physical_target),
        native.allow_compose_rebind,
        native.draft_policy(Path::new(&receipt.new_path)),
    )?;
    consumers::assert_supported(&observed, &native.consumers).map_err(DatabaseError::Domain)?;
    let old = Path::new(&receipt.old_path);
    let new = Path::new(&receipt.new_path);
    let alias = (native.requires_original_read_alias() && physical_target == new)
        .then(|| {
            native
                .verify_previous_read_alias(old, new)
                .map(|key| (old, key))
        })
        .transpose()
        .map_err(DatabaseError::Domain)?;
    inactive_resources_with_read_alias(
        connection,
        &receipt.repository_id,
        native.moves_repository_root,
        &affected_paths(old, new, native),
        alias,
    )
}

fn copy_custody_admission(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
    physical_target: &Path,
    artifact_sources: &crate::storage::lifecycle::DirectoryIdentities,
) -> Result<(), DatabaseError> {
    consumers::require_supported_transfer(native.copied, &native.consumers)
        .map_err(DatabaseError::Domain)?;
    let current:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees w JOIN repositories r USING(repository_id) JOIN repository_relocations m ON m.repository_id=r.repository_id AND m.worktree_id=w.worktree_id WHERE m.relocation_id=$1 AND m.fingerprint=$2 AND m.state IN ('prepared','verified') AND w.repository_id=$3 AND w.worktree_id=$4 AND w.worktree_path=$5 AND r.root_path=$6 AND r.archived_at IS NULL)",crate::database::params![receipt.relocation_id,receipt.fingerprint,receipt.repository_id,receipt.worktree_id,receipt.old_path,native.repository_root.to_string_lossy().into_owned()],|row| row.get(0))?;
    if !current {
        return Err(blocked(
            "registered source or pending relocation changed before copy retirement",
        )
        .into());
    }
    validate_project_destinations(connection, receipt)?;
    crate::storage::validate_copied_source_artifacts(
        connection,
        Path::new(&receipt.old_path),
        artifact_sources,
    )?;
    validate_native_bindings(
        connection,
        &receipt.repository_id,
        &receipt.worktree_id,
        &native.identity,
    )?;
    inactive_at(connection, receipt, native, physical_target)
}

// Complete native membership can take tens of seconds for hundreds of real
// worktrees. Relocation already has a supported finite wait; keep this command
// bounded separately from small Git probes, with the same output/row limits.
const RELOCATION_GIT_INVENTORY_TIMEOUT: Duration = Duration::from_secs(120);

fn inventory_error(error: std::io::Error) -> ProtocolError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        blocked(
            "complete Git worktree inventory reached its two-minute relocation deadline; no partial inventory was accepted",
        )
    } else {
        blocked("complete Git worktree inventory is unavailable")
    }
}

fn git_worktree_paths(
    root: &Path,
    uid: u32,
    gid: u32,
    ignore_absent_prunable: bool,
) -> Result<Vec<PathBuf>, ProtocolError> {
    let output = run_git_arguments(
        root,
        Some((uid, gid)),
        &["worktree", "list", "--porcelain", "-z"],
        RELOCATION_GIT_INVENTORY_TIMEOUT,
    )
    .map_err(inventory_error)?;
    if !output.status.success() {
        return Err(blocked("complete Git worktree inventory is unavailable"));
    }
    let mut paths = Vec::new();
    let mut path = None;
    let mut prunable = false;
    for field in output.stdout.split(|byte| *byte == 0) {
        if let Some(value) = field.strip_prefix(b"worktree ") {
            path = Some(PathBuf::from(OsString::from_vec(value.to_vec())));
        } else if field == b"prunable" || field.starts_with(b"prunable ") {
            prunable = true;
        } else if field.is_empty()
            && let Some(path) = path.take()
        {
            // A missing prunable registration is historical Git metadata, not
            // an existing checkout whose contents or links are being moved.
            if !ignore_absent_prunable || !prunable || !crate::storage::fs::absent(&path)? {
                paths.push(path);
            }
            prunable = false;
        }
    }
    if path.is_some() || paths.is_empty() || paths.len() > 4096 {
        return Err(blocked("complete Git worktree inventory is unavailable"));
    }
    Ok(paths)
}

fn verify_git_scope(
    root: &Path,
    uid: u32,
    gid: u32,
    expected: &[PathBuf],
    moves_repository_root: bool,
) -> Result<(), ProtocolError> {
    let actual = git_worktree_paths(root, uid, gid, moves_repository_root)?
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    let expected = expected
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if (moves_repository_root && actual != expected)
        || (!moves_repository_root && !expected.is_subset(&actual))
    {
        return Err(blocked(
            "Git worktree membership differs from the registered relocation set; register or recover every affected checkout before moving",
        ));
    }
    Ok(())
}

fn verify_git_worktrees(
    root: &Path,
    uid: u32,
    gid: u32,
    expected: &[PathBuf],
) -> Result<(), ProtocolError> {
    let output = run_git_arguments(
        root,
        Some((uid, gid)),
        &["worktree", "list", "--porcelain", "-z"],
        RELOCATION_GIT_INVENTORY_TIMEOUT,
    )
    .map_err(inventory_error)?;
    if !output.status.success() || expected.len() > 4096 {
        return Err(blocked("complete Git worktree inventory is unavailable"));
    }
    let actual = output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .map(|path| PathBuf::from(OsString::from_vec(path.to_vec())))
        .collect::<std::collections::BTreeSet<_>>();
    let expected = expected
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if actual != expected {
        return Err(blocked(
            "Git worktree membership differs from the registered relocation set; register or recover every linked checkout before moving",
        ));
    }
    Ok(())
}

impl Registry {
    pub(crate) fn relocate_prepare(
        &self,
        request: api::Prepare,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        require_local(caller)?;
        if !safe_identifier(&request.project_id)
            || !safe_identifier(&request.repository_id)
            || !safe_identifier(&request.worktree_id)
            || !safe_identifier(&request.idempotency_key)
            || request.expected_checkout_revision == 0
            || request.expected_checkout_revision >= u32::MAX as u64
        {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "relocation requires exact IDs, a safe idempotency key and current checkout revision",
            ));
        }
        if let Some(existing) = self
            .database
            .read(|connection| existing_request(connection, &request))
            .map_err(db_error)?
        {
            return Ok(existing);
        }
        let old = PathBuf::from(&request.old_path);
        let new = PathBuf::from(&request.new_path);
        validate_absolute_path(&old)?;
        validate_absolute_path(&new)?;
        directory_identity(&old)?;
        let parent = new
            .parent()
            .ok_or_else(|| blocked("relocation destination has no parent"))?;
        directory_identity(parent)?;
        if new == old
            || new.starts_with(&old)
            || old.starts_with(&new)
            || std::fs::symlink_metadata(&new).is_ok()
            || new.components().any(|part| {
                !matches!(
                    part,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            })
        {
            return Err(blocked(
                "relocation requires distinct exact paths and an absent destination",
            ));
        }
        let draft_policy = consumers::DraftPolicy {
            inputs: self.deployment_inputs.as_ref(),
            preserve_external_environment_reads: request.preserve_external_environment_reads,
            preserve_stopped_source_environment: request.preserve_stopped_source_environment,
            preserve_inactive_finite_compose: request.preserve_inactive_finite_compose,
            ..consumers::DraftPolicy::preparing(&new)
        };
        let (root,uid,revision)=self.database.read(|connection|{
            let row=connection.query_row("SELECT r.root_path,r.registered_by_uid,c.revision FROM project_checkouts c JOIN worktrees w USING(worktree_id) JOIN repositories r ON r.repository_id=w.repository_id WHERE c.project_id=$1 AND c.worktree_id=$2 AND c.physical_repository_id=$3 AND w.repository_id=$3 AND c.absolute_path=$4 AND w.worktree_path=$4 AND r.archived_at IS NULL",(&request.project_id,&request.worktree_id,&request.repository_id,&request.old_path),|row|Ok((row.get::<_,String>(0)?,row.get::<_,u32>(1)?,row.get::<_,u64>(2)?))).optional()?.ok_or_else(||DatabaseError::Domain(blocked("project checkout, physical repository and source path do not match")))?;
            if row.2!=request.expected_checkout_revision {return Err(blocked("checkout changed; refresh its revision before preparing relocation").into());}
            let roots={let mut query=connection.prepare("SELECT absolute_path FROM project_roots WHERE project_id=$1")?;query.query_map([&request.project_id],|row|row.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?};
            if !roots.iter().any(|root|new.starts_with(Path::new(root))) {return Err(blocked("relocation destination must be inside an owning project's explicitly declared roots").into());}
            // The exact current project/checkout/physical-repository binding
            // above authorizes moving a verified legacy source out of storage
            // that is no longer a declared project root.
            consumers::collect_with_draft(connection,&request.repository_id,&request.worktree_id,&old,Path::new(&row.0)==old,None,request.allow_stopped_compose_rebind,draft_policy)?;
            inactive_resources(connection,&request.repository_id,Path::new(&row.0)==old,&[old.clone(),new.clone()])?;
            Ok(row)
        }).map_err(db_error)?;
        // Older operator registrations can be stamped with root's UID. Verify them
        // with the caller's own access, or the actual checkout owner for a root caller.
        let uid = verification_uid(
            &self.database,
            &request.repository_id,
            Path::new(&root),
            uid,
            Some(caller.uid),
        )?;
        let gid = if caller.uid == uid {
            caller.gid
        } else {
            crate::systemd::primary_gid(uid)
                .map_err(|_| blocked("registered execution account is unavailable"))?
        };
        let repository_root = PathBuf::from(root);
        let moves_repository_root = repository_root == old;
        let data = request.retained_project_directory.is_some();
        if data {
            if moves_repository_root {
                return Err(blocked(
                    "the observed directory is no longer the selected project data",
                ));
            }
            if let Some((previous, owner)) = self.registered_historical_retention_source(&old)?
                && (previous.repository_id != request.repository_id
                    || previous.worktree_id != request.worktree_id
                    || owner != uid)
            {
                return Err(blocked(
                    "the previous project data relocation belongs to another identity",
                ));
            }
        }
        let data_context = retained_history::Context {
            project: &request.project_id,
            repository: &request.repository_id,
            worktree: &request.worktree_id,
            old: &old,
            new: &new,
            physical: &old,
            owner: uid,
        };
        let (repository_id, worktree_id, identity) = if data {
            self.database
                .read(|connection| project_data::binding(connection, data_context, revision))
                .map_err(db_error)?;
            (
                request.repository_id.clone(),
                request.worktree_id.clone(),
                project_data::identity(
                    &old,
                    &repository_root,
                    uid,
                    gid,
                    request.retained_project_directory.as_ref(),
                )?,
            )
        } else {
            let info = resolve_worktree(&old, Some((uid, gid)))?;
            if info.worktree_root != old || info.repository_root != repository_root {
                return Err(blocked("registered native Git source changed"));
            }
            let (repository_id, worktree_id) = self.identity_for_info(&info)?;
            if repository_id != request.repository_id || worktree_id != request.worktree_id {
                return Err(blocked("registered IDs do not match the prepared source"));
            }
            (repository_id, worktree_id, native_identity(&info)?)
        };
        if repository_root == self.canonical_source_root
            && moves_repository_root
            && !self.installer_relocation
        {
            return Err(blocked(
                "the installed Coordinator canonical root requires its separate reviewed installer migration",
            ));
        }
        if self
            .additional_archive_blockers
            .first_blocker(&request.repository_id, &old)?
            .is_some()
        {
            return Err(blocked(
                "an active test or process still uses this repository",
            ));
        }
        let bind = mounted::Binding::capture(&old, &new)?;
        let copied = bind.is_none()
            && std::fs::metadata(&old)
                .map_err(|_| blocked("source metadata unavailable"))?
                .dev()
                != std::fs::metadata(parent)
                    .map_err(|_| blocked("destination metadata unavailable"))?
                    .dev();
        if data
            && (copied
                || bind.is_some()
                || request.module_member_moves.is_some()
                || request.terminal_git_fixtures.is_some()
                || request.retained_git_input_manifest.is_some()
                || request.preserve_idle_test_fifos
                || request.linked_private_submodule.is_some()
                || request.retained_cwd_reader.is_some()
                || !request.additional_cwd_readers.is_empty()
                || request.preserve_external_environment_reads
                || request.preserve_stopped_source_environment
                || request.preserve_inactive_finite_compose)
        {
            return Err(blocked(
                "project data with missing Git administration requires an independent physical same-volume move",
            ));
        }
        // Only a physical same-filesystem move of the complete common Git
        // directory can preserve contained submodule administration. A bind
        // retarget and a cross-device copy retain their established proofs.
        #[cfg(target_os = "linux")]
        let retention_candidate = if !data && !copied && bind.is_none() {
            terminal_ipc::retained_run_candidate(&old)?
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let retention_candidate: Option<String> = None;
        if request.preserve_idle_test_fifos && retention_candidate.is_none() {
            return Err(blocked(
                "idle test FIFOs require an isolated same-volume retained source with an existing expiry receipt",
            ));
        }
        #[cfg(target_os = "linux")]
        let terminal_origin = if !data && !copied && bind.is_none() && retention_candidate.is_none()
        {
            terminal_ipc::prepare(&old)?
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let terminal_origin: Option<terminal_lineage::Origin> = None;
        let terminal_runtime_ipc = terminal_origin.is_some();
        if request.linked_private_submodule.is_some()
            && (copied
                || bind.is_some()
                || moves_repository_root
                || request.module_member_moves.is_some())
        {
            return Err(blocked(
                "a private module requires its own linked checkout and a same-volume rename",
            ));
        }
        if request.retained_git_input_manifest.is_some()
            && (request.terminal_git_fixtures.is_some()
                || moves_repository_root
                || copied
                || bind.is_some()
                || request.module_member_moves.is_some()
                || request.linked_private_submodule.is_some()
                || retention_candidate.is_some()
                || terminal_runtime_ipc
                || request.preserve_idle_test_fifos)
        {
            return Err(blocked(
                "a retained Git input manifest requires an independent same-volume linked checkout with no live IPC",
            ));
        }
        if (request.retained_cwd_reader.is_some() || !request.additional_cwd_readers.is_empty())
            && (copied
                || bind.is_some()
                || (!moves_repository_root && request.additional_cwd_readers.is_empty())
                || request.module_member_moves.is_some()
                || request.linked_private_submodule.is_some()
                || request.preserve_inactive_finite_compose
                || request.preserve_external_environment_reads
                || request.preserve_stopped_source_environment
                || request.allow_stopped_compose_rebind
                || retention_candidate.is_some()
                || terminal_runtime_ipc
                || request.terminal_git_fixtures.is_some()
                || request.retained_git_input_manifest.is_some())
        {
            return Err(blocked(
                "a retained cwd needs an isolated same-volume physical checkout move",
            ));
        }
        if request.preserve_stopped_source_environment
            && (request.preserve_external_environment_reads
                || request.preserve_inactive_finite_compose)
        {
            return Err(blocked(
                "the saved source environment requires its own previous-path proof",
            ));
        }
        if (request.preserve_stopped_source_environment
            || request.preserve_external_environment_reads
            || request.preserve_inactive_finite_compose)
            && (copied
                || (request.preserve_inactive_finite_compose
                    && (request.preserve_external_environment_reads
                        || request.allow_stopped_compose_rebind))
                || bind.is_some()
                || !moves_repository_root
                || request.linked_private_submodule.is_some()
                || request.module_member_moves.is_some()
                || retention_candidate.is_some()
                || terminal_runtime_ipc)
        {
            return Err(blocked(
                "a previous external-read locator requires an independent same-volume repository move",
            ));
        }
        let module_group = if let Some(members) = &request.module_member_moves {
            if copied
                || bind.is_some()
                || !moves_repository_root
                || terminal_runtime_ipc
                || retention_candidate.is_some()
            {
                return Err(blocked(
                    "a module cohort requires a physical full-owner same-device rename without bind, copy or terminal-IPC composition",
                ));
            }
            let mut group = cohort::Plan::capture(&old, &new, members, (uid, gid))?;
            self.database
                .read(|connection| {
                    group.validate_destinations(connection, &request.project_id)?;
                    group.preview_identities(connection, &request.project_id)
                })
                .map_err(db_error)?;
            Some(group)
        } else {
            None
        };
        if let Some(fixtures) = &request.terminal_git_fixtures {
            if copied
                || bind.is_some()
                || moves_repository_root
                || module_group.is_some()
                || retention_candidate.is_some()
                || terminal_runtime_ipc
                || request.linked_private_submodule.is_some()
            {
                return Err(blocked(
                    "terminal Git fixtures need an isolated linked rename",
                ));
            }
            fingerprint_v3::validate_fixture_owner(&old, (uid, gid), fixtures)?;
        }
        let fingerprint_version = if data {
            project_data::VERSION
        } else if request.terminal_git_fixtures.is_some() {
            10
        } else if module_group.is_some() {
            7
        } else if copied {
            4
        } else if retention_candidate.is_some() {
            8
        } else if terminal_runtime_ipc {
            6
        } else if request.retained_git_input_manifest.is_some() {
            11
        } else if request.linked_private_submodule.is_some() {
            9
        } else if moves_repository_root && bind.is_none() {
            5
        } else {
            3
        };
        if fingerprint_version >= 5 {
            self.database
                .read(|connection| {
                    nested_registration_interest(
                        connection,
                        &worktree_id,
                        &old,
                        &new,
                        module_group.as_ref(),
                    )
                })
                .map_err(db_error)?;
        }
        let test_input_references = std::sync::Mutex::new(Vec::new());
        let consumer_snapshots = self
            .database
            .read(|connection| {
                consumers::collect_with_draft(
                    connection,
                    &repository_id,
                    &worktree_id,
                    &old,
                    moves_repository_root,
                    None,
                    request.allow_stopped_compose_rebind,
                    consumers::DraftPolicy {
                        test_references: Some(&test_input_references),
                        ..draft_policy
                    },
                )
            })
            .map_err(db_error)?;
        // A persistent bind retarget keeps the data on the same backing volume,
        // even when the destination's empty parent lives on another device.
        consumers::require_supported_transfer(copied, &consumer_snapshots)?;
        if request.preserve_stopped_source_environment
            && !consumer_snapshots
                .iter()
                .any(|snapshot| snapshot.snapshot_version == 6)
        {
            return Err(blocked(
                "the original source locator requires a verified stopped process environment",
            ));
        }
        if request.preserve_external_environment_reads
            && !consumer_snapshots
                .iter()
                .any(|snapshot| snapshot.snapshot_version == 4)
        {
            return Err(blocked(
                "a previous read locator needs a stopped deployment with verified external environment paths",
            ));
        }

        if request.preserve_inactive_finite_compose
            && !consumer_snapshots
                .iter()
                .any(|snapshot| snapshot.snapshot_version == 5)
        {
            return Err(blocked(
                "the preserved old source path requires a verified inactive finite Compose deployment",
            ));
        }
        let test_input_references = test_input_references
            .into_inner()
            .map_err(|_| blocked("test input snapshot is unavailable"))?;
        if copied
            && test_input_references
                .iter()
                .any(|reference| !reference.roots.is_empty())
        {
            return Err(blocked(
                "retained test-only input references require an inode-preserving same-volume relocation and an explicit compatible locator",
            ));
        }
        let linked=self.database.read(|connection|{let mut query=connection.prepare("SELECT worktree_id,worktree_path FROM worktrees WHERE repository_id=$1 AND worktree_id<>$2 ORDER BY worktree_id")?;Ok(query.query_map((&request.repository_id,&request.worktree_id),|row|Ok((row.get::<_,String>(0)?,PathBuf::from(row.get::<_,String>(1)?))))?.collect::<Result<Vec<_>,_>>()?)}).map_err(db_error)?;
        let supports_retained_history = moves_repository_root
            && !copied
            && bind.is_none()
            && module_group.is_none()
            && fingerprint_version >= 5;
        if !supports_retained_history {
            for (_, path) in linked.iter().filter(|(_, path)| path.starts_with(&old)) {
                if !crate::storage::fs::absent(path)? {
                    return Err(blocked(
                        "nested registered checkouts require separate relocation plans",
                    ));
                }
            }
        }
        let mut linked_native = Vec::new();
        // Only moving the primary moves the common Git metadata and therefore
        // requires every existing sibling. Historical missing rows remain
        // history; an unrelated linked move never opens their paths.
        let paths = if moves_repository_root {
            git_worktree_paths(&repository_root, uid, gid, true)?
        } else {
            vec![old.clone()]
        };
        let retained_history = if supports_retained_history {
            self.database
                .read(|connection| {
                    retained_history::collect(
                        connection,
                        retained_history::Context {
                            project: &request.project_id,
                            repository: &repository_id,
                            worktree: &worktree_id,
                            old: &old,
                            new: &new,
                            physical: &old,
                            owner: uid,
                        },
                        Some(&paths),
                    )
                })
                .map_err(db_error)?
        } else {
            Vec::new()
        };
        for path in paths.into_iter().filter(|path| path != &old) {
            if self.installer_relocation && self.installer_snapshot_paths.contains(&path) {
                // Verify only the explicitly sealed private installer snapshots in their
                // original role below. Preserve a pre-existing registry/history identity.
                continue;
            }
            let id = if let Some((id, _)) =
                linked.iter().find(|(_, registered)| registered == &path)
            {
                id.clone()
            } else {
                // Deployment checkout generations are detached Git worktrees.
                // Only an exact stopped, runtime-verified generation may gain
                // a registry row here; arbitrary unregistered members refuse.
                let consumer = consumer_snapshots.iter().find(|consumer| {
                    consumer.repository_id == repository_id
                        && consumer.state == "stopped"
                        && consumer.source == "checkout"
                        && matches!(consumer.snapshot_version,1|2)
                        && !consumer.record_fingerprint.is_empty()
                        && !consumer.input_fingerprint.is_empty()
                        && consumer.generation_paths.iter().any(|(_, candidate)| candidate == &path)
                }).ok_or_else(|| blocked("Git worktree membership differs from the registered relocation set; register every affected linked checkout before moving"))?;
                let generations = self.database.read(|connection| {
                    let mut query = connection.prepare("SELECT d.created_by_uid,g.commit_hash FROM deployments d JOIN generations g USING(deployment_id) WHERE d.deployment_id=$1 AND d.repository_id=$2 AND d.state='stopped' AND d.source='checkout' AND d.spec_fingerprint=$3 AND g.path=$4 ORDER BY g.number")?;
                    query.query_map((&consumer.deployment_id, &repository_id, &consumer.spec_fingerprint, path.to_string_lossy().into_owned()), |row| Ok((row.get::<_,u32>(0)?, row.get::<_,Option<String>>(1)?)))?.collect::<Result<Vec<_>,_>>().map_err(DatabaseError::from)
                }).map_err(db_error)?;
                let generation_uid = consumer.owner_uid;
                if generation_uid == 0
                    || generations.is_empty()
                    || generations.iter().any(|(uid, _)| *uid != generation_uid)
                {
                    return Err(blocked(
                        "retained generation requires a verified non-root execution account",
                    ));
                }
                let generation_gid = crate::systemd::primary_gid(generation_uid)
                    .map_err(|_| blocked("retained generation execution account is unavailable"))?;
                let generation_info =
                    resolve_worktree(&path, Some((generation_uid, generation_gid)))?;
                if generation_info.worktree_root != path
                    || generation_info.repository_root != repository_root
                {
                    return Err(blocked(
                        "retained generation belongs to a different native repository",
                    ));
                }
                let head = run_git_arguments(
                    &path,
                    Some((generation_uid, generation_gid)),
                    &[
                        "--no-optional-locks",
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "core.fsmonitor=false",
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        "--end-of-options",
                        "HEAD^{commit}",
                    ],
                    Duration::from_secs(30),
                )
                .map_err(|_| blocked("retained generation commit cannot be verified"))?;
                let actual = head.stdout.strip_suffix(b"\n").unwrap_or(&head.stdout);
                if !head.status.success()
                    || !matches!(actual.len(), 40 | 64)
                    || !actual.iter().all(u8::is_ascii_hexdigit)
                    || generations
                        .iter()
                        .any(|(_, commit)| commit.as_deref().map(str::as_bytes) != Some(actual))
                {
                    return Err(blocked(
                        "retained generation commit differs from its recorded receipt",
                    ));
                }
                let registered = self.register(&path, generation_uid, generation_gid)?;
                if registered.repository_id != repository_id {
                    return Err(blocked(
                        "retained generation belongs to a different native repository",
                    ));
                }
                registered.worktree_id
            };
            let resolved = resolve_worktree(&path, Some((uid, gid)))?;
            if resolved.repository_root != repository_root {
                return Err(blocked("linked worktree membership changed"));
            }
            let verified = self.identity_for_info(&resolved)?;
            if verified != (repository_id.clone(), id.clone()) {
                return Err(blocked("linked worktree identity changed"));
            }
            if self
                .additional_archive_blockers
                .first_blocker(&repository_id, &path)?
                .is_some()
            {
                return Err(blocked("an active test or process uses a linked worktree"));
            }
            linked_native.push((id, path, native_identity(&resolved)?));
        }
        let mut affected = vec![old.clone()];
        affected.extend(linked_native.iter().map(|(_, path, _)| path.clone()));
        let mut installer_snapshots = Vec::new();
        if self.installer_relocation {
            for path in &self.installer_snapshot_paths {
                installer_snapshots.push((path.clone(), self.installer_snapshot_identity(path)?));
                affected.push(path.clone());
            }
        }
        if !data {
            verify_git_scope(&repository_root, uid, gid, &affected, moves_repository_root)?;
        }
        affected.push(new.clone());
        if let Some(group) = &module_group {
            affected.extend(group.affected_paths());
            group.assert_extra_activity(self)?;
            self.database
                .read(|connection| group.assert_idle(connection))
                .map_err(db_error)?;
        }
        if !data && !moves_repository_root {
            affected.push(repository_root.join(".git").join(&identity.git_relative));
        }
        let cwd_reader = cwd_reader::Readers::capture(
            &request,
            (uid, gid),
            &old,
            &new,
            &linked_native,
            self.installer_relocation,
            caller.uid == 0,
        )?;
        cwd_reader::inactive(
            &affected,
            bind.as_ref(),
            &old,
            &new,
            false,
            cwd_reader.as_ref(),
        )?;
        let mut native = PreparedNative {
            identity,
            repository_root: repository_root.clone(),
            owner_uid: uid,
            owner_gid: gid,
            moves_repository_root,
            linked: linked_native,
            installer_snapshots,
            copied,
            bind,
            copy_proof: None,
            fingerprint_version,
            target: None,
            consumers: consumer_snapshots,
            allow_compose_rebind: request.allow_stopped_compose_rebind,
            compose_rebind_journals: Vec::new(),
            allow_unapplied_draft: !copied,
            deployment_inputs: self.deployment_inputs.clone(),
            module_group,
            scoped_configuration_inputs: !copied,
            pin_test_aliases: !copied,
            test_input_references,
            retained_history,
            allow_unbound_failed_process: !copied,
            retention_receipt: None,
            terminal_origin,
            preserve_idle_test_fifos: request.preserve_idle_test_fifos,
            linked_private_submodule: request.linked_private_submodule.clone(),
            preserve_external_environment_reads: request.preserve_external_environment_reads,
            preserve_stopped_source_environment: request.preserve_stopped_source_environment,
            cwd_reader,
            terminal_git_fixtures: request.terminal_git_fixtures.clone(),
            retained_git_input_manifest: request
                .retained_git_input_manifest
                .clone()
                .map(|proof| (old.clone(), proof)),
            preserve_inactive_finite_compose: request.preserve_inactive_finite_compose,
            data_read_alias: false,
        };
        if let Some(run_id) = retention_candidate.as_deref() {
            native.retention_receipt = Some(
                self.database
                    .transaction(|connection| {
                        crate::storage::evidence::expired_run::reconcile(
                            connection,
                            &repository_id,
                            &worktree_id,
                            &old,
                            run_id,
                        )
                    })
                    .map_err(db_error)?,
            );
        }
        let relocation_id = format!("m{}", ids::retirement_receipt_id().map_err(id_error)?);
        let fingerprint = if data {
            let (digest, alias) = project_data::fingerprint(&old)?;
            if project_data::identity(
                &old,
                &repository_root,
                uid,
                gid,
                request.retained_project_directory.as_ref(),
            )? != native.identity
            {
                return Err(blocked(
                    "the registered directory changed during its fingerprint",
                ));
            }
            native.data_read_alias = alias;
            digest
        } else if copied {
            let proof = copy_transfer::prepare(&old, &new, &native, &relocation_id)?;
            let fingerprint = copy_transfer::fingerprint(&proof).to_owned();
            native.copy_proof = Some(proof);
            fingerprint
        } else if fingerprint_version == 8 {
            fingerprint_v3::fingerprint_terminal_retained(
                &old,
                &native.repository_root,
                &native.identity,
                (uid, gid),
                native
                    .retention_receipt
                    .as_ref()
                    .ok_or_else(|| blocked("retired terminal run proof is missing"))?,
                native.preserve_idle_test_fifos,
                native.linked_private_submodule.as_deref(),
            )?
        } else {
            native.fingerprint(&old, &native.repository_root, &native.identity)?
        };
        let mut may_commit = false;
        let result = (|| {
            #[cfg(test)]
            copy_transfer::test_fault::after_prepare(self, &request, caller)?;
            // A full source walk can be long. Repeat live-use inspection after it,
            // outside the database write lane, before reserving the move.
            if let Some(group) = &native.module_group {
                group.assert_extra_activity(self)?;
            }
            for path in std::iter::once(&old).chain(native.linked.iter().map(|(_, path, _)| path)) {
                if self
                    .additional_archive_blockers
                    .first_blocker(&repository_id, path)?
                    .is_some()
                {
                    return Err(blocked(
                        "an active test or process appeared while relocation was being prepared",
                    ));
                }
            }
            cwd_reader::inactive(
                &affected,
                native.bind.as_ref(),
                &old,
                &new,
                false,
                native.cwd_reader.as_ref(),
            )?;
            let now = timestamp()?;
            self.database.transaction(|connection|{
            connection.query_row("SELECT pg_advisory_xact_lock(29162844963183719)",[],|_|Ok(()))?;
            if let Some(existing)=existing_request(connection,&request)? {return Ok(existing);}
            if data {project_data::binding(connection,data_context,revision)?;}
            if pending(connection,&request.repository_id)? {return Err(blocked("another relocation already owns this repository").into());}
            if native.fingerprint_version>=5 {nested_registration_interest(connection,&request.worktree_id,&old,&new,native.module_group.as_ref())?;}
            if supports_retained_history {retained_history::unchanged(connection,retained_history::Context{project:&request.project_id,repository:&repository_id,worktree:&worktree_id,old:&old,new:&new,physical:&old,owner:uid},&native.retained_history)?;}
            // The final consumer snapshot below compares against the independent pre-walk snapshot.
            // Check storage while holding the same admission lock, then collect each native binding once.
            inactive_resources(connection,&request.repository_id,native.moves_repository_root,&affected)?;
            let observed=consumers::collect_with_draft(connection,&request.repository_id,&request.worktree_id,&old,native.moves_repository_root,None,native.allow_compose_rebind,native.draft_policy(&new))?;
            consumers::assert_supported(&observed,&native.consumers).map_err(DatabaseError::Domain)?;
            if let Some(proof)=&native.retention_receipt {
                crate::storage::evidence::expired_run::unchanged(connection,proof)?;
                terminal_ipc::assert_retained_run_absent(&old,&proof.run_id).map_err(DatabaseError::Domain)?;
            }
            let changed=connection.execute("UPDATE project_checkouts SET revision=revision+1,record_json=jsonb_set(record_json,'{revision}',to_jsonb(revision+1)),updated_at=$1,updated_by=$2 WHERE project_id=$3 AND worktree_id=$4 AND absolute_path=$5 AND revision=$6",(&now,caller.actor(),&request.project_id,&request.worktree_id,&request.old_path,revision))?;
            if changed!=1 {return Err(blocked("checkout changed while relocation was being prepared").into());}
            let receipt=api::Receipt{relocation_id:relocation_id.clone(),project_id:request.project_id.clone(),repository_id:request.repository_id.clone(),worktree_id:request.worktree_id.clone(),old_path:request.old_path.clone(),new_path:request.new_path.clone(),fingerprint:fingerprint.clone(),method:native.method().into(),retained_data_requires_old_path:(native.fingerprint_version==project_data::VERSION).then_some(native.data_read_alias),pending_deployments:native.consumers.iter().map(|consumer|consumer.deployment_id.clone()).collect(),module_members:Vec::new(),module_history:Vec::new(),state:"prepared".into(),checkout_revision:revision+1,prepared_at:now.clone(),verified_at:None,committed_at:None};
            terminal_lineage::verify(connection,&receipt,&native)?;
            connection.execute("INSERT INTO repository_relocations(relocation_id,project_id,repository_id,worktree_id,old_path,new_path,moves_repository_root,idempotency_key,request_json,fingerprint,native_json,state,checkout_revision,actor_uid,prepared_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'prepared',$12,$13,$14)",crate::database::params![relocation_id,request.project_id,request.repository_id,request.worktree_id,request.old_path,request.new_path,native.moves_repository_root,request.idempotency_key,serde_json::to_string(&request).map_err(|_|DatabaseError::Domain(blocked("relocation request cannot be retained")))?,fingerprint,serde_json::to_string(&native).map_err(|_|DatabaseError::Domain(blocked("relocation identity cannot be retained")))?,revision+1,i64::from(caller.uid),now])?;
            if let Some(group)=&native.module_group {group.reserve(connection,&relocation_id,&request.project_id,native.owner_uid,&now,&caller.actor())?;}
            for consumer in &native.consumers {
                if consumer.components.iter().any(|component|component.compose_rebind_required) {
                    let journal=serde_json::json!({"schema":1,"phase":"awaiting_freeze","original":consumer,"bindings":[]});
                    connection.execute("INSERT INTO relocation_consumers(relocation_id,deployment_id,snapshot_json,state,observed_at) VALUES($1,$2,$3,'stopped',$4)",(&receipt.relocation_id,&consumer.deployment_id,journal.to_string(),&now))?;
                }
            }
            may_commit=true;
            if native.module_group.is_some() {Ok(load_relocation(connection,&receipt.relocation_id)?.receipt)} else {Ok(receipt)}
        }).map_err(db_error)
        })();
        #[cfg(test)]
        let result = copy_transfer::test_fault::prepare_result(&request, result);
        if !may_commit && let Some(proof) = &native.copy_proof {
            copy_transfer::discard_unused(&old, proof)?;
        }
        result
    }

    fn relocation_reference(
        &self,
        request: &api::Reference,
        caller: &Caller,
    ) -> Result<StoredRelocation, ProtocolError> {
        require_local(caller)?;
        if !safe_identifier(&request.relocation_id)
            || request.expected_fingerprint.len() != 64
            || !request
                .expected_fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "relocation reference or expected fingerprint is invalid",
            ));
        }
        let stored = self
            .database
            .read(|connection| load_relocation(connection, &request.relocation_id))
            .map_err(db_error)?;
        if stored.receipt.fingerprint != request.expected_fingerprint {
            return Err(blocked(
                "relocation fingerprint changed; use the exact prepared plan",
            ));
        }
        let unbound_inputs = consumers::has_unbound_process_proof(&stored.native.consumers);
        let saved_inputs = stored.native.consumers.iter().any(|consumer| {
            consumer.snapshot_version == 2
                && consumer
                    .components
                    .iter()
                    .any(|component| component.generation.is_some())
        });
        let same_context = match (&stored.native.deployment_inputs, &self.deployment_inputs) {
            (Some(saved), Some(current)) => {
                saved.deployments == current.deployments
                    && saved.secrets == current.secrets
                    // Earlier draft receipts never captured a unit prefix.
                    // Only the new native-absence proof depends on it.
                    && (!unbound_inputs
                        || (saved.unit_prefix.is_some() && saved.unit_prefix == current.unit_prefix))
            }
            (None, None) => !unbound_inputs,
            _ => false,
        };
        if (saved_inputs || unbound_inputs) && !same_context {
            return Err(blocked(
                "saved deployment input context changed; preserve the pending relocation and its environments",
            ));
        }
        Ok(stored)
    }

    fn verify_relocation_target(
        &self,
        stored: &StoredRelocation,
    ) -> Result<VerifiedTarget, ProtocolError> {
        self.verify_relocation_target_mode(stored, true)
    }

    fn verify_relocation_target_mode(
        &self,
        stored: &StoredRelocation,
        check_consumers: bool,
    ) -> Result<VerifiedTarget, ProtocolError> {
        let receipt = &stored.receipt;
        let native = &stored.native;
        if receipt.state == "cancelled" {
            return Err(blocked("relocation was cancelled"));
        }
        if let Some(proof) = &native.retention_receipt {
            self.database
                .read(|connection| {
                    crate::storage::evidence::expired_run::unchanged(connection, proof)
                })
                .map_err(db_error)?;
        }
        // Old persisted copy plans must not reach the former destructive path.
        // A root inode and a previous hash do not pin the surviving contents
        // while an interrupted recursive source removal is recovered.
        if native.copied && native.copy_proof.is_none() {
            return Err(blocked(
                "cross-filesystem relocation is unavailable; preserve both source and copy until a content-pinned recovery workflow is implemented",
            ));
        }
        if matches!(native.fingerprint_version, 6 | 8) && (native.copied || native.bind.is_some()) {
            return Err(blocked(
                "terminal runtime IPC can be preserved only by a physical same-filesystem rename",
            ));
        }
        let old = Path::new(&receipt.old_path);
        let new = Path::new(&receipt.new_path);
        if let Some(group) = &native.module_group {
            group.require_bindings(cohort::Location::Moved)?;
            group.assert_extra_activity(self)?;
        }
        let affected = affected_paths(old, new, native);
        if native.fingerprint_version >= 5 {
            self.database
                .read(|connection| {
                    nested_registration_interest(
                        connection,
                        &receipt.worktree_id,
                        old,
                        new,
                        native.module_group.as_ref(),
                    )
                })
                .map_err(db_error)?;
        }
        cwd_reader::inactive(
            &affected,
            native.bind.as_ref(),
            old,
            new,
            true,
            native.cwd_reader.as_ref(),
        )?;
        if native.requires_original_read_alias() {
            native.verify_previous_read_alias(old, new)?;
        } else if !crate::storage::fs::absent(old)?
            && (!native.copied
                || native
                    .copy_proof
                    .as_ref()
                    .is_some_and(copy_transfer::published))
        {
            return Err(blocked(
                "the old source path still exists or was replaced; no relocation is committed",
            ));
        }
        let expected_root = if native.moves_repository_root {
            new.to_owned()
        } else {
            native.repository_root.clone()
        };
        let identity = if native.fingerprint_version == project_data::VERSION {
            project_data::identity(
                new,
                &expected_root,
                native.owner_uid,
                native.owner_gid,
                None,
            )?
        } else {
            let info = resolve_worktree(new, Some((native.owner_uid, native.owner_gid)))?;
            if info.worktree_root != new || info.repository_root != expected_root {
                return Err(blocked(
                    "destination Git links have not been repaired to the exact prepared source",
                ));
            }
            let mut expected_worktrees = vec![new.to_owned()];
            expected_worktrees.extend(native.linked.iter().map(|(_, path, _)| path.clone()));
            expected_worktrees.extend(
                native
                    .installer_snapshots
                    .iter()
                    .map(|(path, _)| path.clone()),
            );
            if native.fingerprint_version < 3 {
                verify_git_worktrees(
                    &expected_root,
                    native.owner_uid,
                    native.owner_gid,
                    &expected_worktrees,
                )?;
            } else {
                verify_git_scope(
                    &expected_root,
                    native.owner_uid,
                    native.owner_gid,
                    &expected_worktrees,
                    native.moves_repository_root,
                )?;
            }
            native_identity(&info)?
        };
        if (!native.copied && identity != native.identity)
            || (native.copied
                && (identity.git_relative != native.identity.git_relative
                    || (!native.moves_repository_root
                        && (identity.repository_root != native.identity.repository_root
                            || identity.common != native.identity.common
                            || identity.git != native.identity.git))))
        {
            return Err(blocked(
                "relocation destination is not the original physical checkout",
            ));
        }
        let mut linked_targets = Vec::new();
        for (path, original) in &native.installer_snapshots {
            let resolved = resolve_worktree(path, Some((0, 0)))?;
            if resolved.repository_root != expected_root || native_identity(&resolved)? != *original
            {
                return Err(blocked(
                    "installer source snapshot was replaced or its Git pointer was not repaired",
                ));
            }
        }
        for (id, path, original) in &native.linked {
            let linked = resolve_worktree(path, Some((native.owner_uid, native.owner_gid)))?;
            let current = native_identity(&linked)?;
            if linked.repository_root != expected_root
                || current.worktree_root != original.worktree_root
                || current.git_relative != original.git_relative
                || current.repository_root != identity.repository_root
                || current.common != identity.common
                || (!native.copied && current != *original)
            {
                return Err(blocked(
                    "linked worktree Git metadata is unrepaired or was replaced",
                ));
            }
            if self
                .additional_archive_blockers
                .first_blocker(&receipt.repository_id, path)?
                .is_some()
            {
                return Err(blocked("an active test uses a linked checkout"));
            }
            linked_targets.push((id.clone(), path.clone(), current));
        }
        if self
            .additional_archive_blockers
            .first_blocker(&receipt.repository_id, new)?
            .is_some()
        {
            return Err(blocked("an active test uses the relocation destination"));
        }
        let fingerprint = if native.copied {
            let proof = native
                .copy_proof
                .as_ref()
                .ok_or_else(|| blocked("copied relocation has no custody proof"))?;
            copy_transfer::verify(proof, old, new, native)?;
            let artifact_sources = copy_transfer::source_directory_identities(proof, old)?;
            self.database
                .read(|connection| {
                    crate::storage::validate_copied_source_artifacts(
                        connection,
                        old,
                        &artifact_sources,
                    )
                })
                .map_err(db_error)?;
            copy_transfer::fingerprint(proof).to_owned()
        } else if native.fingerprint_version == 8 {
            fingerprint_v3::fingerprint_terminal_retained(
                new,
                &expected_root,
                &identity,
                (native.owner_uid, native.owner_gid),
                native
                    .retention_receipt
                    .as_ref()
                    .ok_or_else(|| blocked("retired terminal run proof is missing"))?,
                native.preserve_idle_test_fifos,
                native.linked_private_submodule.as_deref(),
            )?
        } else {
            native.fingerprint(new, &expected_root, &identity)?
        };
        if fingerprint != receipt.fingerprint {
            return Err(blocked(
                "destination files, dirty work, ignored data, index or Git refs do not match the prepared source",
            ));
        }
        let target = VerifiedTarget {
            identity,
            linked: linked_targets,
        };
        if native
            .target
            .as_ref()
            .is_some_and(|expected| expected != &target)
        {
            return Err(blocked(
                "the verified destination was replaced before relocation commit",
            ));
        }
        for path in
            std::iter::once(new).chain(native.linked.iter().map(|(_, path, _)| path.as_path()))
        {
            if self
                .additional_archive_blockers
                .first_blocker(&receipt.repository_id, path)?
                .is_some()
            {
                return Err(blocked(
                    "an active test or process appeared while relocation was being verified",
                ));
            }
        }
        if let Some(group) = &native.module_group {
            group.assert_extra_activity(self)?;
        }
        cwd_reader::inactive(
            &affected,
            native.bind.as_ref(),
            old,
            new,
            true,
            native.cwd_reader.as_ref(),
        )?;
        if check_consumers && native.allow_compose_rebind {
            crate::deployments::source_rebind::verify_receipts(
                receipt,
                &native.consumers,
                &native.compose_rebind_journals,
            )?;
            for journal in &native.compose_rebind_journals {
                let deployment = journal
                    .pointer("/original/deployment_id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| blocked("saved Compose rebind deployment is absent"))?;
                let observed = self
                    .database
                    .read(|connection| compose_rebind::metadata(connection, deployment))
                    .map_err(db_error)?;
                if journal["metadata"].as_str() != Some(observed.as_str()) {
                    return Err(blocked(
                        "deployment metadata or finite execution receipts changed before source verification",
                    ));
                }
            }
        }
        self.database
            .read(|connection| {
                if check_consumers {
                    inactive_native(connection, receipt, native)
                } else {
                    inactive_resources(
                        connection,
                        &receipt.repository_id,
                        native.moves_repository_root,
                        &affected,
                    )
                }
            })
            .map_err(db_error)?;
        Ok(target)
    }

    pub(crate) fn relocate_verify(
        &self,
        request: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        let mut stored = self.relocation_reference(&request, caller)?;
        if stored.receipt.state == "committed" {
            return Ok(stored.receipt);
        }
        if stored.receipt.state == "cancelled" {
            return Err(blocked("relocation was cancelled"));
        }
        compose_rebind::require_rebound(&stored.native.consumers)?;
        consumers::require_supported_transfer(stored.native.copied, &stored.native.consumers)?;
        let _copy_guard;
        if stored.native.copied && stored.native.copy_proof.is_some() {
            let (current, guard) = copy_transfer::acquire(self, &request, caller)?;
            stored = current;
            _copy_guard = Some(guard);
        } else {
            _copy_guard = None;
        }
        let observed = self
            .database
            .read(|connection| {
                if stored.native.fingerprint_version < 3 {
                    consumers::collect(connection, &stored.receipt.repository_id)
                } else {
                    consumers::collect_with_draft(
                        connection,
                        &stored.receipt.repository_id,
                        &stored.receipt.worktree_id,
                        Path::new(&stored.receipt.old_path),
                        stored.native.moves_repository_root,
                        Some(Path::new(&stored.receipt.new_path)),
                        stored.native.allow_compose_rebind,
                        stored
                            .native
                            .draft_policy(Path::new(&stored.receipt.new_path)),
                    )
                }
            })
            .map_err(db_error)?;
        consumers::assert_supported(&observed, &stored.native.consumers)?;
        let target = self.verify_relocation_target(&stored)?;
        if stored.native.copied {
            copy_transfer::pin_verified_target(&mut stored, &target)?;
        }
        let now = timestamp()?;
        stored.native.target = Some(target);
        self.database.transaction(|connection|{
            inactive_native(connection,&stored.receipt,&stored.native)?;
            if let Some(group)=&stored.native.module_group {group.observe_members(connection,&request.relocation_id,&stored.receipt.project_id,cohort::Location::Moved,&now)?;}
            connection.execute("UPDATE repository_relocations SET state='verified',verified_at=$1,native_json=$3 WHERE relocation_id=$2 AND state IN ('prepared','verified')",(&now,&request.relocation_id,encode_native(&stored.native)?))?;
            Ok(load_relocation(connection,&request.relocation_id)?.receipt)
        }).map_err(db_error)
    }

    pub(crate) fn relocate_commit(
        &self,
        request: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        let mut stored = self.relocation_reference(&request, caller)?;
        if stored.receipt.state == "committed" {
            copy_transfer::cleanup(&stored)?;
            return Ok(stored.receipt);
        }
        if stored.receipt.state == "cancelled" {
            return Err(blocked("relocation was cancelled"));
        }
        compose_rebind::require_rebound(&stored.native.consumers)?;
        consumers::require_supported_transfer(stored.native.copied, &stored.native.consumers)?;
        let _copy_guard;
        if stored.native.copied && stored.native.copy_proof.is_some() {
            let (recovered, guard) = copy_transfer::finish(self, &request, caller)?;
            stored = recovered;
            _copy_guard = Some(guard);
        } else {
            _copy_guard = None;
        }
        let observed = self
            .database
            .read(|connection| {
                if stored.native.fingerprint_version < 3 {
                    consumers::collect(connection, &stored.receipt.repository_id)
                } else {
                    consumers::collect_with_draft(
                        connection,
                        &stored.receipt.repository_id,
                        &stored.receipt.worktree_id,
                        Path::new(&stored.receipt.old_path),
                        stored.native.moves_repository_root,
                        Some(Path::new(&stored.receipt.new_path)),
                        stored.native.allow_compose_rebind,
                        stored
                            .native
                            .draft_policy(Path::new(&stored.receipt.new_path)),
                    )
                }
            })
            .map_err(db_error)?;
        consumers::assert_supported(&observed, &stored.native.consumers)?;
        let target = self.verify_relocation_target(&stored)?;
        stored.native.target = Some(target.clone());
        let copied_artifacts = if stored.native.copied {
            Some(copy_transfer::directory_rebindings(&stored)?)
        } else {
            None
        };
        let now = timestamp()?;
        if stored.native.requires_original_read_alias() {
            stored.native.verify_previous_read_alias(
                Path::new(&stored.receipt.old_path),
                Path::new(&stored.receipt.new_path),
            )?;
        } else if !crate::storage::fs::absent(Path::new(&stored.receipt.old_path))? {
            return Err(blocked("old source removal could not be verified"));
        }
        let receipt = &stored.receipt;
        let committed=self.database.transaction(|connection|{
            connection.query_row("SELECT pg_advisory_xact_lock(29162844963183719)",[],|_|Ok(()))?;
            let current=load_relocation(connection,&request.relocation_id)?;
            if current.receipt.state=="committed" {return Ok(current.receipt);}
            if !matches!(current.receipt.state.as_str(),"prepared"|"verified") {return Err(blocked("relocation is no longer pending").into());}
            inactive_native(connection,receipt,&stored.native)?;
            validate_project_destinations(connection,receipt)?;
            let new=Path::new(&receipt.new_path);let old=Path::new(&receipt.old_path);
            if stored.native.fingerprint_version>=3 {
                consumers::rebind_stopped(connection,&receipt.repository_id,&receipt.worktree_id,old,new,stored.native.moves_repository_root,&stored.native.consumers,stored.native.allow_compose_rebind,stored.native.draft_policy(new))?;
            }
            let changed=connection.execute("UPDATE worktrees SET worktree_path=$1 WHERE worktree_id=$2 AND repository_id=$3 AND worktree_path=$4",(&receipt.new_path,&receipt.worktree_id,&receipt.repository_id,&receipt.old_path))?;
            if changed!=1 {return Err(blocked("registered source path changed before relocation commit").into());}
            if stored.native.moves_repository_root {
                let changed=connection.execute("UPDATE repositories SET root_path=$1 WHERE repository_id=$2 AND root_path=$3",(&receipt.new_path,&receipt.repository_id,&receipt.old_path))?;
                if changed!=1 {return Err(blocked("registered repository root changed before relocation commit").into());}
            }
            if stored.native.requires_original_read_alias() {stored.native.verify_previous_read_alias(Path::new(&receipt.old_path),Path::new(&receipt.new_path)).map_err(DatabaseError::Domain)?;}
            rebind_native(connection,receipt,&stored.native,&target)?;
            let now_ms=OffsetDateTime::now_utc().unix_timestamp_nanos().max(0) as u64/1_000_000;
            if let Some(group)=&stored.native.module_group { group.repair_stale_artifacts(connection, now_ms)?; }
            if let Some(group)=&stored.native.module_group {group.commit_members(connection,&receipt.relocation_id,&receipt.project_id,&now,&caller.actor())?;}
            update_project_paths(connection,receipt,&now,&caller.actor())?;
            retained_history::commit(connection,receipt,&stored.native.retained_history,stored.native.owner_uid,&now,&caller.actor())?;
            if let Some((source,target))=&copied_artifacts {crate::storage::relocate_copied_source_paths(connection,old,new,&receipt.relocation_id,now_ms,source,target)?;}
            else {crate::storage::relocate_source_paths(connection,old,new,&receipt.relocation_id,now_ms)?;}
            if stored.native.terminal_origin.is_some() {
                // inactive_native verified this exact return under admission.
                // The old receipt remains committed. Only retire its active alias
                // when this path becomes the same checkout's current registration.
                connection.execute("DELETE FROM registry_path_aliases WHERE old_path=$1 AND repository_id=$2 AND worktree_id=$3",(&receipt.new_path,&receipt.repository_id,&receipt.worktree_id))?;
            }
            connection.execute("INSERT INTO registry_path_aliases(old_path,repository_id,worktree_id,new_path,relocation_id,created_at) VALUES($1,$2,$3,$4,$5,$6)",(&receipt.old_path,&receipt.repository_id,&receipt.worktree_id,&receipt.new_path,&receipt.relocation_id,&now))?;
            connection.execute("UPDATE repository_relocations SET state='committed',verified_at=coalesce(verified_at,$1),committed_at=$1,checkout_revision=checkout_revision+1,native_json=$3 WHERE relocation_id=$2",(&now,&receipt.relocation_id,encode_native(&stored.native)?))?;
            connection.execute("DELETE FROM relocation_consumers WHERE relocation_id=$1 AND state='rebound'",[&receipt.relocation_id])?;
            Ok(load_relocation(connection,&receipt.relocation_id)?.receipt)
        }).map_err(db_error)?;
        stored.receipt = committed.clone();
        copy_transfer::cleanup(&stored)?;
        Ok(committed)
    }

    pub(crate) fn relocate_cancel(
        &self,
        request: api::Reference,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        let mut stored = self.relocation_reference(&request, caller)?;
        if stored.receipt.state == "committed" {
            return Err(blocked("a committed relocation cannot be cancelled"));
        }
        if stored.receipt.state == "cancelled" {
            copy_transfer::cleanup(&stored)?;
            return Ok(stored.receipt);
        }
        let _copy_guard;
        if stored.native.copied && stored.native.copy_proof.is_some() {
            let (current, guard) = copy_transfer::acquire(self, &request, caller)?;
            stored = current;
            _copy_guard = Some(guard);
        } else {
            _copy_guard = None;
        }
        if let Some(proof) = &stored.native.copy_proof {
            copy_transfer::cancel_allowed(proof)?;
        }
        if std::fs::symlink_metadata(&stored.receipt.new_path).is_ok() {
            return Err(blocked(
                "relocation destination exists; recover or complete the move before cancellation",
            ));
        }
        if stored.native.allow_compose_rebind {
            let recovering=self.database.read(|connection|connection.query_row("SELECT EXISTS(SELECT 1 FROM relocation_consumers WHERE relocation_id=$1 AND snapshot_json->>'phase' IN('applying','rebound','restoring'))",[&request.relocation_id],|row|row.get::<_,bool>(0)).map_err(DatabaseError::from)).map_err(db_error)?;
            if recovering {
                return Err(blocked(
                    "restore the exact original stopped Compose bindings before cancelling this source relocation",
                ));
            }
        }
        let old = Path::new(&stored.receipt.old_path);
        let identity = if stored.native.fingerprint_version == project_data::VERSION {
            let identity = project_data::identity(
                old,
                &stored.native.repository_root,
                stored.native.owner_uid,
                stored.native.owner_gid,
                None,
            )?;
            if stored
                .native
                .fingerprint(old, &stored.native.repository_root, &identity)?
                != stored.receipt.fingerprint
            {
                return Err(blocked(
                    "retained project data differs from its original proof",
                ));
            }
            identity
        } else {
            native_identity(&resolve_worktree(
                old,
                Some((stored.native.owner_uid, stored.native.owner_gid)),
            )?)?
        };
        if identity != stored.native.identity {
            return Err(blocked(
                "the original source no longer matches the prepared plan",
            ));
        }
        if let Some(bind) = &stored.native.bind {
            bind.validate(
                Path::new(&stored.receipt.old_path),
                Path::new(&stored.receipt.new_path),
                false,
            )?;
        }
        if let Some(group) = &stored.native.module_group {
            group.require_bindings(cohort::Location::Original)?;
            self.database
                .read(|connection| {
                    group.assert_reservation(
                        connection,
                        &stored.receipt.relocation_id,
                        &stored.receipt.project_id,
                    )
                })
                .map_err(db_error)?;
        }
        if let Some(proof) = &stored.native.retention_receipt {
            self.database
                .read(|connection| {
                    crate::storage::evidence::expired_run::unchanged(connection, proof)
                })
                .map_err(db_error)?;
        }
        if stored.native.fingerprint_version == 8 {
            let observed = fingerprint_v3::fingerprint_terminal_retained(
                Path::new(&stored.receipt.old_path),
                &stored.native.repository_root,
                &stored.native.identity,
                (stored.native.owner_uid, stored.native.owner_gid),
                stored
                    .native
                    .retention_receipt
                    .as_ref()
                    .ok_or_else(|| blocked("retired terminal proof missing"))?,
                stored.native.preserve_idle_test_fifos,
                stored.native.linked_private_submodule.as_deref(),
            )?;
            if observed != stored.receipt.fingerprint {
                return Err(blocked(
                    "restored terminal run differs from its prepared proof",
                ));
            }
        }
        let cancelled=self.database.transaction(|connection|{
            retained_authority(connection,&stored.receipt,&stored.native)?;
            if let Some(group)=&stored.native.module_group {group.observe_members(connection,&request.relocation_id,&stored.receipt.project_id,cohort::Location::Original,&timestamp().map_err(DatabaseError::Domain)?)?;}
            let journals=connection.prepare("SELECT snapshot_json::text FROM relocation_consumers WHERE relocation_id=$1 ORDER BY deployment_id")?.query_map([&request.relocation_id],|row|row.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
            let mut native=stored.native.clone();native.compose_rebind_journals=journals.into_iter().map(|value|serde_json::from_str(&value).map_err(|_|DatabaseError::Domain(blocked("saved recovery journal is invalid")))).collect::<Result<Vec<_>,_>>()?;
            connection.execute("UPDATE repository_relocations SET native_json=$2 WHERE relocation_id=$1",(&request.relocation_id,encode_native(&native)?))?;
            connection.execute("DELETE FROM relocation_consumers WHERE relocation_id=$1",[&request.relocation_id])?;
            connection.execute("UPDATE repository_relocations SET state='cancelled' WHERE relocation_id=$1 AND state IN ('prepared','verified')",[&request.relocation_id])?;
            Ok(load_relocation(connection,&request.relocation_id)?.receipt)
        }).map_err(db_error)?;
        stored.receipt = cancelled.clone();
        copy_transfer::cleanup(&stored)?;
        Ok(cancelled)
    }
}

fn encode_native(native: &PreparedNative) -> Result<String, DatabaseError> {
    serde_json::to_string(native)
        .map_err(|_| DatabaseError::Domain(blocked("relocation proof cannot be retained")))
}

fn rebind_native(
    connection: &Connection,
    receipt: &api::Receipt,
    native: &PreparedNative,
    target: &VerifiedTarget,
) -> Result<(), DatabaseError> {
    if native.fingerprint_version == project_data::VERSION {
        // The folder has retained data but has never had a bound native Git identity.
        project_data::binding(
            connection,
            retained_history::Context {
                project: &receipt.project_id,
                repository: &receipt.repository_id,
                worktree: &receipt.worktree_id,
                old: Path::new(&receipt.old_path),
                new: Path::new(&receipt.new_path),
                physical: Path::new(&receipt.new_path),
                owner: native.owner_uid,
            },
            receipt.checkout_revision,
        )?;
        return Ok(());
    }
    if native.moves_repository_root || native.fingerprint_version < 3 {
        let changed=connection.execute("UPDATE repository_native_identities SET root_identity=$1,common_identity=$2 WHERE repository_id=$3 AND root_identity=$4 AND common_identity=$5",(&target.identity.repository_root,&target.identity.common,&receipt.repository_id,&native.identity.repository_root,&native.identity.common))?;
        if changed != 1 {
            return Err(
                blocked("registered repository native identity changed before commit").into(),
            );
        }
    } else {
        validate_native_bindings(
            connection,
            &receipt.repository_id,
            &receipt.worktree_id,
            &native.identity,
        )?;
        if target.identity.repository_root != native.identity.repository_root
            || target.identity.common != native.identity.common
        {
            return Err(blocked(
                "linked relocation changed the unaffected Git repository identity",
            )
            .into());
        }
    }
    let mut worktrees = vec![(&receipt.worktree_id, &native.identity, &target.identity)];
    for (id, _, identity) in &native.linked {
        let rebound = target
            .linked
            .iter()
            .find(|(candidate, _, _)| candidate == id)
            .map(|(_, _, identity)| identity)
            .ok_or_else(|| {
                DatabaseError::Domain(blocked("verified linked checkout identity is missing"))
            })?;
        worktrees.push((id, identity, rebound));
    }
    for (id, old, new) in worktrees {
        let changed=connection.execute("UPDATE worktree_native_identities SET root_identity=$1,git_identity=$2 WHERE worktree_id=$3 AND root_identity=$4 AND git_identity=$5",(&new.worktree_root,&new.git,id,&old.worktree_root,&old.git))?;
        if changed != 1 {
            return Err(
                blocked("registered checkout native identity changed before commit").into(),
            );
        }
    }
    Ok(())
}

fn validate_project_destinations(
    connection: &Connection,
    receipt: &api::Receipt,
) -> Result<(), DatabaseError> {
    let rows = {
        let mut query=connection.prepare("SELECT c.project_id,c.revision,EXISTS(SELECT 1 FROM project_roots r WHERE r.project_id=c.project_id AND ($3=r.absolute_path OR strpos($3,r.absolute_path||'/')=1)) FROM project_checkouts c WHERE c.worktree_id=$1 AND c.physical_repository_id=$2 ORDER BY c.project_id")?;
        query
            .query_map(
                (
                    &receipt.worktree_id,
                    &receipt.repository_id,
                    &receipt.new_path,
                ),
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, bool>(2)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
    };
    if !rows.iter().any(|(project, revision, _)| {
        project == &receipt.project_id && *revision == receipt.checkout_revision
    }) || rows.iter().any(|(_, _, inside)| !inside)
    {
        return Err(blocked("checkout revision changed or the destination is outside an owning project's declared roots").into());
    }
    Ok(())
}

fn update_project_paths(
    connection: &Connection,
    receipt: &api::Receipt,
    now: &str,
    actor: &str,
) -> Result<(), DatabaseError> {
    let rows = {
        let mut query=connection.prepare("SELECT project_id,record_json,revision FROM project_checkouts WHERE worktree_id=$1 AND physical_repository_id=$2 AND absolute_path=$3 ORDER BY project_id")?;
        query
            .query_map(
                (
                    &receipt.worktree_id,
                    &receipt.repository_id,
                    &receipt.old_path,
                ),
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
    };
    if !rows.iter().any(|(project, _, revision)| {
        project == &receipt.project_id && *revision == receipt.checkout_revision
    }) {
        return Err(blocked("project checkout revision changed before relocation commit").into());
    }
    for (project, document, revision) in rows {
        let roots = {
            let mut query=connection.prepare("SELECT absolute_path,kind FROM project_roots WHERE project_id=$1 ORDER BY length(absolute_path) DESC")?;
            query
                .query_map([&project], |row| {
                    Ok((
                        PathBuf::from(row.get::<_, String>(0)?),
                        row.get::<_, String>(1)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let (root, kind) = roots
            .into_iter()
            .find(|(root, _)| Path::new(&receipt.new_path).starts_with(root))
            .ok_or_else(|| {
                DatabaseError::Domain(blocked(
                    "destination is outside another owning project's declared roots",
                ))
            })?;
        let mut value: serde_json::Value = serde_json::from_str(&document)
            .map_err(|_| DatabaseError::Domain(blocked("project checkout cache is invalid")))?;
        value["relative_path"] = Path::new(&receipt.new_path)
            .strip_prefix(&root)
            .map_err(|_| DatabaseError::Domain(blocked("destination root changed")))?
            .to_string_lossy()
            .into_owned()
            .into();
        value["root_kind"] = kind.into();
        value["revision"] = (revision + 1).into();
        if value
            .get("absolute_path")
            .is_some_and(|value| !value.is_null())
        {
            value["absolute_path"] = receipt.new_path.clone().into();
        }
        connection.execute("UPDATE project_checkouts SET absolute_path=$1,revision=revision+1,record_json=$2,updated_at=$3,updated_by=$4 WHERE project_id=$5 AND worktree_id=$6",(&receipt.new_path,serde_json::to_string(&value).map_err(|_|DatabaseError::Domain(blocked("project checkout cache cannot be retained")))?,now,actor,&project,&receipt.worktree_id))?;
        connection.execute("UPDATE projects SET revision=revision+1,refreshed_at=NULL,updated_at=$1,updated_by=$2 WHERE project_id=$3",(now,actor,&project))?;
        connection.execute("INSERT INTO project_events(project_id,physical_repository_id,target_id,kind,summary,actor,at) VALUES($1,$2,$3,'checkout.relocated','Checkout moved with its identity and history preserved',$4,$5)",(&project,&receipt.repository_id,&receipt.worktree_id,actor,now))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn relocation_fingerprint(
    source: &Path,
    repository_root: &Path,
    native: &NativeIdentity,
    version: u32,
    execution_owner: (u32, u32),
) -> Result<String, ProtocolError> {
    if version == 3 {
        return fingerprint_v3::fingerprint(source, repository_root, native, execution_owner);
    }
    if version == 5 {
        return fingerprint_v3::fingerprint_contained(
            source,
            repository_root,
            native,
            execution_owner,
        );
    }
    if version == 6 {
        return fingerprint_v3::fingerprint_terminal(
            source,
            repository_root,
            native,
            execution_owner,
            None,
        );
    }
    if version > 3 {
        return Err(blocked(
            "stored relocation fingerprint version is unsupported",
        ));
    }
    // The v1/v2 traversal, encoding and bounds below remain unchanged so an
    // already prepared receipt can never acquire the semantics of v3.
    use rustix::fs::{self as unix, AtFlags, Dir, Mode, OFlags};
    use std::fs::File;
    struct Budget {
        entries: u64,
        bytes: u64,
        deadline: Instant,
    }
    struct Tree<'a> {
        device: u64,
        git: bool,
        repair_pointer: &'a Path,
    }
    fn names(directory: &File) -> Result<Vec<OsString>, ProtocolError> {
        let mut result = Vec::new();
        let mut entries = Dir::read_from(directory)
            .map_err(|_| blocked("relocation directory cannot be read"))?;
        for entry in &mut entries {
            let entry = entry.map_err(|_| blocked("relocation directory changed during review"))?;
            let bytes = entry.file_name().to_bytes();
            if bytes != b"." && bytes != b".." {
                result.push(OsString::from_vec(bytes.to_vec()));
            }
            if result.len() > 1_000_000 {
                return Err(blocked(
                    "relocation file-count bound exceeded; no plan was accepted",
                ));
            }
        }
        result.sort();
        Ok(result)
    }
    fn walk(
        directory: &File,
        relative: &Path,
        tree: &Tree<'_>,
        digest: &mut Sha256,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<(), ProtocolError> {
        if depth > 128 || Instant::now() > budget.deadline {
            return Err(blocked(
                "relocation fingerprint reached its traversal deadline or depth limit",
            ));
        }
        let entries = names(directory)?;
        for name in &entries {
            budget.entries += 1;
            if budget.entries > 1_000_000 {
                return Err(blocked(
                    "relocation file-count bound exceeded; no plan was accepted",
                ));
            }
            let child = relative.join(name);
            if !tree.git && child == Path::new(".git") {
                continue;
            }
            if !tree.git && name == ".git" {
                return Err(blocked(
                    "nested Git repositories require separate reviewed relocation",
                ));
            }
            if tree.git && name.as_bytes().ends_with(b".lock") {
                return Err(blocked("a Git lock still uses this repository"));
            }
            let before = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("relocation contents changed during review"))?;
            if before.st_dev != tree.device {
                return Err(blocked(
                    "relocation tree contains another mounted filesystem",
                ));
            }
            let encoded = child.as_os_str().as_bytes();
            digest.update((encoded.len() as u64).to_be_bytes());
            digest.update(encoded);
            digest.update(before.st_mode.to_be_bytes());
            digest.update(before.st_uid.to_be_bytes());
            digest.update(before.st_gid.to_be_bytes());
            // Git's one exact backpointer changes after worktree move/repair.
            // Its replacement is validated by native Git identities and paths.
            if tree.git
                && !tree.repair_pointer.as_os_str().is_empty()
                && child == tree.repair_pointer
            {
                continue;
            }
            match unix::FileType::from_raw_mode(before.st_mode) {
                unix::FileType::Directory => {
                    let file = File::from(
                        unix::openat2(
                            directory,
                            name,
                            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                            Mode::empty(),
                            unix::ResolveFlags::BENEATH
                                | unix::ResolveFlags::NO_SYMLINKS
                                | unix::ResolveFlags::NO_XDEV,
                        )
                        .map_err(|_| blocked("relocation directory identity changed"))?,
                    );
                    let metadata = file
                        .metadata()
                        .map_err(|_| blocked("relocation metadata unavailable"))?;
                    if (metadata.dev(), metadata.ino()) != (before.st_dev, before.st_ino) {
                        return Err(blocked("relocation directory identity changed"));
                    }
                    walk(&file, &child, tree, digest, budget, depth + 1)?;
                }
                unix::FileType::RegularFile => {
                    let mut file = File::from(
                        unix::openat(
                            directory,
                            name,
                            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                            Mode::empty(),
                        )
                        .map_err(|_| blocked("relocation file identity changed"))?,
                    );
                    let metadata = file
                        .metadata()
                        .map_err(|_| blocked("relocation metadata unavailable"))?;
                    if !metadata.is_file()
                        || (metadata.dev(), metadata.ino()) != (before.st_dev, before.st_ino)
                    {
                        return Err(blocked("relocation file identity changed"));
                    }
                    digest.update(metadata.len().to_be_bytes());
                    let mut buffer = [0_u8; 64 * 1024];
                    loop {
                        if Instant::now() > budget.deadline {
                            return Err(blocked("relocation fingerprint reached its deadline"));
                        }
                        let count = file
                            .read(&mut buffer)
                            .map_err(|_| blocked("relocation source file cannot be read"))?;
                        if count == 0 {
                            break;
                        }
                        budget.bytes += count as u64;
                        if budget.bytes > 2 * 1024 * 1024 * 1024 {
                            return Err(blocked(
                                "relocation fingerprint exceeds the two-GiB review bound; use a separately reviewed migration workflow",
                            ));
                        }
                        digest.update(&buffer[..count]);
                    }
                    let after = file
                        .metadata()
                        .map_err(|_| blocked("relocation source file changed"))?;
                    if (
                        metadata.len(),
                        metadata.mtime(),
                        metadata.mtime_nsec(),
                        metadata.ctime(),
                        metadata.ctime_nsec(),
                    ) != (
                        after.len(),
                        after.mtime(),
                        after.mtime_nsec(),
                        after.ctime(),
                        after.ctime_nsec(),
                    ) {
                        return Err(blocked("relocation source file changed during review"));
                    }
                }
                unix::FileType::Symlink => {
                    let target = unix::readlinkat(directory, name, Vec::new())
                        .map_err(|_| blocked("relocation symlink changed"))?;
                    digest.update((target.as_bytes().len() as u64).to_be_bytes());
                    digest.update(target.as_bytes());
                }
                _ => {
                    return Err(blocked(
                        "relocation source contains a socket, pipe, device or another live special file",
                    ));
                }
            }
            let after = unix::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| blocked("relocation contents changed during review"))?;
            if (
                before.st_dev,
                before.st_ino,
                before.st_mode,
                before.st_size,
                before.st_mtime,
                before.st_mtime_nsec,
                before.st_ctime,
                before.st_ctime_nsec,
            ) != (
                after.st_dev,
                after.st_ino,
                after.st_mode,
                after.st_size,
                after.st_mtime,
                after.st_mtime_nsec,
                after.st_ctime,
                after.st_ctime_nsec,
            ) {
                return Err(blocked("relocation contents changed during review"));
            }
        }
        if names(directory)? != entries {
            return Err(blocked(
                "relocation directory entries changed during review",
            ));
        }
        Ok(())
    }
    let source = crate::storage::fs::open_directory(source)?;
    let git = crate::storage::fs::open_directory(&repository_root.join(".git"))?;
    let source_device = source
        .metadata()
        .map_err(|_| blocked("relocation source metadata unavailable"))?
        .dev();
    let git_device = git
        .metadata()
        .map_err(|_| blocked("Git common metadata unavailable"))?
        .dev();
    let mut digest = Sha256::new();
    digest.update(b"dc2-inode-preserving-relocation-v1\0");
    if version >= 2 {
        for directory in [&source, &git] {
            let metadata = directory
                .metadata()
                .map_err(|_| blocked("relocation root metadata unavailable"))?;
            digest.update(metadata.mode().to_be_bytes());
            digest.update(metadata.uid().to_be_bytes());
            digest.update(metadata.gid().to_be_bytes());
        }
    }
    let mut budget = Budget {
        entries: 0,
        bytes: 0,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    walk(
        &source,
        Path::new(""),
        &Tree {
            device: source_device,
            git: false,
            repair_pointer: Path::new(""),
        },
        &mut digest,
        &mut budget,
        0,
    )?;
    digest.update(b"\0git-common\0");
    let pointer = if native.git_relative.is_empty() {
        PathBuf::new()
    } else {
        Path::new(&native.git_relative).join("gitdir")
    };
    walk(
        &git,
        Path::new(""),
        &Tree {
            device: git_device,
            git: true,
            repair_pointer: &pointer,
        },
        &mut digest,
        &mut budget,
        0,
    )?;
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(not(target_os = "linux"))]
fn relocation_fingerprint(
    _: &Path,
    _: &Path,
    _: &NativeIdentity,
    _: u32,
    _: (u32, u32),
) -> Result<String, ProtocolError> {
    Err(blocked(
        "verified relocation is unavailable on this platform",
    ))
}

#[cfg(test)]
mod tests;

fn lower_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(target_os = "linux")]
mod fingerprint_v3;
#[cfg(target_os = "linux")]
pub(super) mod terminal_ipc;

pub(crate) fn preserved_volume_fingerprint(path: &Path) -> Result<String, ProtocolError> {
    mounted::volume_payload(path)
}

#[cfg(target_os = "linux")]
pub(crate) fn preserved_payload_fingerprint(path: &Path) -> Result<String, ProtocolError> {
    fingerprint_v3::payload(path)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn preserved_payload_fingerprint(_: &Path) -> Result<String, ProtocolError> {
    Err(blocked(
        "verified bind-payload preservation is unavailable on this platform",
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod fingerprint_tests;

// Other Unix clients keep their existing unavailable-native-relocation
// behavior. The new retained-run profile cannot introduce Linux-only symbol
// references into those builds.
#[cfg(not(target_os = "linux"))]
mod terminal_ipc {
    use super::*;
    pub(super) fn assert_retained_run_absent(_: &Path, _: &str) -> Result<(), ProtocolError> {
        Err(blocked(
            "retained terminal IPC is unavailable on this platform",
        ))
    }
}

#[cfg(not(target_os = "linux"))]
mod fingerprint_v3 {
    use super::*;
    pub(super) fn discover_module_group(
        _: &Path,
        _: (u32, u32),
    ) -> Result<Vec<cohort::DiscoveredModule>, ProtocolError> {
        Err(blocked("module group inspection requires Linux"))
    }
    pub(super) fn fingerprint_cohort(
        _: &Path,
        _: &cohort::Plan,
        _: (u32, u32),
    ) -> Result<String, ProtocolError> {
        Err(blocked("module group relocation requires Linux"))
    }
    pub(super) fn ordinary_history(_: &Path, _: u32) -> Result<String, ProtocolError> {
        Err(blocked(
            "retained checkout history inspection requires Linux",
        ))
    }
    pub(super) fn validate_fixture_owner(
        _: &Path,
        _: (u32, u32),
        _: &api::TerminalGitFixtures,
    ) -> Result<(), ProtocolError> {
        Err(blocked("terminal fixture inspection requires Linux"))
    }
    pub(super) fn fingerprint_fixtures(
        _: &Path,
        _: &Path,
        _: &NativeIdentity,
        _: (u32, u32),
        _: &api::TerminalGitFixtures,
    ) -> Result<String, ProtocolError> {
        Err(blocked("terminal fixture inspection requires Linux"))
    }
    pub(super) fn fingerprint_manifest(
        _: &Path,
        _: &Path,
        _: &NativeIdentity,
        _: (u32, u32),
        _: &Path,
        _: &api::RetainedGitInputManifest,
    ) -> Result<String, ProtocolError> {
        Err(blocked("retained Git input manifests require Linux"))
    }
    pub(super) fn fingerprint_private_module(
        _: &Path,
        _: &Path,
        _: &NativeIdentity,
        _: (u32, u32),
        _: u32,
        _: &str,
        _: Option<&terminal_lineage::Origin>,
    ) -> Result<String, ProtocolError> {
        Err(blocked("private module source relocation requires Linux"))
    }
    pub(super) fn fingerprint_terminal_retained(
        _: &Path,
        _: &Path,
        _: &NativeIdentity,
        _: (u32, u32),
        _: &crate::storage::evidence::expired_run::Proof,
        _: bool,
        _: Option<&str>,
    ) -> Result<String, ProtocolError> {
        Err(blocked(
            "retained terminal IPC is unavailable on this platform",
        ))
    }
}
