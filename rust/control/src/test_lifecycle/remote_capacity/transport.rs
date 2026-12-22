//! A transport is a dedicated installed executable. Reviewed callers may
//! transfer the declared opaque inputs, never interpret them as commands.
use super::*;
use crate::{execution::transport::Target, test_command::transport_pin};
use devcoordinator2_api::results::{RemoteRole, TransportBinding};
use devcoordinator2_executor_protocol::CheckPlan;
use devcoordinator2_worker::Demand;

pub(super) const DECLARATION: &str = "DC2_TRANSPORT";

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verified_return: bool,
    destination: String,
    role: RemoteRole,
    dependencies: Vec<PathBuf>,
    local_millicores: u32,
    local_memory_mb: u32,
    demand: Demand,
}

pub(super) struct Candidate {
    pub binding: TestCapacityBinding,
    pub destination: Option<(Target, Demand)>,
}

pub(super) fn allowed(info: &TransportBinding) -> bool {
    (1..=1000).contains(&info.local_millicores)
        && info.local_memory_mb > 0
        && info.dependencies <= 32
        && info.exclusive_resources <= 32
        && (!info.verified_return || info.quiet || info.exclusive_resources > 0)
}

fn digest(value: &impl serde::Serialize) -> Option<String> {
    Some(lower_hex(&Sha256::digest(serde_json::to_vec(value).ok()?)))
}

pub(super) fn candidate(
    database: &Database,
    registration: &RegisteredRepository,
    (uid, gid): (u32, u32),
    plan: &ExecutionPlan,
    check: &CheckPlan,
    environment: &BTreeMap<String, String>,
    directory: &std::fs::Metadata,
) -> Option<Candidate> {
    let declaration: Declaration = serde_json::from_str(check.env.get(DECLARATION)?).ok()?;
    // No implicit interpreter, repository command, dynamic arguments, environment
    // file or loader overrides. Arbitrary programs still use the full v1 binding.
    let [program] = check.command.as_ref()?.as_slice() else {
        return None;
    };
    if check.env.len() != 1
        || environment.iter().any(|(name, value)| {
            name != "DEVCOORDINATOR_CAPACITY_SOCKET" && (name != "PATH" || value != CHECK_PATH)
        })
        || check.expect_failure
        || check.qualification_of.is_some()
        || declaration.demand.cores == 0
        || declaration.demand.memory_mb == 0
        || declaration
            .demand
            .exclusive
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 128 || s.chars().any(char::is_control))
    {
        return None;
    }
    let info = TransportBinding {
        verified_return: declaration.verified_return,
        role: declaration.role,
        local_millicores: declaration.local_millicores,
        local_memory_mb: declaration.local_memory_mb,
        inputs: check.consumes.len().try_into().ok()?,
        dependencies: declaration.dependencies.len().try_into().ok()?,
        quiet: declaration.demand.quiet,
        exclusive_resources: declaration.demand.exclusive.len().try_into().ok()?,
    };
    if !allowed(&info) {
        return None;
    }
    let target = Target::resolve(
        database,
        &declaration.destination,
        uid,
        declaration.verified_return,
    )?;
    let mut pins = BTreeMap::new();
    for (index, path) in std::iter::once(Path::new(program))
        .chain(declaration.dependencies.iter().map(PathBuf::as_path))
        .enumerate()
    {
        if path.starts_with(&plan.worktree_root) || pins.contains_key(path) {
            return None;
        }
        pins.insert(path, transport_pin(path, uid, gid, index == 0)?);
    }
    let source_digest = digest(&pins)?;
    let config_digest = digest(&(
        program,
        &declaration,
        target.digest(),
        CHECK_PATH,
        (&check.cwd, check.tier, check.phase, check.timeout_seconds),
        (
            &check.consumes,
            &check.produces,
            &check.retained_artifacts,
            &check.resources,
        ),
    ))?;
    let binding_digest = digest(&(
        "remote-test-transport-v1",
        uid,
        gid,
        (&registration.repository_id, &registration.worktree_id),
        (
            &registration.worktree_path,
            directory.dev(),
            directory.ino(),
        ),
        (
            &plan.test,
            &check.name,
            &check.source_name,
            plan.requested_tier,
        ),
        &source_digest,
        &config_digest,
    ))?;
    Some(Candidate {
        binding: TestCapacityBinding {
            uid,
            gid,
            repository_id: registration.repository_id.clone(),
            worktree_id: registration.worktree_id.clone(),
            test: plan.test.clone(),
            check: check.name.clone(),
            requested_tier: api_tier(plan.requested_tier),
            source_digest,
            config_digest,
            binding_digest,
            transport: Some(info),
        },
        destination: Some((target, declaration.demand)),
    })
}
