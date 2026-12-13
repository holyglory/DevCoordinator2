//! Select deployment storage from explicit project membership. Native runtime
//! paths remain stable for Git, saved generations, units and process logs.
mod binding;

use std::path::{Path, PathBuf};

use crate::database::params;
use devcoordinator2_api::{ErrorCode, ProtocolError};

use super::{DeploymentTarget, Deployments, database_error, file_action_error};

#[derive(PartialEq, Eq)]
pub(super) struct ProjectRuntime {
    project: Option<PathBuf>,
    native: PathBuf,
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
        Ok(ProjectRuntime { project, native })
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
    ) -> Result<ProjectRuntime, ProtocolError> {
        let runtime = self.project_runtime(target)?;
        match &runtime.project {
            Some(project) => {
                binding::verify_removal(project, &runtime.native, &target.specification.name)?
            }
            None => binding::verify_unmanaged(&runtime.native)?,
        }
        Ok(runtime)
    }

    pub(super) fn cleanup_project_runtime(
        &self,
        target: &DeploymentTarget,
        runtime: &ProjectRuntime,
    ) -> Result<(), ProtocolError> {
        // Component shutdown and Git cleanup can take time. Do not follow a
        // different project's storage if membership changed in the meantime.
        if self.project_runtime(target)? != *runtime {
            return Err(ProtocolError::new(
                ErrorCode::ConfigurationConflict,
                "deployment project root changed during removal",
            ));
        }
        let removal = match &runtime.project {
            Some(project) => binding::remove(project, &runtime.native, &target.specification.name)?,
            None => {
                binding::verify_unmanaged(&runtime.native)?;
                binding::Removal::Native
            }
        };
        match removal {
            binding::Removal::Native => self.files.cleanup_runtime_files(&target.deployment_id),
            binding::Removal::Persistent => self
                .files
                .cleanup_mounted_runtime_files(&target.deployment_id),
        }
        .map_err(file_action_error)
    }
}
