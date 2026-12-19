//! Owner-side verification for a private project that cannot be
//! transferred. Only the installed local CLI opens the project or runs the
//! compatible product. The daemon receives bounded, path-free observations.
use devcoordinator2_api::{
    ErrorCode, ProtocolError,
    delivery::{Deliver, Kind},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[cfg(target_os = "linux")]
mod observe;
#[cfg(target_os = "linux")]
mod private;
pub(crate) mod transport;

pub(crate) const ACCESS: &str = "local-project://in-place";
pub(crate) const PROJECT: &str = "project.json";
pub(crate) const COMPLETION: &str = "completion.json";
pub(crate) const VERIFICATION: &str = "delivery.json";
const LIMITS: [&str; 4] = [
    "owner-only",
    "in-place",
    "no-transfer",
    "requires-local-client",
];

fn refuse() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ParamsInvalid,
        "A private project requires the owner's local-project verifier, the original private directory and a current governed release check",
    )
}

// Only fixed descriptions from this module may reach ordinary results.
fn reason(message: &'static str) -> ProtocolError {
    ProtocolError::new(ErrorCode::ParamsInvalid, message)
}

#[cfg(target_os = "linux")]
fn phase_error(phase: &'static str, error: ProtocolError) -> ProtocolError {
    let message = if error.message == refuse().message {
        "Check the project directory, client permissions and file identities."
    } else {
        &error.message
    };
    ProtocolError::new(
        ErrorCode::ParamsInvalid,
        format!("Private project {phase} failed. {message}"),
    )
}

fn uid() -> Result<u32, ProtocolError> {
    let owner = rustix::process::getuid();
    if owner.is_root()
        || owner != rustix::process::geteuid()
        || rustix::process::getgid() != rustix::process::getegid()
    {
        return Err(refuse());
    }
    Ok(owner.as_raw())
}

pub(crate) fn valid_target(target: &str) -> bool {
    (1..=64).contains(&target.len())
        && target.as_bytes()[0].is_ascii_lowercase()
        && target
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn validate(params: &Deliver) -> Result<(), ProtocolError> {
    if params.kind != Kind::LocalProject
        || !valid_target(&params.target)
        || params.completion_file != COMPLETION
        || params.verification_file.as_deref() != Some(VERIFICATION)
        || !Path::new(&params.path).is_absolute()
    {
        return Err(refuse());
    }
    Ok(())
}

fn random_digest() -> Result<String, ProtocolError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| refuse())?;
    Ok(crate::storage::hex(&bytes))
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    crate::storage::hex(&Sha256::digest(bytes))
}

fn canonical_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn response(version: u8, phase: &str, challenge: &str, generation: &str) -> String {
    digest(format!(
        "devcoordinator2-open-v{version}\0{phase}\0{challenge}{generation}"
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    phase: String,
    challenge: String,
    generation_sha256: String,
    response_sha256: String,
    at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Generation {
    files: u32,
    bytes: u64,
    generation_sha256: String,
    identity_sha256: String,
    client_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_source_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    working_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    children_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    version: u8,
    release_id: String,
    target: String,
    run_id: String,
    check: String,
    source_sha256: String,
    config_sha256: String,
    completion_sha256: String,
    limitations: [String; 4],
    generation: Generation,
    steps: [Step; 3],
}

impl Observation {
    /// Only the owner CLI can reproduce the unpublished physical inventory.
    /// Bind it to the whole transcript, so an edited step cannot be accepted
    /// just by recalculating the public verification and retained-tree hashes.
    #[cfg(target_os = "linux")]
    fn bind_inventory(&mut self) -> Result<(), ProtocolError> {
        self.generation.identity_sha256 = digest(
            serde_json::to_vec(&("dc2-project-inventory-v1", &*self)).map_err(|_| refuse())?,
        );
        Ok(())
    }

    pub(crate) fn verify(
        &self,
        params: &Deliver,
        config: &str,
        completion: &str,
        interval: std::ops::RangeInclusive<u64>,
        live: &Witness,
    ) -> Result<(), ProtocolError> {
        let g = &self.generation;
        if !matches!(self.version, 1..=3)
            || [
                &g.saved_source_sha256,
                &g.working_sha256,
                &g.children_sha256,
            ]
            .iter()
            .any(|field| match field {
                Some(value) => self.version != 3 || !canonical_digest(value),
                None => self.version == 3,
            })
            || self.release_id != params.release_id
            || self.target != params.target
            || self.run_id != params.run_id
            || self.check != params.check
            || self.source_sha256 != params.source_sha256
            || self.config_sha256 != config
            || self.completion_sha256 != completion
            || self.limitations != LIMITS
            || !(1..=MAX_FILES).contains(&g.files)
            || !(1..=MAX_BYTES).contains(&g.bytes)
            || ![&g.client_sha256, &g.identity_sha256, &g.generation_sha256]
                .into_iter()
                .all(|v| canonical_digest(v))
            || self.steps[2].at_ms != *interval.end()
            || self.steps.windows(2).any(|s| s[0].at_ms >= s[1].at_ms)
            || live.answer != challenge_response(&live.challenge, params, config, g)?
        {
            return Err(refuse());
        }
        let mut distinct = std::collections::BTreeSet::new();
        for (step, phase) in self.steps.iter().zip(["save", "open", "cold_open"]) {
            if step.phase != phase
                || !interval.contains(&step.at_ms)
                || !canonical_digest(&step.challenge)
                || !distinct.insert(&step.challenge)
                || step.generation_sha256 != g.generation_sha256
                || step.response_sha256
                    != response(self.version, phase, &step.challenge, &g.generation_sha256)
            {
                return Err(refuse());
            }
        }
        Ok(())
    }
}

const MAX_FILES: u32 = 262_144;
const MAX_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_SECONDS: u64 = 900;

/// Read only the owner's local profile and inputs. Never authorize a save or a delivery.
pub fn preflight(target: &str) -> Result<devcoordinator2_api::ResponseEnvelope, ProtocolError> {
    #[cfg(target_os = "linux")]
    {
        let root = std::env::current_dir().map_err(|_| refuse())?;
        let project = private::PrivateProject::open(target, &root)?;
        let (_, cost) = project
            .measure_with_cost()
            .map_err(|e| phase_error("preflight", e))?;
        devcoordinator2_api::ResponseEnvelope::success(
            "",
            serde_json::json!({
                "qualified": false,
                "version": project.version,
                "limits": project.limits,
                "files": cost.files,
                "bytes": cost.bytes,
                "pack_bytes": cost.pack_bytes,
                "children": project.children.len()
            }),
        )
        .map_err(|_| refuse())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = target;
        Err(reason(
            "Private project verification requires the owner's Linux host.",
        ))
    }
}

pub(crate) fn direct_check<'a>(
    plan: &'a devcoordinator2_executor_protocol::ExecutionPlan,
    root: &Path,
    run_id: &str,
    check: &str,
    target: &str,
) -> Result<&'a devcoordinator2_executor_protocol::CheckPlan, ProtocolError> {
    use devcoordinator2_executor_protocol::{CheckRole, CompletionMode, ProofKind, ValidationTier};
    let direct = plan
        .checks
        .iter()
        .find(|c| c.name == check)
        .ok_or_else(refuse)?;
    let (current, log) = crate::test_state::TestRunStore::run_paths(root, run_id);
    if plan.run_id != run_id
        || Path::new(&plan.worktree_root) != root
        || Path::new(&plan.current_dir) != current
        || Path::new(&plan.log_dir) != log
        || plan.proof != ProofKind::Complete
        || !plan.readiness_eligible
        || plan.requested_tier != ValidationTier::Release
        || !plan.selection.is_empty()
        || !plan.case_selection.is_empty()
        || plan.origin_run_id.is_some()
        || !plan.reused.is_empty()
        || !plan.reused_qualifications.is_empty()
        || direct.tier != ValidationTier::Release
        || direct.role != CheckRole::Work
        || direct.cacheable
        || direct.expect_failure
        || direct.expected_exit_code.is_some()
        || direct.expected_failure.is_some()
        || direct.qualification_of.is_some()
        || direct.completion != CompletionMode::Process
        || direct.cwd != "."
        || devcoordinator2_executor_core::direct_local_project_target(direct) != Some(target)
    {
        return Err(refuse());
    }
    Ok(direct)
}

pub(crate) fn covers(
    manifest: &devcoordinator2_api::completion::Manifest,
    run: &str,
    check: &str,
    plan: &devcoordinator2_executor_protocol::ExecutionPlan,
) -> bool {
    use devcoordinator2_api::completion::{Claim, Scope, State};
    let exact = format!("run/{run}/{check}");
    let prefix = format!("run/{run}/");
    manifest.schema_version == 1
        && manifest.claim == Claim::Complete
        && manifest.source_sha256 == plan.source_digest
        && manifest
            .config_sha256
            .as_ref()
            .is_none_or(|d| d == &plan.config_digest)
        && manifest.capabilities.iter().all(|capability| {
            capability
                .evidence_refs
                .iter()
                .chain(&capability.rendered_evidence_refs)
                .all(|reference| {
                    !reference.starts_with("run/")
                        || reference
                            .strip_prefix(&prefix)
                            .is_some_and(|name| plan.checks.iter().any(|c| c.name == name))
                })
        })
        && manifest.capabilities.iter().any(|c| {
            c.scope == Scope::Product
                && c.state == State::RealE2e
                && c.evidence_refs.contains(&exact)
        })
}

/// Bound to one authenticated Unix connection. Not deserializable or supplied
/// by an operation parameter. No verifier state survives that request.
#[doc(hidden)]
#[derive(Clone)]
pub struct Witness {
    challenge: String,
    answer: String,
}

fn challenge_response(
    challenge: &str,
    params: &Deliver,
    config: &str,
    generation: &Generation,
) -> Result<String, ProtocolError> {
    Ok(digest(
        serde_json::to_vec(&(
            "dc2-project-challenge-v1",
            challenge,
            params,
            config,
            generation,
        ))
        .map_err(|_| refuse())?,
    ))
}

pub async fn observe(target: String, output: String) -> Result<(), ProtocolError> {
    #[cfg(target_os = "linux")]
    return observe::run(target, output).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target, output);
        Err(refuse())
    }
}

pub use transport::deliver;
