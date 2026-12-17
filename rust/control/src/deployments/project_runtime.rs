//! Select deployment storage from explicit project membership. Native runtime
//! paths remain stable for Git, saved generations, units and process logs.
mod binding;

use std::path::{Path, PathBuf};

use crate::database::params;
use devcoordinator2_api::{ErrorCode, ProtocolError};

use super::{DeploymentTarget, Deployments, database_error, file_action_error};

pub(super) struct ProjectRuntime {
    project: Option<PathBuf>,
    native: PathBuf,
    removal: Option<binding::RemovalProof>,
    #[cfg(target_os = "linux")]
    legacy: Option<binding::legacy::Proof>,
}

impl ProjectRuntime {
    pub(super) fn retained(&self) -> Option<&crate::deployment_state::retained::RetainedFile> {
        #[cfg(target_os = "linux")]
        if let Some(proof) = &self.legacy {
            return proof.retained.as_ref();
        }
        None
    }

    pub(super) fn confirm_retention(
        &self,
        connection: &crate::database::Connection,
        state: &Path,
    ) -> Result<(), crate::database::DatabaseError> {
        #[cfg(target_os = "linux")]
        if let Some(proof) = &self.legacy {
            return proof.confirm_retention(connection, state);
        }
        let _ = (connection, state);
        Ok(())
    }
}

impl Deployments {
    fn project_runtime(&self, target: &DeploymentTarget) -> Result<ProjectRuntime, ProtocolError> {
        // An isolated daemon must never place a fixture in the host project tree.
        let parent = if self.config.state_dir == Path::new("/var/lib/devcoordinator2") {
            PathBuf::from("/home/projects")
        } else {
            self.config.state_dir.join("projects")
        };
        let prefix = parent.to_str().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::ConfigurationConflict,
                "project parent is not UTF-8",
            )
        })?;
        // A checkout can live on a different device from its project's source
        // root. Never infer ownership from a checkout prefix or a build root.
        let slugs = self
            .database
            .read(|connection| {
                let slugs = connection
                    .prepare(
                        "SELECT p.slug FROM project_repository_memberships m
                         JOIN projects p ON p.project_id=m.project_id
                         JOIN project_roots r ON r.project_id=p.project_id
                         WHERE m.physical_repository_id=$1 AND r.kind='source'
                           AND r.absolute_path=($2::text || '/' || p.slug)
                         LIMIT 2",
                    )?
                    .query_map(params![target.repository_id, prefix], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<crate::database::Result<Vec<_>>>()?;
                Ok(slugs)
            })
            .map_err(database_error)?;
        let project = match slugs.as_slice() {
            [] => None,
            [slug]
                if !slug.is_empty()
                    && slug.len() <= 100
                    && slug
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
            {
                Some(parent.join(slug))
            }
            _ => {
                return Err(ProtocolError::new(
                    ErrorCode::ConfigurationConflict,
                    "deployment repository has an ambiguous or invalid project root",
                ));
            }
        };
        let native = self
            .files
            .deployment_dir(&target.deployment_id)
            .map_err(file_action_error)?;
        Ok(ProjectRuntime {
            project,
            native,
            removal: None,
            #[cfg(target_os = "linux")]
            legacy: None,
        })
    }

    pub(super) fn ensure_project_runtime(
        &self,
        target: &DeploymentTarget,
    ) -> Result<(), ProtocolError> {
        let runtime = self.project_runtime(target)?;
        match runtime.project {
            Some(project) => binding::ensure(
                &project,
                &runtime.native,
                &target.specification.name,
                target.caller_uid,
                target.caller_gid,
            ),
            None => binding::verify_unmanaged(&runtime.native),
        }
    }

    pub(super) fn verify_runtime_removal(
        &self,
        target: &DeploymentTarget,
        allow_legacy: bool,
        retiring: Option<&devcoordinator2_api::params::SupersededDeployment>,
    ) -> Result<ProjectRuntime, ProtocolError> {
        #[cfg(not(target_os = "linux"))]
        let _ = allow_legacy;
        #[cfg(target_os = "linux")]
        let legacy = self.preserve_legacy_runtime(target, allow_legacy, retiring)?;
        let mut runtime = self.project_runtime(target)?;
        #[cfg(target_os = "linux")]
        {
            runtime.legacy = legacy;
        }
        // A legacy review has already checked the complete handover before
        // either rename. A normal guarded removal has no private-file proof.
        if let Some(guard) = retiring {
            self.check_supersession(
                target,
                guard,
                runtime.retained().map(|file| file.relative.as_path()),
            )?;
        }
        match &runtime.project {
            Some(project) => {
                runtime.removal = Some(binding::verify_removal(
                    project,
                    &runtime.native,
                    &target.specification.name,
                )?);
            }
            None => binding::verify_unmanaged(&runtime.native)?,
        }
        Ok(runtime)
    }

    pub(super) fn recheck_preserved_runtime(
        &self,
        target: &DeploymentTarget,
        runtime: &ProjectRuntime,
    ) -> Result<bool, ProtocolError> {
        #[cfg(target_os = "linux")]
        if let Some(proof) = &runtime.legacy {
            self.recheck_legacy_runtime(target, proof)?;
            return Ok(true);
        }
        let _ = (target, runtime);
        Ok(false)
    }

    pub(super) fn cleanup_project_runtime(
        &self,
        target: &DeploymentTarget,
        runtime: &ProjectRuntime,
    ) -> Result<(), ProtocolError> {
        // Component shutdown and Git cleanup can take time. Do not follow a
        // different project's storage if membership changed in the meantime.
        let current = self.project_runtime(target)?;
        if current.project != runtime.project || current.native != runtime.native {
            return Err(ProtocolError::new(
                ErrorCode::ConfigurationConflict,
                "deployment project root changed during removal",
            ));
        }
        self.recheck_preserved_runtime(target, runtime)?;
        let removal = match &runtime.project {
            Some(project) => binding::remove(
                project,
                &runtime.native,
                &target.specification.name,
                runtime.removal.as_ref().ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::ConfigurationConflict,
                        "deployment removal was not preflighted",
                    )
                })?,
            )?,
            None => {
                binding::verify_unmanaged(&runtime.native)?;
                binding::Removal::Native
            }
        };
        match removal {
            #[cfg(target_os = "linux")]
            binding::Removal::Native if runtime.legacy.is_some() => {
                // No recursive cleanup is authorized by a preservation review.
                // Missing native is the replay of an already completed rmdir.
                match &runtime.legacy.as_ref().unwrap().native {
                    Some(native) => self
                        .files
                        .cleanup_empty_runtime_files(&target.deployment_id, native),
                    None => Ok(()),
                }
            }
            binding::Removal::Native => self.files.cleanup_runtime_files(&target.deployment_id),
            binding::Removal::EmptyNative(directory) => self
                .files
                .cleanup_empty_runtime_files(&target.deployment_id, &directory),
            binding::Removal::Persistent => self
                .files
                .cleanup_mounted_runtime_files(&target.deployment_id),
        }
        .map_err(file_action_error)
    }
}
