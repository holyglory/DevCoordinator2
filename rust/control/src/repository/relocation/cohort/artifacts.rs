//! Closed module cohort artifacts boundary.
use super::*;

impl Plan {
    pub(super) fn capture_artifacts(
        &mut self,
        connection: &Connection,
    ) -> Result<(), DatabaseError> {
        let mut roots = vec![(self.owner.old.clone(), self.owner.new.clone())];
        roots.extend(
            self.modules
                .iter()
                .flat_map(|module| &module.members)
                .filter_map(|member| member.endpoint.as_ref())
                .filter(|endpoint| !endpoint.contained)
                .map(|endpoint| (endpoint.old.clone(), endpoint.new.clone())),
        );
        for (old, new) in roots {
            let rows=connection.prepare("SELECT artifact_id,revision,record_json::text FROM storage_artifacts WHERE removed_at_ms IS NULL AND record_json#>>'{locator,type}'='directory' AND (record_json#>>'{locator,path}'=$1 OR strpos(record_json#>>'{locator,path}',$1||'/')=1) ORDER BY artifact_id LIMIT 4097")?.query_map([path_text(&old).map_err(DatabaseError::Domain)?],|row|Ok((row.get::<_,String>(0)?,row.get::<_,u64>(1)?,row.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
            if rows.len() > 4096 {
                return Err(blocked("module artifact identity inventory exceeds its bound").into());
            }
            for (id, revision, raw) in rows {
                let record: crate::storage::model::Record =
                    serde_json::from_str(&raw).map_err(|_| {
                        DatabaseError::Domain(blocked("module artifact record is invalid"))
                    })?;
                let crate::storage::model::Locator::Directory {
                    path,
                    device,
                    inode,
                    ..
                } = record.locator
                else {
                    return Err(blocked("module artifact locator is not a directory").into());
                };
                let mut query=connection.prepare("SELECT association_id,revision,bound_device,bound_inode FROM project_checkout_artifacts WHERE artifact_id=$1 AND active ORDER BY association_id")?;
                let associations = query
                    .query_map([&id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, u64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let stale_candidate = associations.is_empty()
                    && !record.artifact.protected
                    && matches!(
                        record.artifact.kind,
                        devcoordinator2_api::storage::Kind::BuildOutput
                            | devcoordinator2_api::storage::Kind::DependencyCache
                    );
                if crate::storage::fs::absent(&path).map_err(DatabaseError::Domain)? {
                    if stale_candidate {
                        continue;
                    }
                    return Err(blocked(&format!(
                        "module artifact directory is absent: {}",
                        path.display()
                    ))
                    .into());
                }
                let directory = Directory::capture(&path).map_err(DatabaseError::Domain)?;
                let stale_identity =
                    (directory.device, directory.inode) != (device, inode) && stale_candidate;
                if (directory.device, directory.inode) != (device, inode) && !stale_identity {
                    return Err(blocked(
                        "module artifact native identity was replaced; preserve the registered original association",
                    )
                    .into());
                }
                if associations
                    .iter()
                    .any(|(_, _, d, i)| d != &device.to_string() || i != &inode.to_string())
                {
                    return Err(blocked(
                        "module artifact association does not match its source identity",
                    )
                    .into());
                }
                self.artifacts.push(Artifact {
                    id,
                    revision,
                    record_sha256: lower_hex(&Sha256::digest(raw.as_bytes())),
                    new: new.join(
                        path.strip_prefix(&old)
                            .map_err(|_| DatabaseError::Domain(inventory_error()))?,
                    ),
                    old: path,
                    directory,
                    associations,
                    stale_identity,
                });
            }
        }
        self.artifacts.sort_by(|a, b| a.id.cmp(&b.id));
        if self
            .artifacts
            .windows(2)
            .any(|pair| pair[0].id == pair[1].id)
        {
            return Err(blocked("module artifact is aliased across cohort sources").into());
        }
        Ok(())
    }

    pub(super) fn assert_artifacts(&self, connection: &Connection) -> Result<(), DatabaseError> {
        for artifact in &self.artifacts {
            let row:Option<(u64,String)>=connection.query_row("SELECT revision,record_json::text FROM storage_artifacts WHERE artifact_id=$1 AND removed_at_ms IS NULL",[&artifact.id],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
            let record_unchanged = row.as_ref().is_some_and(|(revision, raw)| {
                *revision == artifact.revision
                    && lower_hex(&Sha256::digest(raw.as_bytes())) == artifact.record_sha256
            });
            if !record_unchanged && !artifact.stale_identity {
                return Err(blocked(&format!(
                    "module artifact changed after its captured source proof: {}",
                    artifact.id
                ))
                .into());
            }
            let rows=connection.prepare("SELECT association_id,revision,bound_device,bound_inode FROM project_checkout_artifacts WHERE artifact_id=$1 AND active ORDER BY association_id")?.query_map([&artifact.id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,u64>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)))?.collect::<Result<Vec<_>,_>>()?;
            if rows != artifact.associations {
                return Err(blocked("module artifact associations changed after prepare").into());
            }
            let physical =
                if crate::storage::fs::absent(&self.owner.old).map_err(DatabaseError::Domain)? {
                    &artifact.new
                } else {
                    &artifact.old
                };
            artifact
                .directory
                .unchanged(physical)
                .map_err(DatabaseError::Domain)?;
        }
        Ok(())
    }

    pub(in crate::repository::relocation) fn repair_stale_artifacts(
        &self,
        connection: &Connection,
        now_ms: u64,
    ) -> Result<(), DatabaseError> {
        for artifact in self
            .artifacts
            .iter()
            .filter(|artifact| artifact.stale_identity)
        {
            let row: Option<(u64, String)> = connection
                .query_row(
                    "SELECT revision,record_json::text FROM storage_artifacts WHERE artifact_id=$1 AND removed_at_ms IS NULL",
                    [&artifact.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((revision, raw)) = row else {
                return Err(blocked("stale module artifact disappeared before commit").into());
            };
            let record_unchanged = revision == artifact.revision
                && lower_hex(&Sha256::digest(raw.as_bytes())) == artifact.record_sha256;
            if !record_unchanged && !artifact.stale_identity {
                return Err(blocked(&format!(
                    "module artifact changed after its captured source proof: {}",
                    artifact.id
                ))
                .into());
            }
            let mut record: crate::storage::model::Record = serde_json::from_str(&raw)
                .map_err(|_| DatabaseError::Domain(blocked("module artifact record is invalid")))?;
            let crate::storage::model::Locator::Directory { device, inode, .. } =
                &mut record.locator
            else {
                return Err(blocked("module artifact locator is not a directory").into());
            };
            *device = artifact.directory.device;
            *inode = artifact.directory.inode;
            record.resource_key = format!("fs:{}:{}", device, inode);
            record.artifact.filesystem_id = Some(format!("fs-{}", device));
            record.artifact.verified_at_ms = None;
            record.artifact.deletable = false;
            record.artifact.automatic_eligible = false;
            record
                .blockers
                .push("source_relocated_revalidation_required".into());
            record.blockers.sort();
            record.blockers.dedup();
            record.artifact.revision = revision
                .checked_add(1)
                .ok_or_else(|| DatabaseError::Domain(blocked("storage_revision_exhausted")))?;
            record.update_sequence = record.update_sequence.saturating_add(1);
            record.fingerprint = crate::storage::hash(
                crate::storage::json(&record.locator)
                    .map_err(DatabaseError::Domain)?
                    .as_bytes(),
            );
            let encoded = crate::storage::json(&record).map_err(DatabaseError::Domain)?;
            let updated = connection.execute(
                "UPDATE storage_artifacts SET record_json=$1,revision=$2,updated_at_ms=$3 WHERE artifact_id=$4 AND revision=$5",
                crate::database::params![encoded, record.artifact.revision as i64, now_ms as i64, artifact.id, revision as i64],
            )?;
            if updated != 1 {
                return Err(blocked(&format!(
                    "stale module artifact changed during commit: {}",
                    artifact.id
                ))
                .into());
            }
        }
        Ok(())
    }
}
