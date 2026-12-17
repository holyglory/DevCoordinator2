//! Durable, private path holds attached to completed keep-data retirements.
//! Deployment IDs and their replay slots can be reused. Each exact review
//! therefore retains its own receipt, even if the file is temporarily absent.
use super::*;
use crate::database::Connection;
use std::path::Component;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetainedFile {
    pub checkout: PathBuf,
    pub relative: PathBuf,
    pub review_sha256: String,
}

impl RetainedFile {
    pub(crate) fn key(&self, deployment_id: &str) -> String {
        format!(
            "retired_process_data:{deployment_id}:{}",
            self.review_sha256
        )
    }
}

pub(crate) fn valid_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.as_os_str().len() <= 4096
        && path.components().count() <= 32
        && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
        && path.components().all(|part| matches!(part, Component::Normal(name)
            if !name.eq_ignore_ascii_case(".git") && !name.eq_ignore_ascii_case(".devcoordinator")
                && name.to_str().is_some_and(|s|
                !s.chars().any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '[' | ']' | '\\')))))
}

fn invalid() -> DatabaseError {
    ProtocolError::new(
        ErrorCode::ConfigurationConflict,
        "retained process data receipt is invalid",
    )
    .into()
}

pub(crate) fn overlaps(files: &BTreeSet<PathBuf>, path: &Path) -> bool {
    files
        .iter()
        .any(|file| file.starts_with(path) || path.starts_with(file))
}

pub(crate) fn paths(connection: &Connection) -> Result<BTreeSet<PathBuf>, DatabaseError> {
    let rows = connection.prepare(
        "WITH held AS MATERIALIZED (
            SELECT key,value::jsonb AS receipt FROM meta WHERE starts_with(key,'retired_process_data:')
         )
         SELECT h.key, (h.receipt->'retained_file')::text, w.worktree_path
         FROM held h LEFT JOIN worktrees w ON w.worktree_id=h.receipt->>'worktree_id'
                                         AND w.repository_id=h.receipt->>'repository_id'",
    )?.query_map([], |row| Ok((
        row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?,
    )))?.collect::<crate::database::Result<Vec<_>>>()?;
    let mut paths = BTreeSet::new();
    for (key, json, current) in rows {
        let file: RetainedFile = serde_json::from_str(&json).map_err(|_| invalid())?;
        if !valid_relative(&file.relative)
            || file.review_sha256.len() != 64
            || !file.review_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || !key.ends_with(&format!(":{}", file.review_sha256))
        {
            return Err(invalid());
        }
        // Keep the original hold as well as a resettled registration. A
        // missing checkout or data file is never a disposal authorization.
        for root in std::iter::once(file.checkout).chain(current.map(PathBuf::from)) {
            if !root.is_absolute() || root.components().any(|p| matches!(p, Component::ParentDir)) {
                return Err(invalid());
            }
            paths.insert(root.join(&file.relative));
        }
    }
    Ok(paths)
}
