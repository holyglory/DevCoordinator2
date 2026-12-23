//! An uninspected historic registry row can retain only ordinary terminal test
//! data after its Git checkout has gone. A parent rename preserves that data;
//! it must never adopt the row as a current native Git checkout.
use super::*;
use rustix::fs::{self as unix, Dir, Mode, OFlags};
use std::fs::File;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct History {
    pub worktree_id: String,
    pub path: PathBuf,
    pub revision: u64,
    pub directory_identity: String,
    pub registry_fingerprint: String,
    pub payload_fingerprint: String,
}

#[derive(Clone, Copy)]
pub(super) struct Context<'a> {
    pub project: &'a str,
    pub repository: &'a str,
    pub worktree: &'a str,
    pub old: &'a Path,
    pub new: &'a Path,
    pub physical: &'a Path,
    pub owner: u32,
}

fn failed() -> ProtocolError {
    blocked(
        "nested registered data is not verified terminal checkout history; preserve its separate identity",
    )
}

fn stage(error: DatabaseError, id: &str, phase: &str) -> DatabaseError {
    match error {
        DatabaseError::Domain(error) => {
            DatabaseError::Domain(error.with_detail(
                serde_json::json!({"worktree_id":id,"history_phase":phase}).to_string(),
            ))
        }
        other => other,
    }
}

fn names(directory: &File) -> Result<Vec<std::ffi::OsString>, ProtocolError> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory).map_err(|_| failed())? {
        let entry = entry.map_err(|_| failed())?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(std::ffi::OsString::from_vec(name.to_bytes().to_vec()));
        }
        if names.len() > 4096 {
            return Err(failed());
        }
    }
    names.sort();
    Ok(names)
}

fn read(directory: &File, name: &str) -> Result<Vec<u8>, ProtocolError> {
    let mut file = File::from(
        unix::openat(
            directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| failed())?,
    );
    let before = file.metadata().map_err(|_| failed())?;
    if !before.is_file() || before.len() > 2 * 1024 * 1024 {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    let after = file.metadata().map_err(|_| failed())?;
    if bytes.len() as u64 != before.len()
        || (
            before.dev(),
            before.ino(),
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (
            after.dev(),
            after.ino(),
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        )
    {
        return Err(failed());
    }
    Ok(bytes)
}

fn digest(value: &serde_json::Value) -> String {
    lower_hex(&Sha256::digest(
        serde_json::to_vec(value).expect("JSON is serializable"),
    ))
}

pub(super) fn registry(
    connection: &Connection,
    context: Context<'_>,
    id: &str,
    path: &Path,
) -> Result<(u64, String), DatabaseError> {
    let destination = context.new.join(
        path.strip_prefix(context.old)
            .map_err(|_| DatabaseError::Domain(failed()))?,
    );
    let destination_claimed:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM worktrees WHERE worktree_id<>$1 AND worktree_path=$2 UNION ALL SELECT 1 FROM project_checkouts WHERE worktree_id<>$1 AND absolute_path=$2 UNION ALL SELECT 1 FROM registry_path_aliases WHERE worktree_id<>$1 AND (old_path=$2 OR new_path=$2))",(id,destination.to_string_lossy().into_owned()),|row|row.get(0))?;
    if destination_claimed {
        return Err(failed().into());
    }
    let native: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM worktree_native_identities WHERE worktree_id=$1)",
        [id],
        |row| row.get(0),
    )?;
    if native {
        return Err(failed().into());
    }
    let rows=connection.prepare("SELECT project_id,physical_repository_id,absolute_path,role,protected_role,branch_id,branch_name,head,dirty,exists_on_disk,owner,task_id,revision,record_json FROM project_checkouts WHERE worktree_id=$1 ORDER BY project_id")?.query_map([id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,Option<String>>(5)?,row.get::<_,Option<String>>(6)?,row.get::<_,Option<String>>(7)?,row.get::<_,Option<bool>>(8)?,row.get::<_,Option<bool>>(9)?,row.get::<_,Option<String>>(10)?,row.get::<_,Option<String>>(11)?,row.get::<_,u64>(12)?,row.get::<_,String>(13)?)))?.collect::<Result<Vec<_>,_>>()?;
    let [
        (
            project,
            repository,
            recorded,
            role,
            protected,
            branch,
            branch_name,
            head,
            dirty,
            exists,
            owner,
            task,
            revision,
            document,
        ),
    ] = rows.as_slice()
    else {
        return Err(failed().into());
    };
    if project != context.project
        || repository != context.repository
        || Path::new(recorded) != path
        || role != "worktree"
        || protected.is_some()
        || branch.is_some()
        || branch_name.is_some()
        || head.is_some()
        || dirty.is_some()
        || exists.is_some()
        || owner.is_some()
        || task.is_some()
    {
        return Err(failed().into());
    }
    let cached: devcoordinator2_api::project::Checkout =
        serde_json::from_str(document).map_err(|_| DatabaseError::Domain(failed()))?;
    if cached.worktree_id != id
        || cached.role != "worktree"
        || cached.owner.is_some()
        || cached.task_id.is_some()
        || cached.immutable_generation
        || !cached.deployment_references.is_empty()
        || cached.head.is_some()
        || cached.dirty.is_some()
        || cached.exists.is_some()
    {
        return Err(failed().into());
    }
    let protected:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM deployments WHERE worktree_id=$1 UNION ALL SELECT 1 FROM generation_source_origins WHERE worktree_id=$1 UNION ALL SELECT 1 FROM project_sources WHERE primary_checkout_id=$1 UNION ALL SELECT 1 FROM project_roots WHERE absolute_path=$2 OR strpos(absolute_path,$2||'/')=1 UNION ALL SELECT 1 FROM registry_path_aliases WHERE worktree_id<>$1 AND (old_path=$2 OR new_path=$2))",(id,path.to_string_lossy().into_owned()),|row|row.get(0))?;
    if protected {
        return Err(failed().into());
    }
    let observations = connection
        .prepare("SELECT evidence_json FROM observed_deployments WHERE repository_id=$1")?
        .query_map([context.repository], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for observation in observations {
        let value: serde_json::Value =
            serde_json::from_str(&observation).map_err(|_| DatabaseError::Domain(failed()))?;
        if consumers::value_bound(&value, path) {
            return Err(failed().into());
        }
    }
    Ok((
        *revision,
        digest(&serde_json::json!([
            project,
            repository,
            recorded,
            role,
            protected,
            branch,
            branch_name,
            head,
            dirty,
            exists,
            owner,
            task,
            revision,
            serde_json::from_str::<serde_json::Value>(document)
                .map_err(|_| DatabaseError::Domain(failed()))?
        ])),
    ))
}

fn terminal(
    connection: &Connection,
    id: &str,
    logical: &Path,
    physical: &Path,
    owner: u32,
) -> Result<(), DatabaseError> {
    let root = crate::storage::fs::open_directory(physical).map_err(DatabaseError::Domain)?;
    if names(&root).map_err(DatabaseError::Domain)? != [std::ffi::OsString::from(".devcoordinator")]
    {
        return Err(failed().into());
    }
    let coordinator = crate::storage::fs::open_directory(&physical.join(".devcoordinator"))
        .map_err(DatabaseError::Domain)?;
    if names(&coordinator).map_err(DatabaseError::Domain)? != [std::ffi::OsString::from("test")] {
        return Err(failed().into());
    }
    let test = crate::storage::fs::open_directory(&physical.join(".devcoordinator/test"))
        .map_err(DatabaseError::Domain)?;
    let allowed = ["current", "history.json", "evidence.json"];
    if names(&test)
        .map_err(DatabaseError::Domain)?
        .iter()
        .any(|name| !allowed.iter().any(|allowed| name == allowed))
    {
        return Err(failed().into());
    }
    let store = crate::test_state::TestRunStore;
    let summary = store
        .read_current_summary(physical)
        .map_err(|_| DatabaseError::Domain(failed()))?
        .ok_or_else(|| DatabaseError::Domain(failed()))?;
    if summary.status == devcoordinator2_api::results::TestStatus::Running
        || summary.finished_at.is_none()
        || summary.execution_uid.unwrap_or(summary.caller_uid) != owner
        || owner == 0
    {
        return Err(failed().into());
    }
    let current = store
        .open_current(physical)
        .map_err(|_| DatabaseError::Domain(failed()))?
        .ok_or_else(|| DatabaseError::Domain(failed()))?;
    let plan = devcoordinator2_executor_protocol::ExecutionPlan::from_json(
        &read(&current, "check-plan.json").map_err(DatabaseError::Domain)?,
    )
    .map_err(|_| DatabaseError::Domain(failed()))?;
    let report = store
        .read_report(&current)
        .map_err(|_| DatabaseError::Domain(failed()))?
        .ok_or_else(|| DatabaseError::Domain(failed()))?;
    let plan_root = Path::new(&plan.worktree_root);
    let original = if plan_root == logical {
        true
    } else {
        connection.query_row("SELECT EXISTS(SELECT 1 FROM registry_path_aliases WHERE worktree_id=$1 AND old_path=$2)",(id,&plan.worktree_root),|row|row.get::<_,bool>(0))?
    };
    if !original
        || plan.current_dir
            != plan_root
                .join(".devcoordinator/test/current")
                .to_string_lossy()
        || !crate::test_state::terminal_report::matches(&plan, &summary, &report)
        || serde_json::to_value(report.status).ok() != serde_json::to_value(&summary.status).ok()
    {
        return Err(failed().into());
    }
    let history = store
        .read_history(physical)
        .map_err(|_| DatabaseError::Domain(failed()))?;
    let evidence = store
        .find_evidence(physical, &summary.run_id)
        .map_err(|_| DatabaseError::Domain(failed()))?
        .ok_or_else(|| DatabaseError::Domain(failed()))?;
    let mut records = history.iter().filter(|row| row.run_id == summary.run_id);
    if !records.next().is_some_and(|run| {
        run.test == summary.test
            && run.supervised_input_id == summary.supervised_input_id
            && run.status == summary.status
            && run.started_at == summary.started_at
            && run.finished_at == summary.finished_at
    }) || records.next().is_some()
        || !crate::test_state::terminal_report::receipt_matches(&evidence, &summary, &report)
    {
        return Err(failed().into());
    }
    for name in ["containers.json", "container-lifecycle.json"] {
        let records: serde_json::Value =
            serde_json::from_slice(&read(&current, name).map_err(DatabaseError::Domain)?)
                .map_err(|_| DatabaseError::Domain(failed()))?;
        if !records.as_array().is_some_and(Vec::is_empty) {
            return Err(failed().into());
        }
    }
    Ok(())
}

fn rows(
    connection: &Connection,
    context: Context<'_>,
) -> Result<Vec<(String, PathBuf)>, DatabaseError> {
    connection.prepare("SELECT worktree_id,worktree_path FROM worktrees WHERE repository_id=$1 AND worktree_id<>$2 AND strpos(worktree_path,$3||'/')=1 ORDER BY worktree_id")?.query_map((context.repository,context.worktree,context.old.to_string_lossy().into_owned()),|row|Ok((row.get(0)?,PathBuf::from(row.get::<_,String>(1)?))))?.collect::<Result<Vec<_>,_>>().map_err(DatabaseError::from)
}

#[cfg(not(target_os = "linux"))]
fn administration(_: Context<'_>, _: &[History]) -> Result<(), DatabaseError> {
    Err(blocked("retained checkout administration inspection requires Linux").into())
}

#[cfg(target_os = "linux")]
fn administration(context: Context<'_>, history: &[History]) -> Result<(), DatabaseError> {
    use rustix::fs::{AtFlags, FileType};

    if history.is_empty() {
        return Ok(());
    }
    let root = crate::storage::fs::open_directory(&context.physical.join(".git"))
        .map_err(DatabaseError::Domain)?;
    let metadata = match unix::statat(&root, "worktrees", AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Ok(metadata) => metadata,
        Err(_) => return Err(failed().into()),
    };
    if FileType::from_raw_mode(metadata.st_mode) != FileType::Directory {
        return Err(failed().into());
    }
    let inventory = File::from(
        unix::openat2(
            &root,
            "worktrees",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            unix::ResolveFlags::BENEATH
                | unix::ResolveFlags::NO_SYMLINKS
                | unix::ResolveFlags::NO_XDEV,
        )
        .map_err(|_| DatabaseError::Domain(failed()))?,
    );
    for name in names(&inventory).map_err(DatabaseError::Domain)? {
        let directory = File::from(
            unix::openat2(
                &inventory,
                &name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                unix::ResolveFlags::BENEATH
                    | unix::ResolveFlags::NO_SYMLINKS
                    | unix::ResolveFlags::NO_XDEV,
            )
            .map_err(|_| DatabaseError::Domain(failed()))?,
        );
        let bytes = read(&directory, "gitdir").map_err(DatabaseError::Domain)?;
        if bytes.len() > 4096 {
            return Err(failed().into());
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DatabaseError::Domain(failed()))?
            .trim_end_matches('\n');
        let path = Path::new(text);
        if !path.is_absolute()
            || path.file_name() != Some(std::ffi::OsStr::new(".git"))
            || text.contains(['\n', '\r', '\0'])
        {
            return Err(failed().into());
        }
        let target = path
            .parent()
            .ok_or_else(|| DatabaseError::Domain(failed()))?;
        for retained in history {
            let physical = context.physical.join(
                retained
                    .path
                    .strip_prefix(context.old)
                    .map_err(|_| DatabaseError::Domain(failed()))?,
            );
            if target == retained.path
                || target == physical
                || target.canonicalize().ok().as_deref() == Some(physical.as_path())
            {
                return Err(failed().into());
            }
        }
    }
    Ok(())
}

pub(super) fn collect(
    connection: &Connection,
    context: Context<'_>,
    native_members: Option<&[PathBuf]>,
) -> Result<Vec<History>, DatabaseError> {
    let mut result = Vec::new();
    for (id, path) in rows(connection, context)? {
        let relative = path
            .strip_prefix(context.old)
            .map_err(|_| DatabaseError::Domain(failed()))?;
        let physical = context.physical.join(relative);
        if crate::storage::fs::absent(&physical).map_err(DatabaseError::Domain)? {
            continue;
        }
        if native_members.is_some_and(|members| members.contains(&path)) {
            return Err(failed().into());
        }
        let (revision, registry_fingerprint) = registry(connection, context, &id, &path)
            .map_err(|error| stage(error, &id, "registry"))?;
        terminal(connection, &id, &path, &physical, context.owner)
            .map_err(|error| stage(error, &id, "terminal_evidence"))?;
        result.push(History {
            worktree_id: id.clone(),
            path,
            revision,
            directory_identity: directory_identity(&physical).map_err(DatabaseError::Domain)?,
            registry_fingerprint,
            payload_fingerprint: super::fingerprint_v3::ordinary_history(&physical, context.owner)
                .map_err(DatabaseError::Domain)
                .map_err(|error| stage(error, &id, "content_identity"))?,
        });
    }
    administration(context, &result)?;
    Ok(result)
}

pub(super) fn unchanged(
    connection: &Connection,
    context: Context<'_>,
    expected: &[History],
) -> Result<(), DatabaseError> {
    if collect(connection, context, None)? != expected {
        return Err(blocked(
            "retained checkout history identity or interests changed after preparation",
        )
        .into());
    }
    Ok(())
}

pub(super) fn commit(
    connection: &Connection,
    receipt: &api::Receipt,
    history: &[History],
    owner: u32,
    now: &str,
    actor: &str,
) -> Result<(), DatabaseError> {
    for retained in history {
        let revision:Option<u64>=connection.query_row("SELECT revision FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2 FOR UPDATE",(&receipt.project_id,&retained.worktree_id),|row|row.get(0)).optional()?;
        if revision != Some(retained.revision) {
            return Err(failed().into());
        }
        let context = Context {
            project: &receipt.project_id,
            repository: &receipt.repository_id,
            worktree: &receipt.worktree_id,
            old: Path::new(&receipt.old_path),
            new: Path::new(&receipt.new_path),
            physical: Path::new(&receipt.new_path),
            owner,
        };
        if registry(connection, context, &retained.worktree_id, &retained.path)?.1
            != retained.registry_fingerprint
        {
            return Err(failed().into());
        }
        let new = Path::new(&receipt.new_path).join(
            retained
                .path
                .strip_prefix(&receipt.old_path)
                .map_err(|_| DatabaseError::Domain(failed()))?,
        );
        let changed=connection.execute("UPDATE worktrees SET worktree_path=$1 WHERE worktree_id=$2 AND repository_id=$3 AND worktree_path=$4",(new.to_string_lossy().into_owned(),&retained.worktree_id,&receipt.repository_id,retained.path.to_string_lossy().into_owned()))?;
        if changed != 1 {
            return Err(failed().into());
        }
        let mut path_receipt = receipt.clone();
        path_receipt.worktree_id = retained.worktree_id.clone();
        path_receipt.old_path = retained.path.to_string_lossy().into_owned();
        path_receipt.new_path = new.to_string_lossy().into_owned();
        path_receipt.checkout_revision = retained.revision;
        update_project_paths(connection, &path_receipt, now, actor)?;
        connection.execute("INSERT INTO registry_path_aliases(old_path,repository_id,worktree_id,new_path,relocation_id,created_at) VALUES($1,$2,$3,$4,$5,$6)",(&path_receipt.old_path,&receipt.repository_id,&retained.worktree_id,&path_receipt.new_path,&receipt.relocation_id,now))?;
    }
    Ok(())
}
