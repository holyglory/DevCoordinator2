//! A source-origin row is provenance, not the serving checkout. Prove both
//! immutable retained generations and the unchanged native runtime before
//! rebinding only that provenance. No source, unit, container or input is made.
use super::*;
use crate::docker::{DockerControl, ExactContainerId};
use crate::repository_config::{ComponentKind, ComponentSpec};
use crate::systemd::SystemdControl;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

pub(super) struct Candidate<'a> {
    pub deployment: &'a str,
    pub repository: &'a str,
    pub worktree: &'a str,
    pub name: &'a str,
    pub uid: u32,
    pub source_path: &'a Path,
    pub specification: &'a serde_json::Value,
    pub spec_fingerprint: &'a str,
    pub generations: &'a [draft::Generation],
    pub origins: &'a [(u32, String, PathBuf)],
    pub current: Option<u32>,
    pub previous: Option<u32>,
    pub moving_worktree: &'a str,
    pub old: &'a Path,
    pub context: Option<&'a DeploymentInputContext>,
}

pub(super) struct Proof {
    pub record: String,
    pub inputs: String,
}

fn failed(message: &str) -> DatabaseError {
    DatabaseError::Domain(blocked(message))
}

fn process_identity(pid: u32, uid: u32) -> Result<u64, DatabaseError> {
    let root = PathBuf::from(format!("/proc/{pid}"));
    if std::fs::metadata(&root)
        .map_err(|_| failed("independent process identity is unavailable"))?
        .uid()
        != uid
    {
        return Err(failed(
            "independent process owner differs from its recorded execution account",
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(root.join("stat"))
        .map_err(|_| failed("independent process start identity is unavailable"))?
        .take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| failed("independent process start identity is unavailable"))?;
    if bytes.len() > 8192 {
        return Err(failed(
            "independent process stat exceeds its observation bound",
        ));
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| failed("independent process stat is invalid"))?;
    let (_, fields) = text
        .rsplit_once(") ")
        .ok_or_else(|| failed("independent process stat is invalid"))?;
    let fields: Vec<_> = fields.split_whitespace().collect();
    if fields
        .first()
        .is_none_or(|state| matches!(*state, "Z" | "X"))
    {
        return Err(failed("independent process is no longer running"));
    }
    fields
        .get(19)
        .and_then(|value| value.parse().ok())
        .filter(|ticks| *ticks > 0)
        .ok_or_else(|| failed("independent process start identity is unavailable"))
}

fn process(
    candidate: &Candidate<'_>,
    spec: &ComponentSpec,
    component: &RelocationComponent,
    current: &Path,
    number: u32,
) -> Result<String, DatabaseError> {
    let context = candidate
        .context
        .ok_or_else(|| failed("independent generation input context is unavailable"))?;
    let prefix = context
        .unit_prefix
        .as_deref()
        .ok_or_else(|| failed("independent generation instance identity is unavailable"))?;
    let expected = format!(
        "{prefix}-{}-{}-g{number}.service",
        candidate.deployment, component.name
    );
    if component.generation != Some(number)
        || component.binding_kind.as_deref() != Some("unit")
        || component.binding_identity.as_deref() != Some(expected.as_str())
    {
        return Err(failed(
            "independent process binding differs from its recorded generation",
        ));
    }
    let systemd = crate::systemd::SystemdCli::default();
    let values: BTreeMap<_, _> = systemd
        .show_unit(
            &expected,
            &[
                "Id",
                "LoadState",
                "ActiveState",
                "SubState",
                "MainPID",
                "ExecMainStartTimestampMonotonic",
                "ControlGroup",
                "WorkingDirectory",
                "User",
                "EnvironmentFiles",
                "ExecStart",
            ],
        )
        .map_err(|_| failed("independent process runtime cannot be inspected"))?
        .into_iter()
        .collect();
    if values.get("Id") != Some(&expected)
        || values.get("LoadState").map(String::as_str) != Some("loaded")
        || values.get("ActiveState").map(String::as_str) != Some("active")
        || values.get("SubState").map(String::as_str) != Some("running")
        || values
            .get("User")
            .and_then(|value| value.parse::<u32>().ok())
            != Some(candidate.uid)
    {
        return Err(failed(
            "independent process native identity or running state differs",
        ));
    }
    let pid = values
        .get("MainPID")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 0)
        .ok_or_else(|| failed("independent process has no verified native PID"))?;
    let ticks = process_identity(pid, candidate.uid)?;
    if values
        .get("ExecMainStartTimestampMonotonic")
        .and_then(|value| value.parse::<u64>().ok())
        .is_none_or(|value| value == 0)
    {
        return Err(failed("independent process start timestamp is unavailable"));
    }
    let working = PathBuf::from(
        values
            .get("WorkingDirectory")
            .ok_or_else(|| failed("independent process working directory is unavailable"))?,
    );
    if working != current.join(&spec.cwd)
        || inputs::scoped_bound(
            values
                .get("ExecStart")
                .ok_or_else(|| failed("independent process command is unavailable"))?
                .as_bytes(),
            &working,
            candidate.old,
        )
    {
        return Err(failed(
            "independent process working directory or command still depends on the moving origin",
        ));
    }
    let cgroup = systemd
        .control_group_path(&expected)
        .map_err(|_| failed("independent process cgroup is unavailable"))?
        .ok_or_else(|| failed("independent process cgroup is missing"))?;
    let membership = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map_err(|_| failed("independent process cgroup membership is unavailable"))?;
    if !cgroup.is_dir()
        || !membership
            .lines()
            .any(|line| line.strip_prefix("0::") == values.get("ControlGroup").map(String::as_str))
    {
        return Err(failed(
            "independent process does not belong to its native binding",
        ));
    }
    let layout = crate::deployment_files::DeploymentFiles::new(
        context.deployments.clone(),
        context.secrets.clone(),
    );
    let environment = layout
        .environment_path(candidate.deployment, &component.name, number)
        .map_err(|_| failed("independent process environment locator is invalid"))?;
    let environment_value = values
        .get("EnvironmentFiles")
        .ok_or_else(|| failed("independent process environment binding is unavailable"))?;
    if environment_value != &format!("{} (ignore_errors=no)", environment.display()) {
        return Err(failed(
            "independent process environment differs from its saved input binding",
        ));
    }
    if process_identity(pid, candidate.uid)? != ticks {
        return Err(failed(
            "independent process was replaced while inspecting its runtime",
        ));
    }
    Ok(digest(&serde_json::json!([values, ticks])))
}

fn container(
    candidate: &Candidate<'_>,
    spec: &ComponentSpec,
    component: &mut RelocationComponent,
) -> Result<(), DatabaseError> {
    if spec.kind != ComponentKind::Postgres
        || spec.shared_from.is_some()
        || component.generation != Some(0)
        || component.binding_kind.as_deref() != Some("container")
    {
        return Err(failed(
            "independent origin proof requires an owned persistent PostgreSQL binding",
        ));
    }
    let id = ExactContainerId::parse(
        component
            .binding_identity
            .clone()
            .ok_or_else(|| failed("independent database native identity is missing"))?,
    )
    .map_err(|_| failed("independent database native identity is invalid"))?;
    let info = crate::docker::DockerCli::system()
        .inspect(&id)
        .map_err(|_| failed("independent database native inventory is unavailable"))?;
    let creation = info
        .pointer("/Config/Labels/devcoordinator2.generation")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|number| candidate.current.is_some_and(|current| *number <= current))
        .ok_or_else(|| {
            failed(
                "independent database creation label is invalid or newer than its recorded runtime",
            )
        })?;
    // Persistent components use generation0 as their binding scope. The native
    // label truthfully keeps the generation which created that exact container.
    // Its old checkout receipt can have expired. The durable authority is the
    // exact recorded persistent container ID and owner/specification binding.
    // Pin the original label; never fabricate or change a generation row.
    native::verify_container_owner_labels(
        &info,
        &id,
        candidate.deployment,
        candidate.repository,
        candidate.worktree,
        &component.name,
        &creation.to_string(),
    )?;
    if value_bound(&info, candidate.old) {
        return Err(failed(
            "independent database still refers to the moving source origin",
        ));
    }
    if info
        .pointer("/State/Running")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
        || info
            .pointer("/State/Paused")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || info
            .pointer("/State/Restarting")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || info
            .pointer("/State/Pid")
            .and_then(serde_json::Value::as_u64)
            .is_none_or(|pid| pid == 0)
        || info
            .pointer("/Config/Image")
            .and_then(serde_json::Value::as_str)
            != spec.image.as_deref()
    {
        return Err(failed(
            "independent database state or immutable image binding differs",
        ));
    }
    let image = info
        .get("Image")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| failed("independent database image identity is unavailable"))?;
    if image.strip_prefix("sha256:").is_none_or(|value| {
        value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(failed("independent database image identity is invalid"));
    }
    let mut mounts = info
        .get("Mounts")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .ok_or_else(|| failed("independent database mount inventory is unavailable"))?;
    mounts.sort_by_key(serde_json::Value::to_string);
    if mounts.is_empty() {
        return Err(failed("independent database has no retained payload mount"));
    }
    let mut payloads = Vec::new();
    for mount in &mounts {
        if mount.get("Type").and_then(serde_json::Value::as_str) != Some("volume") {
            return Err(failed(
                "independent database has unsupported external payload ownership",
            ));
        }
        let source = mount
            .get("Source")
            .and_then(serde_json::Value::as_str)
            .map(Path::new)
            .ok_or_else(|| failed("independent database payload locator is unavailable"))?;
        if path_bound(source, candidate.old) {
            return Err(failed(
                "independent database payload is inside the moving source",
            ));
        }
        let physical = source
            .canonicalize()
            .map_err(|_| failed("independent database payload identity is unavailable"))?;
        let identity =
            super::super::directory_identity(&physical).map_err(DatabaseError::Domain)?;
        payloads.push((source, physical, identity));
    }
    let state = serde_json::json!({"running":info.pointer("/State/Running"),"paused":info.pointer("/State/Paused"),"restarting":info.pointer("/State/Restarting"),"pid":info.pointer("/State/Pid"),"started":info.pointer("/State/StartedAt"),"health":info.pointer("/State/Health/Status")});
    // Health probe histories and resource counters change during ordinary use.
    // Pin stable native configuration, endpoints and payload identity instead.
    component.runtime_fingerprint = digest(&serde_json::json!([
        id.as_str(),
        info.get("Created"),
        image,
        info.get("Config"),
        info.get("HostConfig"),
        info.get("NetworkSettings"),
        mounts,
        payloads,
        state
    ]));
    component.container_ids = vec![id.to_string()];
    Ok(())
}

pub(super) fn verify(
    connection: &Connection,
    candidate: Candidate<'_>,
    components: &mut [RelocationComponent],
) -> Result<Proof, DatabaseError> {
    if candidate.uid == 0
        || !crate::storage::fs::absent(candidate.source_path).map_err(DatabaseError::Domain)?
    {
        return Err(failed(
            "origin-only support requires the original missing declaration path to remain unchanged",
        ));
    }
    let (current, previous) = candidate
        .current
        .zip(candidate.previous)
        .filter(|(current, previous)| *current > 0 && *previous > 0 && current != previous)
        .ok_or_else(|| {
            failed("independent origin proof requires current and rollback generations")
        })?;
    let selected = [current, previous];
    for (number, id, path) in candidate
        .origins
        .iter()
        .filter(|(_, id, path)| id == candidate.moving_worktree || path_bound(path, candidate.old))
    {
        if id != candidate.moving_worktree || path != candidate.old || !selected.contains(number) {
            return Err(failed(
                "moving generation origin has ambiguous or unselected ownership",
            ));
        }
    }
    let repository_root: PathBuf = connection.query_row(
        "SELECT root_path FROM repositories WHERE repository_id=$1 AND archived_at IS NULL",
        [candidate.repository],
        |row| Ok(PathBuf::from(row.get::<_, String>(0)?)),
    )?;
    let gid = crate::systemd::primary_gid(candidate.uid)
        .map_err(|_| failed("independent generation execution account is unavailable"))?;
    let mut retained = Vec::new();
    let mut generation_proofs = Vec::new();
    for number in selected {
        let (_, path, commit, dirty, fingerprint, _) = candidate
            .generations
            .iter()
            .find(|(recorded, ..)| *recorded == number)
            .ok_or_else(|| {
                failed("independent current or rollback generation receipt is missing")
            })?;
        if *dirty || path_bound(path, candidate.old) {
            return Err(failed(
                "independent current or rollback checkout is dirty or affected by this source move",
            ));
        }
        let commit = commit
            .as_ref()
            .filter(|commit| {
                matches!(commit.len(), 40 | 64)
                    && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or_else(|| failed("independent retained commit identity is unavailable"))?;
        let origin = candidate
            .origins
            .iter()
            .find(|(recorded, ..)| *recorded == number)
            .ok_or_else(|| failed("independent generation has no recorded source origin"))?;
        let source: Option<String> = connection
            .query_row(
                "SELECT worktree_path FROM worktrees WHERE worktree_id=$1 AND repository_id=$2",
                (&origin.1, candidate.repository),
                |row| row.get(0),
            )
            .optional()?;
        if source.as_deref() != origin.2.to_str() {
            return Err(failed(
                "independent generation origin does not match its registered path identity",
            ));
        }
        let info =
            resolve_worktree(path, Some((candidate.uid, gid))).map_err(DatabaseError::Domain)?;
        if info.worktree_root != *path || info.repository_root != repository_root {
            return Err(failed(
                "independent retained checkout belongs to a different physical repository",
            ));
        }
        let native = super::super::native_identity(&info).map_err(DatabaseError::Domain)?;
        if native.git_relative.is_empty() {
            return Err(failed(
                "independent retained generation has no private Git administration",
            ));
        }
        let relative: Vec<_> = Path::new(&native.git_relative).components().collect();
        if relative.len() != 2
            || relative[0] != std::path::Component::Normal(std::ffi::OsStr::new("worktrees"))
            || !matches!(relative[1], std::path::Component::Normal(_))
        {
            return Err(failed("independent retained Git scope is invalid"));
        }
        let administration = repository_root.join(".git").join(&native.git_relative);
        let marker = path.join(".git");
        let marker_input = inputs::read_evidence(&marker)?
            .ok_or_else(|| failed("independent retained Git marker is missing"))?;
        let backlink = inputs::read(&administration.join("gitdir"))?
            .ok_or_else(|| failed("independent retained Git backlink is missing"))?;
        if marker_input.identity.3 != candidate.uid || backlink.len() > 4096 {
            return Err(failed(
                "independent retained Git marker identity is invalid",
            ));
        }
        let backlink = PathBuf::from(OsString::from_vec(
            backlink.strip_suffix(b"\n").unwrap_or(&backlink).to_vec(),
        ));
        if administration.join(backlink).canonicalize().ok().as_deref() != Some(&marker) {
            return Err(failed(
                "independent retained Git administration does not point back to its checkout",
            ));
        }
        let root_metadata = std::fs::metadata(path)
            .map_err(|_| failed("independent generation metadata is unavailable"))?;
        let admin_metadata = std::fs::metadata(&administration)
            .map_err(|_| failed("independent generation Git metadata is unavailable"))?;
        if root_metadata.uid() != candidate.uid || admin_metadata.uid() != candidate.uid {
            return Err(failed(
                "independent retained generation owner differs from its recorded execution account",
            ));
        }
        let head = inputs::read(&administration.join("HEAD"))?
            .ok_or_else(|| failed("independent retained HEAD is unavailable"))?;
        if head != format!("{commit}\n").as_bytes() {
            return Err(failed(
                "independent retained HEAD differs from its exact detached commit",
            ));
        }
        let observed = run_git_arguments(
            path,
            Some((candidate.uid, gid)),
            &[
                "--no-optional-locks",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                "HEAD^{commit}",
            ],
            GIT_TIMEOUT,
        )
        .map_err(|_| failed("independent retained Git commit cannot be verified"))?;
        if !observed.status.success() || String::from_utf8_lossy(&observed.stdout).trim() != commit
        {
            return Err(failed("independent retained native Git commit differs"));
        }
        if number == current && fingerprint != candidate.spec_fingerprint {
            return Err(failed(
                "independent current generation does not match its saved specification receipt",
            ));
        }
        let mut input_identities = Vec::new();
        for relative in inputs::files(candidate.specification)? {
            let logical = path.join(relative);
            let evidence = inputs::read_evidence(&logical)?
                .ok_or_else(|| failed("independent retained input identity is missing"))?;
            input_identities.push(serde_json::json!([
                logical,
                evidence.identity,
                digest(&serde_json::json!(evidence.bytes))
            ]));
        }
        generation_proofs.push(serde_json::json!([
            number,
            path,
            native,
            [
                root_metadata.mode(),
                root_metadata.uid(),
                root_metadata.gid()
            ],
            [
                admin_metadata.mode(),
                admin_metadata.uid(),
                admin_metadata.gid()
            ],
            input_identities,
            (
                marker_input.identity,
                digest(&serde_json::json!(marker_input.bytes))
            ),
            super::super::fingerprint_v3::private_administration(&administration, candidate.uid)
                .map_err(DatabaseError::Domain)?
        ]));
        retained.push((number, path.clone()));
    }
    let current_path = &retained[0].1;
    if retained[0].1 == retained[1].1 {
        return Err(failed(
            "independent current and rollback checkout identities are ambiguous",
        ));
    }
    let input = inputs::verify(
        current_path,
        &retained,
        candidate.specification,
        candidate.name,
        "checkout",
        candidate.old,
        None,
        false,
        Some(current),
        true,
    )?;
    let declared = crate::repository_config::decode_saved_components(
        candidate
            .specification
            .get("components")
            .ok_or_else(|| failed("independent saved component inventory is missing"))?,
    )
    .map_err(|_| failed("independent saved component inventory is invalid"))?;
    if declared.len() != components.len()
        || !declared
            .iter()
            .any(|component| component.kind == ComponentKind::Process)
    {
        return Err(failed(
            "independent saved and native component inventories differ",
        ));
    }
    for component in components.iter_mut() {
        let spec = declared
            .iter()
            .find(|spec| spec.name == component.name && spec.kind.as_str() == component.kind)
            .ok_or_else(|| {
                failed("independent component identity differs from its saved recipe")
            })?;
        if !crate::deployment_state::DeploymentStore::is_owned(spec)
            || !matches!(spec.kind, ComponentKind::Process | ComponentKind::Postgres)
            || component.state != "running"
            || component.desired_state != "running"
            || component.spec_fingerprint
                != crate::deployment_state::DeploymentStore::component_fingerprint(spec)
        {
            return Err(failed(
                "independent component owner, desired state or saved fingerprint differs",
            ));
        }
        if spec.kind == ComponentKind::Process {
            component.runtime_fingerprint =
                process(&candidate, spec, component, current_path, current)?;
        } else {
            container(&candidate, spec, component)?;
        }
    }
    let processes: Vec<_> = components
        .iter()
        .filter(|component| component.kind == "process")
        .cloned()
        .collect();
    let saved_inputs = draft::applied_inputs(
        candidate.context,
        candidate.deployment,
        Some(current),
        Some(previous),
        candidate.spec_fingerprint,
        candidate.generations,
        &retained,
        &processes,
        candidate.old,
    )?;
    let document: String = connection.query_row(
        "SELECT to_jsonb(d)::text FROM deployments d WHERE deployment_id=$1",
        [candidate.deployment],
        |row| row.get(0),
    )?;
    let components_json:String=connection.query_row("SELECT coalesce(jsonb_agg(to_jsonb(c) ORDER BY name),'[]'::jsonb)::text FROM components c WHERE deployment_id=$1",[candidate.deployment],|row|row.get(0))?;
    let metadata = super::super::compose_rebind::metadata(connection, candidate.deployment)?;
    Ok(Proof {
        record: digest(&serde_json::json!([
            serde_json::from_str::<serde_json::Value>(&document)
                .map_err(|_| failed("independent deployment receipt is invalid"))?,
            components_json,
            candidate.source_path,
            candidate.generations,
            candidate.origins,
            metadata
        ])),
        inputs: digest(&serde_json::json!([
            input.fingerprint,
            saved_inputs,
            generation_proofs
        ])),
    })
}
