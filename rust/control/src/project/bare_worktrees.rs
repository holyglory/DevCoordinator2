//! Explicit observations of linked worktrees with no non-bare primary.
//! These records do not enter execution, branch or cleanup registries.
use super::*;
use crate::repository::{
    WORKTREE_LIST_OUTPUT_LIMIT, relocation::directory_identity, run_git_arguments_complete,
};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MAX_OBSERVATIONS: usize = 16;
const MAX_RECORD_BYTES: usize = 48 * 1024;
const REFRESH_WINDOW: Duration = Duration::from_secs(3);
const RECHECK_RESERVE: Duration = Duration::from_millis(500);
const SCAN_SLICE: Duration = Duration::from_millis(50);
const ENTRIES_PER_SLICE: usize = 1_000;
const MAX_SLICES: usize = 100_000 / ENTRIES_PER_SLICE;
const STALE: &str = "The bare store or linked checkout could not be verified. Preserve the copy and check its owner, both Git pointers and the original lookup path before refreshing.";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Binding {
    uid: u32,
    checkout: String,
    common: String,
    private: String,
}
#[derive(Clone)]
pub(super) struct Observed {
    binding: Binding,
    row: api::BareWorktree,
}

fn stale() -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, STALE)
}

fn valid_path(path: &str) -> bool {
    Path::new(path).is_absolute()
        && path.len() <= 4096
        && !path.chars().any(char::is_control)
        && Path::new(path).components().all(|c| {
            matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
}

fn owned_directory(path: &Path, uid: u32) -> Result<String, ProtocolError> {
    let identity = directory_identity(path).map_err(|_| stale())?;
    if std::fs::symlink_metadata(path).map_err(|_| stale())?.uid() != uid {
        return Err(stale());
    }
    Ok(identity)
}

fn pointer(file: &Path, prefix: &str, target: &Path, uid: u32) -> Result<(), ProtocolError> {
    let input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(file)
        .map_err(|_| stale())?;
    let meta = input.metadata().map_err(|_| stale())?;
    if !meta.is_file() || meta.uid() != uid || meta.len() > 8192 {
        return Err(stale());
    }
    let mut content = String::new();
    input
        .take(8193)
        .read_to_string(&mut content)
        .map_err(|_| stale())?;
    let path = content
        .strip_suffix('\n')
        .unwrap_or(&content)
        .strip_prefix(prefix)
        .ok_or_else(stale)?;
    if path.is_empty()
        || content.len() > 8192
        || path.chars().any(char::is_control)
        || file
            .parent()
            .ok_or_else(stale)?
            .join(path)
            .canonicalize()
            .ok()
            .as_deref()
            != Some(target)
    {
        return Err(stale());
    }
    Ok(())
}

// Each scan is optional and keeps its open directory handles across slices.
// Alternate the two so one slow directory cannot spend the other's entire
// budget. Publish only completed measurements, never a partial byte count.
fn measure(checkout: &Path, store: Option<&Path>, until: Instant) -> [Option<u64>; 2] {
    let mut scans = [Some(checkout), store].map(|path| {
        path.filter(|_| Instant::now() < until)
            .and_then(|path| crate::storage::fs::MeasurementCursor::new(path).ok())
    });
    let mut sizes = [None; 2];
    for _ in 0..MAX_SLICES {
        for (scan, size) in scans.iter_mut().zip(&mut sizes) {
            let Some(cursor) = scan else { continue };
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return sizes;
            }
            match cursor.step(ENTRIES_PER_SLICE, left.min(SCAN_SLICE)) {
                Ok(None) => continue,
                Ok(Some(measured)) => *size = Some(measured.bytes),
                Err(_) => {}
            }
            *scan = None;
        }
        if scans.iter().all(Option::is_none) {
            break;
        }
    }
    sizes
}

fn observe(
    input: &api::BareWorktreeInput,
    roots: &[api::RootInput],
    uid: u32,
    previous: Option<&Binding>,
    deadline: Instant,
    pending: u32,
) -> Result<Observed, ProtocolError> {
    let path = Path::new(&input.path);
    if uid == 0
        || !valid_path(&input.path)
        || !roots.iter().any(|r| path.starts_with(&r.path))
        || input.original_path.as_ref().is_some_and(|p| !valid_path(p))
    {
        return Err(stale());
    }
    let original = input
        .original_path
        .as_deref()
        .map(Path::new)
        .unwrap_or(path);
    let checkout = owned_directory(path, uid)?;
    if previous.is_some_and(|binding| binding.uid != uid || binding.checkout != checkout)
        || original.canonicalize().ok().as_deref() != Some(path)
    {
        return Err(stale());
    }
    let gid = crate::systemd::primary_gid(uid).map_err(|_| stale())?;
    let git = |args: &[&str]| -> Result<String, ProtocolError> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(stale)?;
        let result = run_git_arguments_complete(
            path,
            Some((uid, gid)),
            args,
            remaining,
            WORKTREE_LIST_OUTPUT_LIMIT,
        )
        .map_err(|_| stale())?;
        if !result.status.success() {
            return Err(stale());
        }
        String::from_utf8(result.stdout).map_err(|_| stale())
    };
    let locate = || -> Result<(PathBuf, PathBuf), ProtocolError> {
        let paths = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ])?;
        let lines = paths.lines().collect::<Vec<_>>();
        let [top, private, common] = lines.as_slice() else {
            return Err(stale());
        };
        if !lines.iter().all(|p| valid_path(p))
            || Path::new(top).canonicalize().ok().as_deref() != Some(path)
        {
            return Err(stale());
        }
        let private = Path::new(private).canonicalize().map_err(|_| stale())?;
        let common = Path::new(common).canonicalize().map_err(|_| stale())?;
        if private.parent() != Some(common.join("worktrees").as_path())
            || common.starts_with(path)
            || path.starts_with(&common)
        {
            return Err(stale());
        }
        Ok((common, private))
    };
    let (common, private) = locate()?;
    let verify = || -> Result<Binding, ProtocolError> {
        pointer(&path.join(".git"), "gitdir: ", &private, uid)?;
        pointer(&private.join("gitdir"), "", &path.join(".git"), uid)?;
        pointer(&private.join("commondir"), "", &common, uid)?;
        if original.canonicalize().ok().as_deref() != Some(path) {
            return Err(stale());
        }
        Ok(Binding {
            uid,
            checkout: owned_directory(path, uid)?,
            private: owned_directory(&private, uid)?,
            common: owned_directory(&common, uid)?,
        })
    };
    let binding = verify()?;
    if binding.checkout != checkout || previous.is_some_and(|old| *old != binding) {
        return Err(stale());
    }
    let inventory = || -> Result<(String, Option<String>), ProtocolError> {
        let output = git(&["worktree", "list", "--porcelain", "-z"])?;
        super::refresh::bare_member(output.as_bytes(), path, original, &common).ok_or_else(stale)
    };
    let (head, branch) = inventory()?;
    // Configuration shares one deadline across all requested observations.
    // Leave time for the mandatory Git and pointer rechecks even when neither
    // directory can be measured. A refresh has one observation per visit.
    let now = Instant::now();
    let share = (deadline.saturating_duration_since(now) / pending).min(REFRESH_WINDOW);
    let until = now + share.saturating_sub(RECHECK_RESERVE);
    let store = roots
        .iter()
        .any(|r| common.starts_with(&r.path))
        .then_some(common.as_path());
    let [allocated_bytes, git_store_bytes] = measure(path, store, until);
    let (now_head, now_branch) = inventory()?;
    if now_head != head
        || now_branch != branch
        || locate()? != (common.clone(), private.clone())
        || verify()? != binding
    {
        return Err(stale());
    }
    Ok(Observed {
        binding,
        row: api::BareWorktree {
            path: input.path.clone(),
            original_path: input.original_path.clone(),
            git_common_dir: common.to_str().ok_or_else(stale)?.into(),
            branch,
            head,
            allocated_bytes,
            git_store_bytes,
            observed_at: timestamp(),
            error: None,
        },
    })
}

pub(super) fn prepare(
    config: &api::Configure,
    caller: &Caller,
) -> Result<Vec<Observed>, ProtocolError> {
    if config.bare_worktrees.is_empty() {
        return Ok(Vec::new());
    }
    if !caller.is_local() {
        return Err(denied(
            "adding observations of local Git stores requires a local administrator",
        ));
    }
    if config.bare_worktrees.len() > MAX_OBSERVATIONS {
        return Err(invalid(
            "a project supports up to 16 bare-store observations",
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut entries = Vec::new();
    for input in &config.bare_worktrees {
        if !valid_path(&input.path)
            || !config
                .roots
                .iter()
                .any(|r| Path::new(&input.path).starts_with(&r.path))
        {
            return Err(stale());
        }
        let uid = if caller.uid == 0 {
            std::fs::symlink_metadata(&input.path)
                .map_err(|_| stale())?
                .uid()
        } else {
            caller.uid
        };
        let pending = config.bare_worktrees.len() - entries.len();
        let row = observe(input, &config.roots, uid, None, deadline, pending as u32)?;
        entries.push(row);
    }
    Ok(entries)
}

pub(super) fn records(
    c: &Connection,
    project: &str,
    scope: &Scope,
) -> Result<Vec<api::BareWorktree>, DatabaseError> {
    if !scope.admin {
        return Ok(vec![]);
    }
    let raw=c.prepare("SELECT observation::text FROM project_bare_worktrees WHERE project_id=$1 ORDER BY absolute_path LIMIT 17")?
        .query_map([project], |r|r.get::<_,String>(0))?.collect::<crate::database::Result<Vec<_>>>()?;
    let rows = raw
        .iter()
        .map(|r| from_json(r))
        .collect::<Result<Vec<api::BareWorktree>, _>>()?;
    if rows.len() > MAX_OBSERVATIONS || encoded_len(&rows) > MAX_RECORD_BYTES {
        return Err(invalid("bare-store observations exceed the project status limit").into());
    }
    Ok(rows)
}

pub(super) fn targets(
    c: &Connection,
    project: &str,
    scope: &Scope,
) -> Result<Vec<String>, DatabaseError> {
    if !scope.admin {
        return Ok(vec![]);
    }
    c.prepare("SELECT observation_id FROM project_bare_worktrees WHERE project_id=$1 ORDER BY observation_id LIMIT 17")?
        .query_map([project],|row|row.get::<_,String>(0))?.collect::<crate::database::Result<Vec<_>>>().map_err(DatabaseError::from)
}

pub(super) fn save(c: &Connection, project: &str, rows: &[Observed]) -> Result<(), DatabaseError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut seen = BTreeSet::new();
    for item in rows {
        if !seen.insert(&item.binding.checkout) {
            return Err(stale().into());
        }
        let path = &item.row.path;
        let common = &item.row.git_common_dir;
        // Don't count a working copy or its store again under another checkout.
        let overlap:bool=c.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_checkouts x, unnest(ARRAY[$2::text,$3::text]) p
                WHERE x.project_id=$1 AND (x.absolute_path=p OR starts_with(p,x.absolute_path||'/')
                    OR starts_with(x.absolute_path,p||'/')))
             OR EXISTS(SELECT 1 FROM project_bare_worktrees b WHERE b.project_id=$1 AND b.absolute_path<>$2
                AND (b.binding->>'checkout'=$4 OR starts_with($2,b.absolute_path||'/')
                    OR starts_with(b.absolute_path,$2||'/') OR starts_with($3,b.absolute_path||'/')
                    OR starts_with(b.absolute_path,$3||'/') OR starts_with($2,(b.observation->>'git_common_dir')||'/')
                    OR starts_with(b.observation->>'git_common_dir',$2||'/')
                    OR starts_with(b.observation->>'git_common_dir',$3||'/')
                    OR starts_with($3,(b.observation->>'git_common_dir')||'/')))",
            (project,path,common,&item.binding.checkout), |row|row.get(0),
        )?;
        if overlap {
            return Err(stale().into());
        }
        let changed=c.execute(
            "INSERT INTO project_bare_worktrees(project_id,observation_id,absolute_path,binding,observation)
                VALUES($1,$2,$3,$4::jsonb,$5::jsonb)
             ON CONFLICT(project_id,absolute_path) DO UPDATE SET observation=excluded.observation
             WHERE project_bare_worktrees.binding=excluded.binding
                AND project_bare_worktrees.observation->>'git_common_dir'=excluded.observation->>'git_common_dir'
                AND (project_bare_worktrees.observation->>'original_path' IS NULL OR
                     project_bare_worktrees.observation->>'original_path'=excluded.observation->>'original_path')",
            params![project,new_id("observation").map_err(DatabaseError::Domain)?,path,json(&item.binding)?,json(&item.row)?],
        )?;
        if changed != 1 {
            return Err(stale().into());
        }
    }
    let (count,bytes):(u32,u64)=c.query_row("SELECT count(*),sum(octet_length(observation::text))::bigint FROM project_bare_worktrees WHERE project_id=$1",[project], |row|Ok((row.get(0)?,row.get(1)?)))?;
    if count as usize > MAX_OBSERVATIONS || bytes as usize > MAX_RECORD_BYTES / 2 {
        return Err(invalid("bare-store observations exceed the project status limit").into());
    }
    Ok(())
}

pub(super) fn refresh(
    database: &Database,
    project: &str,
    id: &str,
    remaining: Duration,
) -> Result<(), ProtocolError> {
    let (binding, mut row, roots) = database.read(|c|{
        let (binding,observation)=c.query_row(
            "SELECT binding::text,observation::text FROM project_bare_worktrees WHERE project_id=$1 AND observation_id=$2",
            (project,id), |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
        )?;
        Ok((from_json::<Binding>(&binding)?,from_json::<api::BareWorktree>(&observation)?,root_inputs(c,project)?))
    }).map_err(database_error)?;
    let previous = json(&row).map_err(database_error)?;
    let input = api::BareWorktreeInput {
        path: row.path.clone(),
        original_path: row.original_path.clone(),
    };
    let result = observe(
        &input,
        &roots,
        binding.uid,
        Some(&binding),
        Instant::now() + remaining.min(REFRESH_WINDOW),
        1,
    );
    let failed = match result {
        Ok(next) if next.row.git_common_dir == row.git_common_dir => {
            row = next.row;
            false
        }
        _ => {
            row.error = Some(STALE.into());
            row.allocated_bytes = None;
            row.git_store_bytes = None;
            true
        }
    };
    database.transaction(|c|{
        let updated=c.execute(
            "UPDATE project_bare_worktrees SET observation=$3::jsonb WHERE project_id=$1 AND observation_id=$2 AND observation=$4::jsonb AND binding=$5::jsonb",
            params![project,id,json(&row)?,previous,json(&binding)?],
        )?;
        if updated!=1{return Err(conflict().into());}
        Ok(())
    }).map_err(database_error)?;
    if failed {
        return Err(stale());
    }
    Ok(())
}

/// Count the shared Git store once even if multiple linked copies use it.
pub(super) fn account(
    c: &Connection,
    project: &str,
    scope: &Scope,
    mut storage: api::Storage,
) -> Result<api::Storage, DatabaseError> {
    if !scope.admin {
        return Ok(storage);
    }
    let records = records(c, project, scope)?;
    if records.is_empty() {
        return Ok(storage);
    }
    let mut shared = BTreeMap::new();
    let mut source = Some(0_u64);
    let mut missing = 0u32;
    for row in records {
        let bytes = row.allocated_bytes.filter(|_| row.error.is_none());
        missing += u32::from(bytes.is_none());
        add_optional(&mut source, bytes);
        let sample = row.git_store_bytes.filter(|_| row.error.is_none());
        shared
            .entry(row.git_common_dir)
            .and_modify(|previous| {
                if *previous != sample {
                    *previous = None;
                }
            })
            .or_insert(sample);
        if storage
            .measured_at
            .as_ref()
            .is_none_or(|t| t > &row.observed_at)
        {
            storage.measured_at = Some(row.observed_at);
        }
    }
    let mut stores = Some(0_u64);
    for bytes in shared.into_values() {
        missing += u32::from(bytes.is_none());
        add_optional(&mut stores, bytes);
    }
    add_optional(&mut storage.source_bytes, source);
    add_optional(&mut storage.shared_bytes, stores);
    add_optional(&mut storage.allocated_bytes, source);
    add_optional(&mut storage.allocated_bytes, stores);
    storage.unmeasured_count = storage.unmeasured_count.saturating_add(missing);
    Ok(storage)
}
