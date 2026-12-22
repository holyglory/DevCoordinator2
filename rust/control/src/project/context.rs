//! Join exact registry identities without disclosing paths or transferring grants.
use super::*;
use devcoordinator2_api::params::AccessRole;

const WORKTREE_PAGE: u32 = 32;

impl ProjectService {
    pub fn context(
        &self,
        p: api::Context,
        caller: &Caller,
    ) -> Result<api::Memberships, ProtocolError> {
        if p.repository_ids.len() > 200 {
            return Err(invalid("at most 200 repository identities may be mapped"));
        }
        for id in &p.repository_ids {
            validate_id(id)?;
        }
        if let Some(selector) = &p.worktree_scope {
            if p.include_worktrees
                || p.after_worktree_id.is_some()
                || p.repository_ids.as_slice() != std::slice::from_ref(&selector.repository_id)
            {
                return Err(invalid(
                    "worktree_scope requires only its source in repository_ids and cannot be combined with include_worktrees or an outer cursor",
                ));
            }
            validate_id(&selector.project_id)?;
            validate_query(selector.query.as_deref())?;
            validate_optional_id(selector.after_worktree_id.as_deref())?;
            validate_optional_id(selector.worktree_id.as_deref())?;
            if selector.worktree_id.is_some()
                && (selector.query.is_some() || selector.after_worktree_id.is_some())
            {
                return Err(invalid(
                    "omit query and after_worktree_id to verify one worktree",
                ));
            }
        }
        if let Some(after) = &p.after_worktree_id {
            validate_id(after)?;
            if !p.include_worktrees || p.repository_ids.len() != 1 {
                return Err(invalid(
                    "continue worktrees for one repository with include_worktrees enabled",
                ));
            }
        }
        let scope = self.scope(caller)?;
        let requested = serde_json::to_string(&p.repository_ids)
            .map_err(|_| invalid("invalid repository identities"))?;
        let visible = scope.visible_json();
        let read = |c: &Connection| {
            let memberships = c.prepare(
                "SELECT p.project_id,p.name,p.slug,m.physical_repository_id,m.repository_id
                 FROM project_repository_memberships m JOIN projects p USING(project_id)
                 WHERE m.physical_repository_id IN(SELECT jsonb_array_elements_text($1::jsonb))
                   AND ($2::jsonb IS NULL OR m.physical_repository_id IN(SELECT jsonb_array_elements_text($2::jsonb)))
                 ORDER BY p.project_id,m.physical_repository_id LIMIT 2000",
            )?.query_map(params![requested,visible], |r| Ok(api::Membership {
                project_id: r.get(0)?,
                project_name: r.get(1)?,
                project_slug: r.get(2)?,
                repository_id: r.get(3)?,
                source_repository_id: r.get(4)?,
            }))?.collect::<crate::database::Result<_>>()?;
            let repositories = if p.include_worktrees {
                registered_repositories(
                    c,
                    &scope,
                    &requested,
                    visible.as_deref(),
                    p.after_worktree_id.as_deref().unwrap_or(""),
                )?
            } else {
                Vec::new()
            };
            Ok(api::Memberships {
                memberships,
                repositories,
                worktree_page: p
                    .worktree_scope
                    .as_ref()
                    .map(|selector| selected_worktrees(c, &scope, visible.as_deref(), selector))
                    .transpose()?,
            })
        };
        if p.include_worktrees || p.worktree_scope.is_some() {
            self.database.read_transaction(|c| {
                c.execute_batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")?;
                read(c)
            })
        } else {
            self.database.read(|c| read(c))
        }
        .map_err(database_error)
    }
}

fn role(scope: &Scope, repository_id: &str) -> AccessRole {
    if scope.admin {
        AccessRole::Administrator
    } else if scope.edits(repository_id) {
        AccessRole::Operator
    } else {
        AccessRole::Viewer
    }
}

fn selected_worktrees(
    c: &Connection,
    scope: &Scope,
    visible: Option<&str>,
    selector: &api::WorktreeScope,
) -> Result<api::WorktreePage, DatabaseError> {
    // Seek within each approved physical owner before merging its results.
    // A registration can predate the first project refresh. Only an exact
    // checkout observation supplies labels or an authoritative removal.
    let (comparison, position) = match selector.worktree_id.as_deref() {
        Some(exact) => ("=", exact),
        None => (">", selector.after_worktree_id.as_deref().unwrap_or("")),
    };
    let mut statement = c.prepare(&format!(
        "SELECT r.repository_id, page.worktree_id, page.branch_name, page.is_primary
         FROM project_sources s
         JOIN repositories source ON source.repository_id=s.repository_id
         JOIN project_repository_memberships m ON m.project_id=s.project_id AND m.repository_id=s.repository_id
         JOIN repositories r ON r.repository_id=m.physical_repository_id
         CROSS JOIN LATERAL (
            SELECT w.worktree_id, b.branch_name,
                   coalesce(s.primary_checkout_id=w.worktree_id AND c.role='primary'
                       AND r.repository_id=s.repository_id AND r.root_path=w.worktree_path,false) AS is_primary
            FROM worktrees w
            LEFT JOIN project_checkouts c ON c.project_id=s.project_id
                AND c.repository_id=s.repository_id AND c.physical_repository_id=r.repository_id
                AND c.worktree_id=w.worktree_id AND c.absolute_path=w.worktree_path
                AND c.registration_state='registered'
            LEFT JOIN project_branch_observations o ON o.project_id=c.project_id
                AND o.physical_repository_id=c.physical_repository_id AND o.branch_id=c.branch_id
                AND c.exists_on_disk AND o.local_present AND o.head=c.head
            LEFT JOIN project_branches b ON b.project_id=o.project_id AND b.branch_id=o.branch_id
                AND b.repository_id=c.repository_id AND b.branch_name=c.branch_name
            WHERE w.repository_id=r.repository_id AND w.worktree_id{comparison}$4
              AND c.exists_on_disk IS DISTINCT FROM false
              AND ($5::text IS NULL OR strpos(lower(w.worktree_id),lower($5))>0
                OR strpos(lower(r.repository_id),lower($5))>0 OR strpos(lower(b.branch_name),lower($5))>0)
            ORDER BY w.worktree_id LIMIT $6
         ) page
         WHERE s.project_id=$1 AND s.repository_id=$2
           AND source.archived_at IS NULL AND source.merged_into_repository_id IS NULL
           AND r.archived_at IS NULL AND r.merged_into_repository_id IS NULL
           AND ($3::jsonb IS NULL OR r.repository_id IN(SELECT jsonb_array_elements_text($3::jsonb)))
           AND (r.repository_id=s.repository_id OR NOT EXISTS(
               SELECT 1 FROM project_repository_memberships other
               WHERE other.physical_repository_id=r.repository_id
                 AND other.repository_id<>r.repository_id AND other.repository_id<>s.repository_id
           ))
         ORDER BY page.worktree_id LIMIT $6"
    ))?;
    let mut worktrees = statement
        .query_map(
            params![
                selector.project_id,
                selector.repository_id,
                visible,
                position,
                selector.query,
                WORKTREE_PAGE + 1
            ],
            |row| {
                let repository_id: String = row.get(0)?;
                Ok(api::RegisteredWorktree {
                    access_role: role(scope, &repository_id),
                    repository_id,
                    worktree_id: row.get(1)?,
                    branch_name: row.get(2)?,
                    primary: row.get(3)?,
                })
            },
        )?
        .collect::<crate::database::Result<Vec<_>>>()?;
    let more = worktrees.len() > WORKTREE_PAGE as usize;
    worktrees.truncate(WORKTREE_PAGE as usize);
    let next_worktree_id = worktrees
        .last()
        .filter(|_| more)
        .map(|w| w.worktree_id.clone());
    Ok(api::WorktreePage {
        worktrees,
        next_worktree_id,
    })
}

fn registered_repositories(
    c: &Connection,
    scope: &Scope,
    requested: &str,
    visible: Option<&str>,
    after: &str,
) -> Result<Vec<api::RepositoryContext>, DatabaseError> {
    // Count distinct external parents before applying visibility. Hiding a
    // conflicting claim must never make the other claim authoritative.
    let mut statement = c.prepare(
        "SELECT r.repository_id,parent.repository_id,w.worktree_id
         FROM repositories r
         LEFT JOIN LATERAL (
            SELECT min(m.repository_id) AS parent_id FROM project_repository_memberships m
            WHERE m.physical_repository_id=r.repository_id AND m.repository_id<>r.repository_id
            HAVING count(DISTINCT m.repository_id)=1
         ) claim ON true
         LEFT JOIN repositories parent ON parent.repository_id=claim.parent_id
              AND parent.archived_at IS NULL AND parent.merged_into_repository_id IS NULL
         LEFT JOIN LATERAL (
            SELECT worktree_id FROM worktrees
            WHERE repository_id=r.repository_id AND worktree_id>$3
            ORDER BY worktree_id LIMIT $4
         ) w ON true
         WHERE r.repository_id IN(SELECT jsonb_array_elements_text($1::jsonb))
           AND r.archived_at IS NULL AND r.merged_into_repository_id IS NULL
           AND ($2::jsonb IS NULL OR r.repository_id IN(SELECT jsonb_array_elements_text($2::jsonb)))
         ORDER BY r.repository_id,w.worktree_id",
    )?;
    let rows = statement.query_map(
        params![requested, visible, after, WORKTREE_PAGE + 1],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )?;
    let mut repositories = BTreeMap::new();
    for row in rows {
        let (repository_id, parent, worktree) = row?;
        let context = repositories
            .entry(repository_id.clone())
            .or_insert_with(|| api::RepositoryContext {
                parent_repository_id: parent.filter(|id| scope.sees(id)),
                access_role: role(scope, &repository_id),
                repository_id,
                worktree_ids: Vec::new(),
                next_worktree_id: None,
            });
        if let Some(id) = worktree {
            if context.worktree_ids.len() < WORKTREE_PAGE as usize {
                context.worktree_ids.push(id);
            } else {
                context.next_worktree_id = context.worktree_ids.last().cloned();
            }
        }
    }
    Ok(repositories.into_values().collect())
}
