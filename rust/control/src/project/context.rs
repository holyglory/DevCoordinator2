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
            })
        };
        if p.include_worktrees {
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
                access_role: if scope.admin {
                    AccessRole::Administrator
                } else if scope.edits(&repository_id) {
                    AccessRole::Operator
                } else {
                    AccessRole::Viewer
                },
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
