//! Resolve one Agent Settings profile without changing registered identities.
//! Project adoption is explicit. Otherwise require a registered, pinned local
//! clone and its pinned parent. Neither a name nor a hosted URL proves lineage.
use super::{Connection, DatabaseError, OptionalExtension, WorktreeInfo, relocation};
use devcoordinator2_api::agent_routing::RepositoryChoice;
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_ORIGINS: usize = 8;
const PAGE: usize = 50;

// A project source is its own authority. Multiple incompatible memberships
// or an archived parent cannot redirect the profile to some other ID.
// Keep the single lookup and the selector on the same projection. An
// adopted or missing checkout requires no further query or filesystem read.
const SOURCES: &str =
    "SELECT r.repository_id,r.root_path,n.root_identity,n.common_identity,
            CASE WHEN EXISTS (SELECT 1 FROM project_sources WHERE repository_id=r.repository_id)
                 THEN r.repository_id
                 WHEN m.targets=1 THEN coalesce(parent.repository_id,r.repository_id)
                 WHEN m.targets>1 THEN r.repository_id END,
            coalesce(s.rules_json <> '[]'::jsonb,false)
     FROM repositories r
     LEFT JOIN repository_native_identities n USING(repository_id)
     CROSS JOIN LATERAL (
         SELECT count(DISTINCT repository_id) targets,min(repository_id) parent_id
         FROM project_repository_memberships WHERE physical_repository_id=r.repository_id
     ) m
     LEFT JOIN repositories parent ON parent.repository_id=m.parent_id AND parent.archived_at IS NULL
     LEFT JOIN agent_routing_settings s ON s.repository_id=r.repository_id AND s.harness=$1 AND s.scope='repository'
     WHERE r.archived_at IS NULL";

struct Source {
    id: String,
    root: PathBuf,
    root_identity: Option<String>,
    common_identity: Option<String>,
    adopted: Option<String>,
    override_saved: bool,
}

impl Source {
    fn read(row: &super::Row<'_>) -> crate::database::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            root: PathBuf::from(row.get::<_, String>(1)?),
            root_identity: row.get(2)?,
            common_identity: row.get(3)?,
            adopted: row.get(4)?,
            override_saved: row.get(5)?,
        })
    }

    fn lookup(c: &Connection, id: &str, harness: &str) -> Result<Self, DatabaseError> {
        c.query_row(
            &format!("{SOURCES} AND r.repository_id=$2"),
            (harness, id),
            Self::read,
        )
        .optional()?
        .ok_or_else(|| {
            super::repository_not_found("agent settings require an active repository").into()
        })
    }

    fn root_profile(&self, c: &Connection, harness: &str) -> Result<String, DatabaseError> {
        let mut current = self;
        let mut ancestor;
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(current.id.clone()) || seen.len() > MAX_ORIGINS {
                return Ok(self.id.clone());
            }
            if let Some(adopted) = &current.adopted {
                return Ok(adopted.clone());
            }
            let Some(origin) = local_clone_origin(current) else {
                break;
            };
            let Some(parent) = registered_parent(c, &origin)? else {
                break;
            };
            ancestor = Self::lookup(c, &parent, harness)?;
            current = &ancestor;
        }
        Ok(current.id.clone())
    }
}

pub(crate) fn profile(c: &Connection, id: &str, harness: &str) -> Result<String, DatabaseError> {
    let source = Source::lookup(c, id, harness)?;
    // Preserve a previously independent profile *only for this copy and
    // harness*. Empty overrides follow the source again, retaining history.
    if source.override_saved {
        Ok(source.id)
    } else {
        source.root_profile(c, harness)
    }
}

pub(crate) struct Page {
    pub repositories: Vec<RepositoryChoice>,
    pub next: Option<String>,
}

pub(crate) fn choices(c: &Connection, after: &str, harness: &str) -> Result<Page, DatabaseError> {
    // Limit the number of physical registrations examined, even for a page
    // consisting entirely of copies. Name collisions can span page boundaries.
    let mut statement = c.prepare(&format!(
        "WITH named AS (
             SELECT r.repository_id, left(coalesce(nullif(trim(p.display_name),''),
                 (SELECT min(trim(name)) FROM project_sources WHERE repository_id=r.repository_id),
                 trim(r.display_name)),120) AS label
             FROM repositories r LEFT JOIN repository_presentation p USING(repository_id)
             WHERE r.archived_at IS NULL
         ), labelled AS (
             SELECT repository_id,label,count(*) OVER (PARTITION BY lower(label))>1 AS shared FROM named
         ), sources AS (
             {SOURCES} AND r.repository_id>$2 ORDER BY r.repository_id LIMIT $3
         )
         SELECT sources.*,label,shared FROM sources JOIN labelled USING(repository_id) ORDER BY repository_id"
    ))?;
    let rows = statement
        .query_map((harness, after, (PAGE + 1) as i64), |row| {
            Ok((
                Source::read(row)?,
                row.get::<_, String>(6)?,
                row.get::<_, bool>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let next = (rows.len() > PAGE).then(|| rows[PAGE - 1].0.id.clone());
    let mut repositories = Vec::new();
    for (source, label, shared) in rows.into_iter().take(PAGE) {
        let root = source.root_profile(c, harness)?;
        let independent_override = root != source.id;
        if independent_override && !source.override_saved {
            continue;
        }
        let repository_id = source.id;
        let display_name = if label.is_empty()
            || label.contains(['/', '\\', '@', ':'])
            || label.chars().any(char::is_control)
        {
            repository_id.clone()
        } else if shared {
            format!("{label} ({repository_id})")
        } else {
            label
        };
        repositories.push(RepositoryChoice {
            repository_id,
            display_name,
            independent_override,
            source_repository_id: independent_override.then_some(root),
        });
    }
    Ok(Page { repositories, next })
}

fn registered_parent(c: &Connection, path: &Path) -> Result<Option<String>, DatabaseError> {
    let Some(path_text) = path.to_str() else {
        return Ok(None);
    };
    // A linked worktree may have registered the root before it was ever
    // selected as a worktree. Only in that case are the root's own two pins
    // sufficient. Never bypass a conflicting or unpinned worktree record.
    let row = c.query_row(
        "SELECT r.repository_id,r.root_path,n.root_identity,n.common_identity,wn.root_identity,wn.git_identity
         FROM worktrees w JOIN repositories r USING(repository_id)
         JOIN repository_native_identities n USING(repository_id)
         JOIN worktree_native_identities wn USING(worktree_id)
         WHERE w.worktree_path=$1 AND r.archived_at IS NULL
         UNION ALL
         SELECT r.repository_id,r.root_path,n.root_identity,n.common_identity,n.root_identity,n.common_identity
         FROM repositories r JOIN repository_native_identities n USING(repository_id)
         WHERE r.root_path=$1 AND r.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM worktrees WHERE worktree_path=$1)",
        [path_text], |row| Ok((
            row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
            row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?
        ))
    ).optional()?;
    let Some((id, root, repository, common, worktree, git)) = row else {
        return Ok(None);
    };
    let info = WorktreeInfo {
        repository_root: root.into(),
        worktree_root: path.into(),
    };
    Ok(
        relocation::matches_pinned_checkout(&info, &repository, &common, &worktree, &git)
            .then_some(id),
    )
}

// Compare equivalent local Git spellings lexically. Resolve ".." only back
// through the already verified checkout, never via an unregistered symlink.
fn local_path(value: &str, checkout: &Path) -> Option<PathBuf> {
    use std::path::Component;

    if value.len() > 2048 || value.chars().any(char::is_control) {
        return None;
    }
    let path = super::local_repository_origin(value, checkout)?;
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::RootDir => result.push(component),
            Component::CurDir => {}
            Component::ParentDir if checkout.starts_with(&result) && result.pop() => {}
            _ => return None,
        }
    }
    Some(result)
}

// No Git subprocess, config expansion, hooks, remote access or unregistered
// origin path traversal on a read. Read only short, ordinary metadata from
// the registered clone. A changed, missing or ambiguous origin stays separate.
fn local_clone_origin(entry: &Source) -> Option<PathBuf> {
    let root_identity = entry.root_identity.as_ref()?;
    let common_identity = entry.common_identity.as_ref()?;
    if relocation::directory_identity(&entry.root).ok()? != *root_identity {
        return None;
    }
    let git = crate::storage::fs::open_directory(&entry.root.join(".git")).ok()?;
    if relocation::open_directory_identity(&git, &git.metadata().ok()?).ok()? != *common_identity {
        return None;
    }
    let config = read_metadata(&git, "config", 64 * 1024, false)?;
    let mut url = None;
    let mut origin = false;
    for line in config.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if let Some(section) = line.strip_prefix('[') {
            let section = section.strip_suffix(']')?.trim();
            let name = section.split([' ', '\t', '.']).next()?.to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "include" | "includeif" | "url" | "extensions"
            ) {
                return None;
            }
            if name == "remote" && section[6..].trim().starts_with('.') {
                // A legacy dotted section could define a second origin.
                return None;
            }
            origin = name == "remote" && section[6..].trim() == "\"origin\"";
        } else if origin {
            let (key, value) = line.split_once('=')?;
            if key.trim().eq_ignore_ascii_case("url") && url.replace(value.trim()).is_some() {
                return None;
            }
        }
    }
    let origin = local_path(url?, &entry.root)?;
    let logs = File::from(
        fs::openat(
            &git,
            "logs",
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    let initial = read_metadata(&logs, "HEAD", 8192, true)?;
    let (meta, from) = initial.split_once("\tclone: from ")?;
    let previous = meta.split_once(' ')?.0;
    (matches!(previous.len(), 40 | 64)
        && previous.bytes().all(|b| b == b'0')
        && local_path(from, &entry.root)? == origin)
        .then_some(origin)
}

fn read_metadata(dir: &File, name: &str, limit: u64, first_line: bool) -> Option<String> {
    let stat = || fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok();
    let before = stat()?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile || before.st_nlink != 1 {
        return None;
    }
    let file = File::from(
        fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()?,
    );
    let unchanged = |other: fs::Stat| {
        before.st_dev == other.st_dev
            && before.st_ino == other.st_ino
            && before.st_mode == other.st_mode
            && before.st_nlink == other.st_nlink
            && before.st_size == other.st_size
            && before.st_ctime == other.st_ctime
            && before.st_ctime_nsec == other.st_ctime_nsec
    };
    if !unchanged(fs::fstat(&file).ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes).ok()?;
    if !unchanged(stat()?) {
        return None;
    }
    if first_line {
        bytes.truncate(bytes.iter().position(|b| *b == b'\n')?);
    }
    if bytes.len() as u64 > limit {
        return None;
    }
    String::from_utf8(bytes).ok()
}
