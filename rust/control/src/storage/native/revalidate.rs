//! A target-only observation, never a partial whole-inventory discovery.
use super::{Backend, DiscoveryBudget, HostBackend, git_bytes, git_worktree_bytes};
use crate::storage::{
    blocked, fs, hash, json,
    model::{Context, Locator, Record},
};
use devcoordinator2_api::{ProtocolError, storage as api};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct ReobserveCursor {
    host: Option<HostReobserve>,
}

struct HostReobserve {
    context: Context,
    context_signature: String,
    baseline: String,
    measurement: fs::MeasurementCursor,
    first: Option<fs::Measurement>,
    candidate: Option<Record>,
    phase: u8,
}

pub(crate) fn supports_revalidation(record: &Record) -> bool {
    let Locator::Directory { git_root, .. } = &record.locator else {
        return false;
    };
    (record.artifact.kind == api::Kind::Worktree
        && record.artifact.effect == api::Effect::SourceWorktree
        && record.discovered_effect == api::Effect::SourceWorktree
        && git_root.is_some())
        || (matches!(
            record.artifact.kind,
            api::Kind::Unknown | api::Kind::BuildOutput | api::Kind::DependencyCache
        ) && record.artifact.effect == api::Effect::Rebuildable
            && matches!(
                record.discovered_effect,
                api::Effect::Unknown | api::Effect::Rebuildable
            )
            && record.artifact.ownership == "cleanup_owned"
            && record.disposal_approved)
}

/// Only a real direct child of its explicitly configured generated root can
/// gain the closed-link proof. A disposal annotation cannot invent this scope.
pub(super) fn adopted_generated(record: &Record, context: &Context) -> bool {
    let Locator::Directory { path, root, .. } = &record.locator else {
        return false;
    };
    record.artifact.kind != api::Kind::Worktree
        && supports_revalidation(record)
        && path.parent() == Some(root.as_path())
        && context.roots.iter().any(|configured| {
            configured.path == *root
                && record.artifact.group_id.as_ref() == Some(&configured.root.root_id)
                && configured.root.kind == record.artifact.kind
                && configured.root.repository_id == record.artifact.repository_id
        })
}

fn regular_input(path: &Path) -> Result<(), ProtocolError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| blocked("repository_dependency_scope_unverified"))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    if metadata.len() > 1_048_576 {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    Ok(())
}

pub(super) fn verify_repository_checkout(
    record: &Record,
    path: &Path,
    root: &Path,
    git: Option<&Path>,
    context: &Context,
) -> Result<(), ProtocolError> {
    let main = git.ok_or_else(|| blocked("repository_dependency_scope_unverified"))?;
    let root_text = root
        .to_str()
        .ok_or_else(|| blocked("repository_dependency_scope_unverified"))?;
    let repository = context
        .repositories
        .iter()
        .find(|repository| {
            repository.root == *main
                && record.artifact.repository_id.as_ref() == Some(&repository.id)
        })
        .ok_or_else(|| blocked("repository_dependency_scope_unverified"))?;
    if !context
        .worktrees
        .iter()
        .any(|(id, checkout)| id == &repository.id && checkout == root)
        || !path.starts_with(root)
        || record.private_aliases.iter().any(|alias| alias != path)
    {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    let membership = git_worktree_bytes(main, context)?;
    if !membership.split(|byte| *byte == 0).any(|field| {
        field
            .strip_prefix(b"worktree ")
            .and_then(|value| std::str::from_utf8(value).ok())
            == Some(root_text)
    }) {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    let common = |checkout: &Path| -> Result<PathBuf, ProtocolError> {
        let bytes = git_bytes(
            checkout,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            context,
        )?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| blocked("repository_dependency_scope_unverified"))?;
        let common = Path::new(text.trim_end_matches('\n'));
        if !common.is_absolute() {
            return Err(blocked("repository_dependency_scope_unverified"));
        }
        Ok(common.to_owned())
    };
    if fs::identity(&common(root)?)? != fs::identity(&common(main)?)? {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    Ok(())
}

pub(super) fn adopted_cargo_target(record: &Record) -> bool {
    matches!(&record.locator, Locator::Directory {path, root, git_root: Some(_), ..}
        if path.parent() == Some(root.as_path()) && path.file_name().is_some_and(|name| name == "target"))
        && record.artifact.kind == api::Kind::BuildOutput
        && record.discovered_effect == api::Effect::Rebuildable
        && record.artifact.group_id.is_none()
        && supports_revalidation(record)
}

pub(super) fn cargo_baseline(
    record: &Record,
    path: &Path,
    root: &Path,
    git: Option<&Path>,
    context: &Context,
) -> Result<String, ProtocolError> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::io::Read;
    let invalid = || blocked("repository_cargo_scope_unverified");
    verify_repository_checkout(record, path, root, git, context)?;
    regular_input(&root.join("Cargo.toml"))?;
    regular_input(&path.join(".rustc_info.json"))?;
    if git_bytes(root, &["ls-files", "-z", "--", "Cargo.toml"], context)? != b"Cargo.toml\0"
        || git_bytes(root, &["check-ignore", "--", "target"], context)? != b"target\n"
    {
        return Err(invalid());
    }
    const SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let directory = fs::open_directory(path)?;
    let mut tag = std::fs::File::from(
        openat(
            &directory,
            "CACHEDIR.TAG",
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|_| invalid())?,
    );
    if !tag.metadata().map_err(|_| invalid())?.is_file() {
        return Err(invalid());
    }
    let mut signature = [0; 43];
    tag.read_exact(&mut signature).map_err(|_| invalid())?;
    if &signature != SIGNATURE {
        return Err(invalid());
    }
    let manifest = git_bytes(root, &["hash-object", "--", "Cargo.toml"], context)?;
    Ok(hash(
        json(&(
            root,
            fs::identity(path)?,
            &record.artifact.repository_id,
            manifest,
        ))?
        .as_bytes(),
    ))
}

pub(super) fn adopted_node_install(record: &Record) -> bool {
    matches!(&record.locator, Locator::Directory {path, git_root: Some(_), ..}
        if path.file_name().is_some_and(|name| name == "node_modules"))
        && record.artifact.kind == api::Kind::DependencyCache
        && record.discovered_effect == api::Effect::Rebuildable
        && record.artifact.group_id.is_none()
        && supports_revalidation(record)
}

pub(super) fn repository_dependency_baseline(
    record: &Record,
    path: &Path,
    root: &Path,
    git: Option<&Path>,
    context: &Context,
) -> Result<String, ProtocolError> {
    if !adopted_node_install(record) {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    verify_repository_checkout(record, path, root, git, context)?;
    let package_root = path
        .parent()
        .ok_or_else(|| blocked("repository_dependency_scope_unverified"))?;
    let package = package_root.join("package.json");
    regular_input(&package)?;
    let lock_name = if package_root.join("package-lock.json").is_file() {
        "package-lock.json"
    } else if package_root.join("pnpm-lock.yaml").is_file() {
        "pnpm-lock.yaml"
    } else {
        return Err(blocked("repository_dependency_scope_unverified"));
    };
    let lock = package_root.join(lock_name);
    regular_input(&lock)?;
    let marker = if path.join(".package-lock.json").is_file() {
        path.join(".package-lock.json")
    } else if path.join(".modules.yaml").is_file() {
        path.join(".modules.yaml")
    } else {
        return Err(blocked("repository_dependency_scope_unverified"));
    };
    regular_input(&marker)?;
    let relative = |file: &Path| -> Result<String, ProtocolError> {
        file.strip_prefix(root)
            .map_err(|_| blocked("repository_dependency_scope_unverified"))?
            .to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| blocked("repository_dependency_scope_unverified"))
    };
    let package_relative = relative(&package)?;
    let lock_relative = relative(&lock)?;
    let tracked_package = git_bytes(root, &["ls-files", "-z", "--", &package_relative], context)?;
    let tracked_lock = git_bytes(root, &["ls-files", "-z", "--", &lock_relative], context)?;
    if tracked_package.is_empty() || tracked_lock.is_empty() {
        return Err(blocked("repository_dependency_scope_unverified"));
    }
    let package_hash = git_bytes(root, &["hash-object", "--", &package_relative], context)?;
    let lock_hash = git_bytes(root, &["hash-object", "--", &lock_relative], context)?;
    let marker_identity = fs::identity(path)?;
    Ok(hash(
        json(&(
            root,
            record.artifact.repository_id.as_ref(),
            marker_identity,
            package_relative,
            package_hash,
            lock_relative,
            lock_hash,
        ))?
        .as_bytes(),
    ))
}

impl ReobserveCursor {
    #[cfg(feature = "root-acceptance")]
    pub(crate) fn awaiting_final_context(&self) -> bool {
        self.host.as_ref().is_some_and(|state| state.phase == 3)
    }

    pub(crate) fn needs_context(&self) -> bool {
        self.host.as_ref().is_none_or(|state| state.phase == 3)
    }
}

// Context is re-read after admission and again after measurement. Bind source
// ownership and safety inputs related to this target; unrelated repository
// activity must not make a target-only operation unusable. Full fresh guards
// below independently inspect every current use, mount, pin and lease.
fn context_signature(context: &Context, record: &Record) -> Result<String, ProtocolError> {
    let aliases = &record.private_aliases;
    let related = |path: &std::path::PathBuf| {
        aliases
            .iter()
            .any(|alias| path.starts_with(alias) || alias.starts_with(path))
    };
    let repositories = context
        .repositories
        .iter()
        .filter(|r| record.artifact.repository_id.as_ref() == Some(&r.id))
        .map(|r| (&r.id, &r.root, r.execution_uid))
        .collect::<Vec<_>>();
    let worktrees = context
        .worktrees
        .iter()
        .filter(|(_, path)| related(path))
        .collect::<Vec<_>>();
    let current = context
        .current_paths
        .iter()
        .filter(|path| related(path))
        .collect::<Vec<_>>();
    let active = context
        .active_worktrees
        .iter()
        .filter(|path| related(path))
        .collect::<Vec<_>>();
    let keys = std::iter::once(&record.resource_key)
        .chain(&record.ancestor_keys)
        .collect::<BTreeSet<_>>();
    let resources = |values: &[String]| {
        values
            .iter()
            .filter(|key| keys.contains(key))
            .cloned()
            .collect::<Vec<_>>()
    };
    let value = serde_json::json!({
        "repositories": repositories, "worktrees": worktrees,
        "roots": context.roots.iter().filter(|root| related(&root.path)).collect::<Vec<_>>(),
        "current_paths": current, "active_worktrees": active,
        "protected_resources": resources(&context.protected_resources),
        "protected_descendant": context.protected_ancestors.contains(&record.resource_key),
        "leased_resources": resources(&context.leased_resources),
        "leased_descendant": context.leased_ancestors.contains(&record.resource_key),
        "leased_target": context.leased_artifacts.contains(&record.artifact.artifact_id),
        "ignored_review": context.ignored_reviews.get(&record.resource_key),
    });
    Ok(hash(json(&value)?.as_bytes()))
}

pub(in crate::storage) fn ancestors(record: &Record) -> Result<Vec<String>, ProtocolError> {
    let mut keys = BTreeSet::new();
    for alias in &record.private_aliases {
        for parent in alias.ancestors().skip(1) {
            let (device, inode) = fs::identity(parent)?;
            keys.insert(format!("fs:{device}:{inode}"));
        }
    }
    Ok(keys.into_iter().collect())
}

impl HostBackend {
    pub(super) fn relocation_stamp_matches(&self, record: &Record) -> Result<bool, ProtocolError> {
        use crate::database::OptionalExtension;
        let latest = self.database.read(|connection| {
            Ok(connection.query_row(
                "SELECT COALESCE(change_json->>'relocation_id',''),actor FROM storage_changes
                 WHERE artifact_id=$1 AND kind='source_paths_relocated' ORDER BY sequence DESC LIMIT 1",
                [&record.artifact.artifact_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            ).optional()?)
        }).map_err(crate::storage::db_error)?;
        let Some((id, actor)) = latest else {
            return Ok(false);
        };
        Ok(!id.is_empty()
            && actor == format!("relocation:{id}")
            && record.fingerprint
                == crate::storage::lifecycle::relocation_fingerprint(&record.locator, &id)?)
    }

    fn revalidation_baseline(
        &self,
        record: &Record,
        path: &Path,
        root: &Path,
        git: Option<&Path>,
        context: &Context,
    ) -> Result<String, ProtocolError> {
        if record.artifact.kind == api::Kind::Worktree {
            let main = git.ok_or_else(|| blocked("git_owner_unknown"))?;
            self.revalidation_membership(record, path, main, context)?;
            return self.worktree_baseline(path, main, context);
        }
        if let Some(build) = &record.cargo_build {
            super::super::builds::validate(&self.database, record, context)?;
            return Ok(hash(json(build)?.as_bytes()));
        }
        if record.next_output_baseline.is_some() || record.approved_legacy_next() {
            return self.validate_next_output(record, path, root, git, context);
        }
        if adopted_cargo_target(record) {
            return cargo_baseline(record, path, root, git, context);
        }
        if record.artifact.kind == api::Kind::DependencyCache
            && path.file_name().and_then(|name| name.to_str()) == Some("node_modules")
        {
            return repository_dependency_baseline(record, path, root, git, context);
        }
        // A disposal annotation alone cannot invent a directory scope. Bind
        // this exact child to its still-registered physical root and owner.
        let configured = context
            .roots
            .iter()
            .find(|configured| {
                configured.path == root
                    && record.artifact.group_id.as_ref() == Some(&configured.root.root_id)
            })
            .ok_or_else(|| blocked("revalidation_root_membership_changed"))?;
        if path.parent() != Some(root)
            || configured.root.kind != record.artifact.kind
            || configured.root.repository_id != record.artifact.repository_id
        {
            return Err(blocked("revalidation_root_membership_changed"));
        }
        if fs::identity(root)? != (configured.device, configured.inode) {
            return Err(blocked("configured_root_identity_changed"));
        }
        if record
            .private_aliases
            .iter()
            .any(|alias| !alias.starts_with(root))
        {
            return Err(blocked("external_alias"));
        }
        let owner = record
            .artifact
            .repository_id
            .as_ref()
            .and_then(|id| {
                context
                    .repositories
                    .iter()
                    .find(|repository| &repository.id == id)
            })
            .ok_or_else(|| blocked("ownership_unknown"))?;
        let proof = self.configured_proof(record, context)?;
        if git.is_some_and(|git| git != owner.root || proof.is_none()) {
            return Err(blocked("git_owner_unknown"));
        }
        Ok(hash(json(&(configured, proof))?.as_bytes()))
    }

    pub(super) fn revalidation_membership(
        &self,
        record: &Record,
        path: &Path,
        main: &Path,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        let repository = context
            .repositories
            .iter()
            .find(|r| r.root == main && record.artifact.repository_id.as_ref() == Some(&r.id))
            .ok_or_else(|| blocked("git_owner_unknown"))?;
        if !context
            .worktrees
            .iter()
            .any(|(id, worktree)| id == &repository.id && worktree == path)
        {
            return Err(blocked("worktree_membership_changed"));
        }
        // A database row or stale Git worktree entry alone cannot prove that
        // this directory still belongs to the registered source repository.
        let membership = git_worktree_bytes(main, context)?;
        use std::os::unix::ffi::OsStrExt;
        if !membership
            .split(|b| *b == 0)
            .any(|field| field.strip_prefix(b"worktree ") == Some(path.as_os_str().as_bytes()))
        {
            return Err(blocked("worktree_membership_changed"));
        }
        let common = |root: &Path| -> Result<std::path::PathBuf, ProtocolError> {
            let bytes = git_bytes(
                root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                context,
            )?;
            let text = std::str::from_utf8(&bytes).map_err(|_| blocked("git_owner_unknown"))?;
            let path = Path::new(text.trim_end_matches('\n'));
            if !path.is_absolute() {
                return Err(blocked("git_owner_unknown"));
            }
            Ok(path.into())
        };
        if fs::identity(&common(path)?)? != fs::identity(&common(main)?)? {
            return Err(blocked("worktree_membership_changed"));
        }
        Ok(())
    }

    pub(super) fn reobserve_worktree_step(
        &self,
        record: &Record,
        context: &Context,
        cursor: &mut ReobserveCursor,
        budget: DiscoveryBudget,
    ) -> Result<Option<Record>, ProtocolError> {
        let Locator::Directory {
            path,
            device,
            inode,
            root,
            git_root,
        } = &record.locator
        else {
            return Err(blocked("revalidation_target_unsupported"));
        };
        if !supports_revalidation(record) {
            return Err(blocked("revalidation_target_unsupported"));
        }
        if fs::identity(path)? != (*device, *inode)
            || record.resource_key != format!("fs:{device}:{inode}")
        {
            return Err(blocked("identity_changed"));
        }
        for alias in &record.private_aliases {
            if fs::identity(alias)? != (*device, *inode) {
                return Err(blocked("identity_changed"));
            }
        }
        if ancestors(record)? != record.ancestor_keys {
            return Err(blocked("revalidation_inputs_changed"));
        }
        if cursor.host.is_none() {
            let baseline =
                self.revalidation_baseline(record, path, root, git_root.as_deref(), context)?;
            let mut context = context.clone();
            context.discovering = true;
            // Never reuse a whole-scan container snapshot, including on restart.
            context.docker_snapshot = Some(std::sync::Arc::new(self.container_rows()?));
            context.docker_unavailable = false;
            context.discovery_measurements.clear();
            cursor.host = Some(HostReobserve {
                context_signature: context_signature(&context, record)?,
                baseline,
                measurement: fs::MeasurementCursor::for_tree(path, super::tree_scope(record))?,
                context,
                first: None,
                candidate: None,
                phase: 1,
            });
            return Ok(None);
        }
        let state = cursor
            .host
            .as_mut()
            .expect("target observation initialized");
        if state.phase == 3 {
            let mut fresh = context.clone();
            fresh.discovering = true;
            fresh.docker_snapshot = Some(std::sync::Arc::new(self.container_rows()?));
            fresh.docker_unavailable = false;
            fresh.discovery_measurements = state.context.discovery_measurements.clone();
            let candidate = state.candidate.as_ref().expect("candidate measured");
            // Run every native guard before reporting context drift so a new
            // active consumer, pin, lease or source change keeps its real reason.
            self.validate(candidate, &fresh, &[])?;
            if context_signature(&fresh, record)? != state.context_signature
                || self.revalidation_baseline(record, path, root, git_root.as_deref(), &fresh)?
                    != state.baseline
            {
                return Err(blocked("revalidation_inputs_changed"));
            }
            let mut result = state.candidate.take().expect("candidate measured");
            if result.cargo_build.as_ref().is_some_and(|b| b.retained()) {
                result.blockers.push("retained_release".into());
            }
            result.artifact.verified_at_ms = Some(fresh.now_ms);
            state.phase = 4;
            return Ok(Some(result));
        }
        if state.phase == 4 {
            return Err(blocked("revalidation_already_complete"));
        }
        let Some(measured) = state.measurement.step(budget.entries, budget.elapsed)? else {
            return Ok(None);
        };
        if (measured.device, measured.inode) != (*device, *inode) {
            return Err(blocked("identity_changed"));
        }
        if record.artifact.kind != api::Kind::Worktree && measured.protected_metadata {
            return Err(blocked("protected_source_or_credentials"));
        }
        if state.phase == 1 {
            state
                .context
                .discovery_measurements
                .insert(path.clone(), measured.clone());
            let mut candidate = self.directory_candidate(
                path,
                root,
                git_root.as_deref(),
                record.artifact.kind,
                record.discovered_effect != api::Effect::Unknown,
                &state.context,
            )?;
            // A legacy record starts without a typed manifest. A missing
            // manifest during this walk cannot count as a matching one.
            let next_matches = if record.approved_legacy_next() {
                candidate.next_output_baseline.as_ref() == Some(&state.baseline)
                    && record.same_legacy_next_output(&candidate)
            } else {
                candidate.next_output_baseline == record.next_output_baseline
            };
            if !next_matches {
                return Err(blocked("next_build_inputs_changed"));
            }
            if candidate.locator != record.locator
                || candidate.resource_key != record.resource_key
                || candidate.artifact.artifact_id
                    != *record
                        .cargo_build
                        .as_ref()
                        .map(|b| &b.native_id)
                        .unwrap_or(&record.artifact.artifact_id)
            {
                return Err(blocked("identity_changed"));
            }
            // A committed source move stamps its exact locator and transaction ID.
            // Keep that identity when refreshing the same physical artifact.
            if candidate.fingerprint != record.fingerprint {
                if !self.relocation_stamp_matches(record)? {
                    return Err(blocked("identity_changed"));
                }
                candidate.fingerprint.clone_from(&record.fingerprint);
            }
            candidate.artifact = api::Artifact {
                allocated_bytes: candidate.artifact.allocated_bytes,
                verified_at_ms: Some(state.context.now_ms),
                ..record.artifact.clone()
            };
            candidate.private_aliases = record.private_aliases.clone();
            candidate.cargo_build = record.cargo_build.clone();
            candidate.disposal_approved = record.disposal_approved;
            candidate.disposal_reason = record.disposal_reason.clone();
            candidate.ignored_review = record.ignored_review.clone();
            candidate.owner_deployment = record.owner_deployment.clone();
            candidate.configured_checkout = record.configured_checkout.clone();
            if candidate.disposal_approved {
                candidate
                    .blockers
                    .retain(|b| b != "disposal_not_authorized" && b != "ownership_unknown");
            }
            candidate.ancestor_keys = ancestors(&candidate)?;
            if candidate.configured_checkout.is_none()
                && adopted_generated(&candidate, &state.context)
            {
                candidate.configured_checkout =
                    self.configured_proof(&candidate, &state.context)?;
                if candidate.configured_checkout.is_some()
                    && !record.same_configured_output(&candidate)
                {
                    return Err(blocked("activity_changed"));
                }
            }
            self.validate(&candidate, &state.context, &[])?;
            if let Some(blocker) = candidate
                .blockers
                .iter()
                .find(|b| b.as_str() != "disposal_not_authorized")
            {
                return Err(blocked(blocker));
            }
            state.candidate = Some(candidate);
            state.first = Some(measured);
            // Repeat the bounded walk; activity during observation is a failed
            // refresh, never a timestamp-only success.
            state.measurement = fs::MeasurementCursor::for_tree(path, super::tree_scope(record))?;
            state.phase = 2;
        } else {
            if state.first.as_ref() != Some(&measured) {
                return Err(blocked("activity_changed"));
            }
            state
                .context
                .discovery_measurements
                .insert(path.clone(), measured);
            state.phase = 3;
        }
        Ok(None)
    }
}
