//! Keep checkout writes on the inventory transaction. Reuse prepared queries
//! across the physical source and carry the locked metadata through each update.
use super::{Connection, DatabaseError, ProjectService, api, conflict, from_json, installer, json};
use crate::database::{OptionalExtension, Statement, params};
use std::{collections::BTreeSet, path::Path};

const SAVE: &str = r#"
    INSERT INTO project_checkouts AS c
        (project_id, worktree_id, repository_id, physical_repository_id, absolute_path,
         role, protected_role, branch_id, branch_name, head, dirty, exists_on_disk,
         lifecycle, revision, record_json, observed_at, updated_at, updated_by, registration_state)
    VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15::jsonb,$16,$16,$17,$18)
    ON CONFLICT (project_id,worktree_id) DO UPDATE SET
        role=excluded.role, protected_role=excluded.protected_role,
        branch_id=excluded.branch_id, branch_name=excluded.branch_name, head=excluded.head,
        dirty=excluded.dirty, exists_on_disk=excluded.exists_on_disk,
        lifecycle=excluded.lifecycle, revision=excluded.revision, record_json=excluded.record_json,
        observed_at=excluded.observed_at,
        updated_at=CASE WHEN $20 AND c.updated_by LIKE 'storage:%' THEN c.updated_at ELSE excluded.updated_at END,
        updated_by=CASE WHEN $20 AND c.updated_by LIKE 'storage:%' THEN c.updated_by ELSE excluded.updated_by END,
        registration_state=excluded.registration_state
    WHERE $19 AND c.physical_repository_id=excluded.physical_repository_id
        AND c.repository_id=excluded.repository_id AND c.absolute_path=excluded.absolute_path"#;

pub(super) struct Checkouts<'a> {
    service: &'a ProjectService,
    project: &'a str,
    physical: &'a str,
    now: &'a str,
    actor: &'a str,
    load: Statement<'a>,
    write: Statement<'a>,
}

impl<'a> Checkouts<'a> {
    pub(super) fn new(
        service: &'a ProjectService,
        c: &'a Connection,
        project: &'a str,
        physical: &'a str,
        now: &'a str,
        actor: &'a str,
    ) -> Result<Self, DatabaseError> {
        Ok(Self {
            service,
            project,
            physical,
            now,
            actor,
            load: c.prepare(
                "SELECT record_json::text, physical_repository_id
                FROM project_checkouts WHERE project_id=$1 AND worktree_id=$2 FOR UPDATE",
            )?,
            write: c.prepare(SAVE)?,
        })
    }

    pub(super) fn locked(&mut self, id: &str) -> Result<Option<api::Checkout>, DatabaseError> {
        let Some((raw, physical)) = self
            .load
            .query_row(params![self.project, id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let current: api::Checkout = from_json(&raw)?;
        if physical != self.physical || current.worktree_id != id {
            return Err(conflict().into());
        }
        Ok(Some(current))
    }

    pub(super) fn save(
        &mut self,
        mut row: api::Checkout,
        previous: Option<api::Checkout>,
        absent: bool,
    ) -> Result<(), DatabaseError> {
        // Only update rows locked before this observation. A concurrent new
        // registration must keep its own identity and administrator edits.
        let locked = previous.is_some();
        let reserved = row
            .absolute_path
            .as_deref()
            .is_some_and(|p| self.service.installer_path(Path::new(p)));
        if reserved {
            row.can_remove = false;
            if row.role != "primary" {
                row.role = "deployment".into();
            }
            row.protection_reasons.push(installer::HOLD.into());
        }
        // Historical rows are carried forward across passes. Drop repeated
        // reasons from previous scans while preserving every distinct hold.
        let mut reasons = BTreeSet::new();
        row.protection_reasons.retain(|r| reasons.insert(r.clone()));
        // The last removal writer links this exact retirement to its receipt.
        // Keep it only across consecutive observations of absence. Once a Git
        // entry or a filesystem object returns, a later disappearance cannot
        // recover that writer from history.
        let unchanged_removal = absent
            && row.exists == Some(false)
            && !row.immutable_generation
            && previous.as_ref().is_some_and(|old| {
                old.lifecycle == "retired"
                    && old.exists == Some(false)
                    && old.registration_state == row.registration_state
                    && old.role == row.role
            });
        if let Some(current) = previous {
            row.intent = current.intent;
            row.outcome = current.outcome;
            row.owner = current.owner;
            row.next_action = current.next_action;
            row.task_id = current.task_id;
            if !row.immutable_generation {
                row.lifecycle = current.lifecycle.clone();
            }
            if current.role == "primary"
                || (row.role != "deployment" && current.role != "deployment")
            {
                row.role = current.role.clone();
            }
            row.revision = current.revision.saturating_add(u32::from(
                row.role != current.role || row.lifecycle != current.lifecycle,
            ));
        }
        let protected = if row.role == "primary" {
            Some("primary")
        } else if reserved
            || row
                .deployment_references
                .iter()
                .any(|r| r.kind != "historical")
        {
            Some("deployment")
        } else {
            None
        };
        let updated = self.write.execute(params![
            self.project,
            row.worktree_id,
            row.repository_id,
            self.physical,
            row.absolute_path,
            row.role,
            protected,
            row.branch_id,
            row.branch_name,
            row.head,
            row.dirty,
            row.exists,
            row.lifecycle,
            row.revision,
            json(&row)?,
            self.now,
            self.actor,
            row.registration_state,
            locked,
            unchanged_removal && protected.is_none()
        ])?;
        if updated != 1 {
            return Err(conflict().into());
        }
        Ok(())
    }
}

impl ProjectService {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::project) fn persist_checkout(
        &self,
        c: &Connection,
        project: &str,
        physical: &str,
        row: &api::Checkout,
        absent: bool,
        now: &str,
        actor: &str,
    ) -> Result<(), DatabaseError> {
        let mut writer = Checkouts::new(self, c, project, physical, now, actor)?;
        let current = writer.locked(&row.worktree_id)?;
        writer.save(row.clone(), current, absent)
    }
}
