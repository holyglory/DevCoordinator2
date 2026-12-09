//! Explicit, reversible same-filesystem Compose source rebinding. Expanded
//! configuration stays in root-private files; ordinary receipts contain hashes
//! and exact native identities only. Originals are retained, never recreated.
use super::*;
use crate::repository::relocation::compose_rebind::{self as authority, Binding};
use devcoordinator2_api::project::relocation::{self as api, RebindAction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod native;

const REBIND_DOCKER_TIME: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Serialize, Deserialize)]
struct Payload {
    path: PathBuf,
    #[serde(default)]
    named_volume: bool,
    fingerprint: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Container {
    id: String,
    service: String,
    name: String,
    recovery_name: String,
    image: String,
    snapshot: String,
    layers: String,
    runtime: String,
    native_recipe: PathBuf,
    native_sha: String,
    mounts: Value,
    hostname: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Component {
    deployment_id: String,
    #[serde(flatten)]
    binding: Binding,
    original_project: String,
    generation: u32,
    source: PathBuf,
    base_recipe: PathBuf,
    base_sha: String,
    recipe: Option<PathBuf>,
    recipe_sha: Option<String>,
    #[serde(default)]
    native_log: Option<PathBuf>,
    containers: Vec<Container>,
    payloads: Vec<Payload>,
    resources: Value,
}

#[derive(Clone, Serialize, Deserialize)]
struct Journal {
    schema: u32,
    phase: String,
    original: crate::repository::relocation::consumers::RelocationConsumer,
    #[serde(default)]
    metadata: String,
    bindings: Vec<Component>,
    #[serde(default)]
    recovery_images: Vec<String>,
}

fn failed(message: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ConfigurationConflict, message)
}
fn private_error(_: impl std::fmt::Display) -> ProtocolError {
    failed(
        "private Compose recovery input or native action failed; original data and recovery identities were retained",
    )
}
fn sha(value: impl AsRef<[u8]>) -> String {
    Sha256::digest(value.as_ref())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn value_sha(value: &Value) -> String {
    sha(serde_json::to_vec(value).unwrap())
}
fn reference(request: &api::Rebind) -> api::Reference {
    api::Reference {
        relocation_id: request.relocation_id.clone(),
        expected_fingerprint: request.expected_fingerprint.clone(),
    }
}
fn private_json(path: &Path, expected: &str) -> Result<Value, ProtocolError> {
    let directory = crate::storage::fs::open_directory(
        path.parent()
            .ok_or_else(|| failed("private recipe parent is invalid"))?,
    )?;
    let fd = rustix::fs::openat(
        &directory,
        path.file_name()
            .ok_or_else(|| failed("private recipe name is invalid"))?,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(private_error)?;
    let file = std::fs::File::from(fd);
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().map_err(private_error)?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > 2 * 1024 * 1024
    {
        return Err(failed("private recovery recipe ownership or size changed"));
    }
    let mut bytes = Vec::new();
    file.take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(private_error)?;
    if bytes.len() > 2 * 1024 * 1024 || sha(&bytes) != expected {
        return Err(failed(
            "private recovery recipe differs from its prepared hash",
        ));
    }
    serde_json::from_slice(&bytes).map_err(private_error)
}

/// Recheck exact stopped replacements and retained payloads at the final
/// relocation boundary, outside the authority database's read/write lane.
pub(crate) fn verify_receipts(
    receipt: &api::Receipt,
    consumers: &[crate::repository::relocation::consumers::RelocationConsumer],
    journals: &[Value],
) -> Result<(), ProtocolError> {
    let state = authority::State {
        receipt: receipt.clone(),
        consumers: consumers.to_vec(),
    };
    let _budget = crate::docker::DockerCommandBudget::enter(REBIND_DOCKER_TIME);
    let docker = DockerCli::system();
    for value in journals {
        let journal: Journal = serde_json::from_value(value.clone()).map_err(private_error)?;
        if journal.phase != "rebound" {
            return Err(failed(
                "pending Compose recovery must be completed before source verification",
            ));
        }
        for component in &journal.bindings {
            state.checkpoint()?;
            native::verify_payloads(component, &state, true)?;
            native::validate_candidate_project(&docker, component, &state, false)?;
        }
    }
    Ok(())
}

impl Deployments {
    pub(crate) fn relocate_rebind(
        &self,
        request: api::Rebind,
        caller: &Caller,
    ) -> Result<api::Receipt, ProtocolError> {
        let reference = reference(&request);
        let state = self.registry.rebind_state(&reference, caller)?;
        let _budget = crate::docker::DockerCommandBudget::enter(REBIND_DOCKER_TIME);
        let ids = state
            .receipt
            .pending_deployments
            .iter()
            .cloned()
            .chain(
                state
                    .consumers
                    .iter()
                    .filter(|consumer| {
                        consumer
                            .components
                            .iter()
                            .any(|component| component.kind == "compose")
                    })
                    .map(|consumer| consumer.deployment_id.clone()),
            )
            .collect::<BTreeSet<_>>();
        let mut guards = Vec::new();
        for id in &ids {
            guards.push(self.acquire_busy(id)?);
        }
        self.registry.rebind_check_contents(
            &reference,
            caller,
            !matches!(request.action, RebindAction::Apply),
        )?;
        for consumer in &state.consumers {
            state.checkpoint()?;
            let stored =
                match self
                    .registry
                    .rebind_journal(&reference, &consumer.deployment_id, caller)
                {
                    Ok(value) => value,
                    Err(_error)
                        if !consumer
                            .components
                            .iter()
                            .any(|component| component.compose_rebind_required) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            let mut journal: Journal = serde_json::from_value(stored).map_err(private_error)?;
            match request.action {
                RebindAction::Freeze => {
                    if matches!(journal.phase.as_str(), "frozen" | "applying" | "rebound") {
                        continue;
                    }
                    journal =
                        self.freeze_source_rebind(&reference, &state, &journal.original, caller)?;
                    self.registry.rebind_save(
                        &reference,
                        &consumer.deployment_id,
                        &serde_json::to_value(&journal).unwrap(),
                        caller,
                    )?;
                }
                RebindAction::Apply => {
                    if journal.phase == "rebound" {
                        self.verify_rebound_components(&state, &journal)?;
                        continue;
                    }
                    if !matches!(journal.phase.as_str(), "frozen" | "applying") {
                        return Err(failed(
                            "freeze the stopped Compose recovery inputs before moving the source",
                        ));
                    }
                    self.verify_source_rebind_metadata(&journal)?;
                    journal.phase = "applying".into();
                    self.registry.rebind_save(
                        &reference,
                        &consumer.deployment_id,
                        &serde_json::to_value(&journal).unwrap(),
                        caller,
                    )?;
                    for index in 0..journal.bindings.len() {
                        let result = self.apply_source_rebind_component(
                            &reference,
                            &state,
                            &mut journal.bindings[index],
                        );
                        self.registry.rebind_save(
                            &reference,
                            &consumer.deployment_id,
                            &serde_json::to_value(&journal).unwrap(),
                            caller,
                        )?;
                        result?;
                    }
                    self.verify_rebound_components(&state, &journal)?;
                    self.registry
                        .rebind_check_contents(&reference, caller, false)?;
                    journal.phase = "rebound".into();
                    let bindings = journal
                        .bindings
                        .iter()
                        .map(|component| {
                            (
                                component.binding.component.clone(),
                                component.binding.project.clone(),
                            )
                        })
                        .collect::<Vec<_>>();
                    self.registry.rebind_publish(
                        &reference,
                        &consumer.deployment_id,
                        &serde_json::to_value(&journal).unwrap(),
                        &bindings,
                        &journal.metadata,
                        caller,
                        false,
                    )?;
                }
                RebindAction::Restore => {
                    self.restore_source_rebind(&reference, &state, &mut journal, caller)?;
                    journal.phase = "frozen".into();
                    let bindings = journal
                        .bindings
                        .iter()
                        .map(|component| {
                            (
                                component.binding.component.clone(),
                                component.original_project.clone(),
                            )
                        })
                        .collect::<Vec<_>>();
                    self.registry.rebind_publish(
                        &reference,
                        &consumer.deployment_id,
                        &serde_json::to_value(&journal).unwrap(),
                        &bindings,
                        &journal.metadata,
                        caller,
                        true,
                    )?;
                }
            }
        }
        Ok(self.registry.rebind_state(&reference, caller)?.receipt)
    }

    fn verify_source_rebind_metadata(&self, journal: &Journal) -> Result<(), ProtocolError> {
        let current = self
            .database
            .read(|connection| authority::metadata(connection, &journal.original.deployment_id))
            .map_err(database_error)?;
        if current != journal.metadata {
            return Err(failed(
                "deployment ports, grants or routing changed since source rebinding was frozen",
            ));
        }
        let row = self
            .store
            .get(&journal.original.deployment_id)?
            .ok_or_else(|| failed("prepared deployment disappeared"))?;
        if row.state != "stopped"
            || row.spec_fingerprint != journal.original.spec_fingerprint
            || row.current_generation != journal.original.current_generation
            || row.previous_generation != journal.original.previous_generation
        {
            return Err(failed(
                "deployment state or retained generation selection changed during rebinding",
            ));
        }
        Ok(())
    }

    fn freeze_source_rebind(
        &self,
        reference: &api::Reference,
        state: &authority::State,
        original: &crate::repository::relocation::consumers::RelocationConsumer,
        caller: &Caller,
    ) -> Result<Journal, ProtocolError> {
        let mut target = self.resolve_recorded_target(&original.deployment_id, caller)?;
        target.caller_uid = original.owner_uid;
        target.caller_gid = primary_gid(original.owner_uid).map_err(private_error)?;
        if target.caller_uid == 0 {
            return Err(failed(
                "Compose rebinding requires the recorded non-root deployment owner",
            ));
        }
        let metadata = self
            .database
            .read(|connection| authority::metadata(connection, &original.deployment_id))
            .map_err(database_error)?;
        let mut journal = Journal {
            schema: 1,
            phase: "frozen".into(),
            original: original.clone(),
            metadata,
            bindings: Vec::new(),
            recovery_images: Vec::new(),
        };
        for saved in original
            .components
            .iter()
            .filter(|component| component.compose_rebind_required)
        {
            let spec = target
                .specification
                .component(&saved.name)
                .ok_or_else(|| failed("saved Compose specification is absent"))?;
            if spec.kind != ComponentKind::Compose {
                return Err(failed(
                    "source rebinding requires exact owned Compose services",
                ));
            }
            let generation = saved
                .generation
                .filter(|value| *value > 0)
                .or(original.current_generation)
                .ok_or_else(|| failed("Compose generation receipt is missing"))?;
            let source = original
                .generation_paths
                .iter()
                .find(|(number, _)| *number == generation)
                .map(|(_, path)| path.clone())
                .ok_or_else(|| failed("Compose generation source is missing"))?;
            let context = self.compose_context(&target, spec, &source, generation)?;
            if saved.binding_identity.as_deref() != Some(context.project.as_str()) {
                return Err(failed(
                    "Compose project no longer matches its recorded binding",
                ));
            }
            let base = self
                .docker
                .compose_resolved_config(&context)
                .map_err(private_error)?;
            let component = native::freeze(
                self, reference, state, original, saved, &context, base, generation,
            )?;
            journal.bindings.push(component);
        }
        if journal.bindings.is_empty() {
            return Err(failed(
                "the prepared relocation has no stopped Compose rebind consumers",
            ));
        }
        self.verify_source_rebind_metadata(&journal)?;
        Ok(journal)
    }

    fn apply_source_rebind_component(
        &self,
        reference: &api::Reference,
        state: &authority::State,
        component: &mut Component,
    ) -> Result<(), ProtocolError> {
        native::verify_originals(self, reference, state, component, true)?;
        native::verify_payloads(component, state, true)?;
        let base = private_json(&component.base_recipe, &component.base_sha)?;
        let recipe = native::replacement_recipe(&base, component, state)?;
        let bytes = serde_json::to_vec(&recipe).unwrap();
        let path = self
            .files
            .source_rebind_file(
                &component.deployment_id,
                &reference.relocation_id,
                &format!("{}-replacement.json", component.binding.component),
                &bytes,
            )
            .map_err(private_error)?;
        component.recipe = Some(path.clone());
        component.recipe_sha = Some(sha(&bytes));
        let parent = crate::storage::fs::open_directory(
            path.parent()
                .ok_or_else(|| failed("private recovery log directory is invalid"))?,
        )?;
        let name = format!("{}-native.log", component.binding.component);
        let file = std::fs::File::from(
            rustix::fs::openat(
                &parent,
                name.as_str(),
                rustix::fs::OFlags::WRONLY
                    | rustix::fs::OFlags::CREATE
                    | rustix::fs::OFlags::APPEND
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC
                    | rustix::fs::OFlags::NONBLOCK,
                rustix::fs::Mode::from_raw_mode(0o600),
            )
            .map_err(private_error)?,
        );
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata().map_err(private_error)?;
            if !metadata.is_file()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o077 != 0
            {
                return Err(failed("private recovery log ownership changed"));
            }
        }
        component.native_log = Some(path.parent().unwrap().join(name));
        native::validate_candidate_project(self.docker.as_ref(), component, state, true)?;
        for container in &component.containers {
            let id = ExactContainerId::parse(container.id.clone()).map_err(private_error)?;
            let info = self.docker.inspect(&id).map_err(private_error)?;
            if info["Name"].as_str() == Some(format!("/{}", container.name).as_str()) {
                self.docker
                    .rename_stopped_container(&id, &container.recovery_name)
                    .map_err(private_error)?;
            } else if info["Name"].as_str()
                != Some(format!("/{}", container.recovery_name).as_str())
            {
                return Err(failed(
                    "original stopped container was renamed outside this recovery plan",
                ));
            }
        }
        let context = ComposeContext {
            project: component.binding.project.clone(),
            files: vec![path],
            cwd: crate::repository::relocation::consumers::relocated_path(
                &component.source,
                Path::new(&state.receipt.old_path),
                Some(Path::new(&state.receipt.new_path)),
            ),
            env_files: Vec::new(),
        };
        let services = recipe["services"]
            .as_object()
            .ok_or_else(|| failed("prepared Compose services are missing"))?
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        self.docker
            .compose_create_stopped(&context, &services, Some(Arc::new(Mutex::new(file))))
            .map_err(private_error)?;
        native::validate_candidate_project(self.docker.as_ref(), component, state, false)?;
        native::verify_payloads(component, state, true)
    }

    fn verify_rebound_components(
        &self,
        state: &authority::State,
        journal: &Journal,
    ) -> Result<(), ProtocolError> {
        self.verify_source_rebind_metadata(journal)?;
        for component in &journal.bindings {
            native::validate_candidate_project(self.docker.as_ref(), component, state, false)?;
            native::verify_payloads(component, state, true)?;
        }
        Ok(())
    }

    fn restore_source_rebind(
        &self,
        reference: &api::Reference,
        state: &authority::State,
        journal: &mut Journal,
        caller: &Caller,
    ) -> Result<(), ProtocolError> {
        if journal.phase == "awaiting_freeze" {
            return Err(failed(
                "this stopped Compose binding has not been frozen or replaced; retry freeze on the original source or cancel the prepared relocation",
            ));
        }
        self.verify_source_rebind_metadata(journal)?;
        for component in journal.bindings.clone() {
            native::verify_payloads(&component, state, false)?;
            native::validate_candidate_project(self.docker.as_ref(), &component, state, true)?;
            for id in self
                .docker
                .compose_container_ids(&component.binding.project)
                .map_err(private_error)?
            {
                let info = self.docker.inspect(&id).map_err(private_error)?;
                native::verify_new_container(&info, &component, state, false)?;
                // Replacements have never run during a pending migration. The
                // original containers and immutable layer copies remain intact.
                if info
                    .pointer("/State/StartedAt")
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.starts_with("0001-"))
                {
                    return Err(failed(
                        "a replacement was started; preserve its new data and recover it explicitly",
                    ));
                }
                let tag = format!(
                    "dc2-rebind-{}-{}:restore",
                    reference.relocation_id,
                    &sha(id.as_str())[..12]
                );
                let image = self
                    .docker
                    .snapshot_stopped_container(&id, &tag, &reference.relocation_id)
                    .map_err(private_error)?;
                if !journal.recovery_images.contains(&image) {
                    journal.recovery_images.push(image);
                }
                journal.phase = "restoring".into();
                self.registry.rebind_save(
                    reference,
                    &journal.original.deployment_id,
                    &serde_json::to_value(&journal).unwrap(),
                    caller,
                )?;
                self.docker
                    .remove_container_verified(&id, false)
                    .map_err(private_error)?;
            }
            for container in &component.containers {
                let id = ExactContainerId::parse(container.id.clone()).map_err(private_error)?;
                let info = self.docker.inspect(&id).map_err(private_error)?;
                native::verify_original(&info, container, &component, false, state)?;
                if info["Name"].as_str() != Some(format!("/{}", container.name).as_str()) {
                    self.docker
                        .rename_stopped_container(&id, &container.name)
                        .map_err(private_error)?;
                }
            }
        }
        Ok(())
    }

    /// Normal controls keep the rebound native project and existing resources.
    /// The original source specification, environment and commands stay intact.
    pub(super) fn rebound_compose_context(
        &self,
        target: &DeploymentTarget,
        component: &ComponentSpec,
        mut context: ComposeContext,
    ) -> Result<ComposeContext, ProtocolError> {
        let Some(binding) = self
            .database
            .read(|connection| {
                authority::binding(connection, &target.deployment_id, &component.name)
            })
            .map_err(database_error)?
        else {
            return Ok(context);
        };
        let resources = private_json(&binding.override_path, &binding.override_sha)?;
        let original = resources
            .pointer("/x-devcoordinator-rebind/original_project")
            .and_then(Value::as_str)
            .ok_or_else(|| failed("private resource binding identity is invalid"))?;
        context.project = original.into();
        let desired = self
            .docker
            .compose_resolved_config(&context)
            .map_err(private_error)?;
        native::resource_compatible(&desired, &resources, &component.services)?;
        context.project = binding.project;
        context.files.push(binding.override_path);
        Ok(context)
    }
}
