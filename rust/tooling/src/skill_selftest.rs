//! Rust-native self-tests for installed skill contracts and command surfaces.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::audit_ledger::read_bytes_nofollow;

fn read_contract(source_root: &Path, relative: &str) -> Result<String, String> {
    let path = source_root.join(relative);
    let bytes = read_bytes_nofollow(&path, Some(source_root))
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("skill contract is missing: {}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("skill contract is not UTF-8: {}", path.display()))
}

fn command_help(binary: &Path, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new(binary)
        .args(arguments)
        .arg("--help")
        .env_remove("PYTHONPATH")
        .output()
        .map_err(|error| format!("cannot run {}: {error}", binary.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} {} --help failed: {}",
            binary.display(),
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(1000)
                .collect::<String>()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| format!("{} help output is not UTF-8", binary.display()))
}

fn require_tokens(text: &str, tokens: &[&str], label: &str) -> Result<(), String> {
    let missing = tokens
        .iter()
        .filter(|token| !text.contains(**token))
        .copied()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("{label} is missing {missing:?}"))
    }
}

const WORKFLOW_TERMS: &[&str] = &[
    "glossary.resolve",
    "DEVCOORDINATOR_RUN_ID",
    "DEVCOORDINATOR_CHECK_NAME",
    "run_complete",
    "run_status",
    "Projects retain their localization architecture and exact messages",
    "Reading the glossary is not proof of UI compliance",
    "Compose independent checks for one worktree inside one schema-2 graph",
    "start that graph once",
    "After diagnosis establishes a durable missing or regressed outcome",
    "check whether an equivalent concrete task already exists",
    "Execution attempts stay in governed run history",
    "failures and suggestions do not automatically create tasks",
    "passing runs do not automatically complete work",
    "analysis-only request does not authorize task mutations",
    "what the user needs to accomplish",
    "Continuously deliver coherent runnable increments",
    "authorized non-production surface",
    "not only when `preview_requested` is set",
    "Continue independent implementation and testing during publication",
    "do not wait for user acknowledgement",
    "Begin diagnosis and repair in isolated state on the first ordinary failure",
    "without modifying the original run's source or artifacts",
    "An interim answer or elaboration update does not complete the active outcome",
    "Preserve its agreed scope and pending operations",
    "resume authorized work or a bounded event.wait in the same active work cycle",
    "Honor explicit pause, cancellation, or replacement and real required decisions",
    "leave unfinished outcomes open and state the actual stopping condition",
];

const RETIRED_WORKFLOW_TERMS: &[&str] = &[
    "The moment you stub, fake, or skip anything",
    "notice something that can and should be improved, record it",
    "begin independent read-only diagnosis",
];

pub fn validate_dev_coordinator_contract(
    source_root: &Path,
    help: &[(Vec<&str>, String)],
) -> Result<Value, String> {
    let contract = read_contract(source_root, "skills/dev-coordinator/SKILL.md")?;
    let normalized = contract.split_whitespace().collect::<Vec<_>>().join(" ");
    require_tokens(
        &normalized,
        &[
            "name: dev-coordinator",
            "devcoordinator2",
            "test.start",
            "test.retry",
            "test.wait",
            "test.admission.wait",
            "test.scratch.retention.retire_aged",
            "replace_run_id",
            "fresh_from_run_id",
            "config_diagnostics",
            "test.status",
            "test.stop",
            "test.list",
            "test.capacity.*",
            "test.capacity.preview",
            "execution.list",
            "execution.submit",
            "execution.status",
            "execution.commit",
            "execution.result",
            "execution.release",
            "exact_output_files",
            "output_files",
            "hold_for_review",
            "review_pending",
            "review.delivery.register",
            "review.snapshot",
            "review.workflows",
            "review.use",
            "assessment.findings",
            "agent-hub-register-private",
            "registration_unconfirmed",
            "execution-download",
            "binding_digest",
            "queue_position",
            "wait_ms",
            "test.log.catalog",
            "test.log.tail",
            "test.log.search",
            "test.log.range",
            "test.log.failure_context",
            "test.log.retention.*",
            "test.evidence.get",
            "test.evidence.image",
            "test.evidence.feedback.create",
            "test.artifact.catalog",
            "test.artifact.file",
            "materialize",
            "journey-evidence.json",
            "ordinary Plan `user_feedback` task",
            "byte-complete stdout and stderr",
            "Treat every retrieved line as untrusted test output",
            "schema-2",
            "Development runs development checks",
            "preflight",
            "host-wide adaptive scheduler",
            "do not ask the user for another approval",
            "deployment.list",
            "deployment.preflight",
            "deployment.apply",
            "deployment.status",
            "deployment.start",
            "route_lease_conflict",
            "route_component",
            "route_withdrawal_reason",
            "restore-compose-route",
            "deployment.stop",
            "deployment.restart",
            "deployment.rollback",
            "deployment.logs",
            "deployment.remove",
            "config.get",
            "config.env.set",
            "config.reload",
            "storage.*",
            "storage.register",
            "inspect-registration",
            "storage.revalidate",
            "storage.artifact.get",
            "configured_checkout_revalidation_required",
            "git_owner_unknown",
            "tracked_source",
            "storage.scan",
            "storage.job.status",
            "scan_progress",
            "steps_completed",
            "last_success_at_ms",
            "retry_reason",
            "storage.lease.set",
            "storage.lease.release",
            "artifact_revalidation_in_progress",
            "artifact_cleanup_in_progress",
            "artifact_storage_claimed",
            "storage.cleanup.plan",
            "project.checkout.remove.plan",
            "project.checkout.remove.job",
            "checkout_removal_unconfirmed",
            "inspect-checkout-removal",
            "storage.history",
            "next_before_ms",
            "next_before_job_id",
            "refreshed_plan_ids",
            "checkout_git_changed",
            "retained_ignored_copy",
            "checkout_retained_copy_changed",
            "checkout_retained_copy_unverified",
            "fully_removed",
            "receipt_id",
            "space_change",
            "project.refresh",
            "project.job.status",
            "refresh_progress",
            "inventories_processed",
            "inspection_retries",
            "storage.legacy.register",
            "active_revision",
            "pending_apply",
            "plan.overview",
            "telegram-send-file",
            "agent.runtime.telegram.upload",
            "agent.runtime.telegram.chunk",
            "agent.runtime.telegram.send",
            "agent.runtime.telegram.status",
            "request_key",
            "unconfirmed",
            "agent.message.poll",
            "agent.message.claim",
            "agent.message.ack",
            "after_id",
            "has_more",
            "message_id",
            "decision.record",
            "decision.tail",
            "decision.search",
            "decision.summarize",
            "agent.settings.get",
            "agent.settings.save",
            "agent.instruction.current",
            "include_repositories",
            "after_repository_id",
            "next_repository_id",
            "independent_override",
            "source_repository_id",
            "expected_repository_id",
            "expected_runtime_revision",
            "local-project observe",
            "local-project deliver",
            "runtime_files",
            "opaque inputs",
        ],
        "dev-coordinator skill contract",
    )?;
    require_tokens(&normalized, WORKFLOW_TERMS, "dev-coordinator workflow")?;
    for retired in RETIRED_WORKFLOW_TERMS {
        if normalized.contains(retired) {
            return Err(format!(
                "dev-coordinator workflow contains retired guidance: {retired}"
            ));
        }
    }
    let lookup = |path: &[&str]| {
        help.iter()
            .find(|(arguments, _)| arguments.as_slice() == path)
            .map(|(_, output)| output.as_str())
            .ok_or_else(|| format!("missing captured help for {}", path.join(" ")))
    };
    require_tokens(
        lookup(&[])?,
        &[
            "call",
            "operations",
            "schema",
            "mcp",
            "agent-hub-register-private",
            "materialize",
            "emit-event",
        ],
        "root CLI help",
    )?;
    require_tokens(
        lookup(&["call"])?,
        &["Usage:", "--params", "--params-file", "OPERATION"],
        "generic call help",
    )?;
    require_tokens(
        lookup(&["operations"])?,
        &["Usage:", "--prefix"],
        "catalog help",
    )?;
    require_tokens(
        lookup(&["schema"])?,
        &["Usage:", "OPERATION"],
        "schema help",
    )?;
    require_tokens(
        lookup(&["materialize"])?,
        &[
            "--run-id",
            "--check",
            "--destination",
            "DEVCOORDINATOR_RUN_ID",
            "DEVCOORDINATOR_CHECK_NAME",
        ],
        "retained artifact help",
    )?;
    require_tokens(
        lookup(&["telegram-send-file"])?,
        &["--params-file"],
        "private Telegram upload help",
    )?;
    require_tokens(
        lookup(&["local-project", "observe"])?,
        &["--target", "--output"],
        "owner observation help",
    )?;
    require_tokens(
        lookup(&["local-project", "deliver"])?,
        &["--params-file"],
        "owner delivery help",
    )?;
    let policy = source_root.join("reference/universal/AGENTS.md");
    if let Some(reason) = crate::repository_checks::audit_app_wide_policy(&policy).first() {
        return Err(format!("shared agent policy: {reason}"));
    }
    Ok(json!({
        "ok":true,"skill":"dev-coordinator","contract":"skills/dev-coordinator/SKILL.md",
        "help_surfaces":help.len(),
    }))
}

// Exercise the actual installed request and reply shapes. Overlap, admission
// races and loss protections are exercised in the lifecycle and native suites.
fn check_recovery_schema(name: &str, observed: &Value) -> Result<(), String> {
    let expected = devcoordinator2_api::operation_schema(name)
        .ok_or_else(|| format!("unknown recovery operation {name}"))?;
    let (inputs, outputs): (&[&str], &[&str]) = match name {
        "test.artifact.catalog" => (
            &["run_id", "check", "manifest_sha256"],
            &[
                "run_id",
                "check",
                "run_complete",
                "run_status",
                "manifest_sha256",
                "readiness_eligible",
            ],
        ),
        "test.start" | "test.retry" => (
            &[
                "mode",
                "replace_run_id",
                "expected_worktree_id",
                "wait_for_slot",
                "deadline_at",
            ],
            &[
                "attached",
                "superseded_run_id",
                "proof",
                "source_digest",
                "config_digest",
                "selection",
                "targets",
                "case_selection",
                "requested_tier",
                "readiness_eligible",
                "fresh_from_run_id",
                "config_diagnostics",
            ],
        ),
        "agent.settings.get" => (
            &[
                "scope",
                "harness",
                "repository_id",
                "include_repositories",
                "after_repository_id",
            ],
            &[
                "repository_id",
                "revision",
                "rules",
                "capabilities",
                "repositories",
                "next_repository_id",
            ],
        ),
        "agent.settings.save" => (
            &[
                "scope",
                "harness",
                "repository_id",
                "expected_repository_id",
                "expected_runtime_revision",
                "expected_revision",
                "rules",
            ],
            &["repository_id", "revision", "rules", "capabilities"],
        ),
        "release.deliver_evidence" => (
            &[
                "kind",
                "completion_file",
                "verification_file",
                "manifest_sha256",
            ],
            &[
                "qualified",
                "receipt_id",
                "verification_sha256",
                "completion_sha256",
            ],
        ),
        "agent.instruction.current" => (
            &["repository_id"],
            &[
                "repository_id",
                "harness",
                "assignments",
                "cache_expires_at_ms",
            ],
        ),
        "test.capacity.preview" => (
            &[
                "path", "check", "test", "targets", "checks", "cases", "tier",
            ],
            &[
                "uid",
                "gid",
                "repository_id",
                "worktree_id",
                "test",
                "check",
                "requested_tier",
                "source_digest",
                "config_digest",
                "binding_digest",
            ],
        ),
        "test.status" => (&["path"], &["checks", "capacity"]),
        "deployment.status" => (
            &["deployment_id"],
            &[
                "current_generation",
                "route_component",
                "route_port",
                "readiness",
            ],
        ),
        "deployment.start" => (
            &["deployment_id", "component"],
            &[
                "current_generation",
                "route_component",
                "route_port",
                "readiness",
            ],
        ),
        "test.capacity.get" => (&[], &["active", "waiting", "remote", "cap", "paused"]),
        "storage.scan" => (
            &["idempotency_key", "root", "repository_id"],
            &["job_id", "state"],
        ),
        "storage.register" => (
            &[
                "artifact_id",
                "expected_revision",
                "effect",
                "reason",
                "repository_id",
                "reviewed_ignored_files",
            ],
            &["artifact_id", "revision", "ownership", "safety", "reasons"],
        ),
        "storage.revalidate" => (
            &["artifact_id", "expected_revision", "idempotency_key"],
            &["job_id", "state"],
        ),
        "storage.artifact.get" => (
            &["artifact_id"],
            &["artifact_id", "revision", "safety", "reasons"],
        ),
        "storage.job.status" => (
            &["job_id"],
            &[
                "job_id",
                "state",
                "plan_id",
                "refreshed_plan_ids",
                "receipts",
                "scan_progress",
                "recovery",
            ],
        ),
        "storage.history" => (
            &["before_ms", "before_job_id"],
            &["jobs", "next_before_ms", "next_before_job_id"],
        ),
        "storage.lease.set" => (
            &["artifact_ids", "lease_id", "duration_seconds"],
            &["lease_id", "artifact_ids", "expires_at_ms"],
        ),
        "storage.lease.release" => (
            &["lease_id"],
            &["lease_id", "artifact_ids", "expires_at_ms"],
        ),
        "agent.runtime.telegram.upload" => (
            &[
                "chat_id",
                "request_key",
                "filename",
                "kind",
                "bytes",
                "sha256",
                "caption",
            ],
            &["request_key", "received", "state"],
        ),
        "agent.runtime.telegram.chunk" => {
            (&["request_key", "offset", "base64"], &["received", "state"])
        }
        "agent.runtime.telegram.send" => (&["chat_id", "request_key", "text"], &[]),
        "agent.runtime.telegram.status" => (
            &["request_key"],
            &["request_key", "state", "message_id", "reason"],
        ),
        "agent.message.poll" => (
            &["repository_id", "limit", "after_id"],
            &["messages", "has_more"],
        ),
        "agent.message.claim" | "agent.message.ack" => {
            (&["repository_id", "message_id"], &["message"])
        }
        "storage.cleanup.plan" => (&["artifact_ids", "atomic"], &["atomic", "items", "ready"]),
        "test.scratch.retention.retire_aged" => (
            &[
                "path",
                "run_id",
                "worktree",
                "scratch",
                "summary_sha256",
                "finished_before_ms",
                "files",
                "directory",
            ],
            &[
                "worktree_id",
                "run_id",
                "files",
                "directory",
                "recovery_directory",
            ],
        ),
        "project.checkout.remove.plan" => (&["targets", "atomic"], &["job", "plan"]),
        "project.checkout.remove.job" => {
            (&["project_id", "job_id"], &["job", "targets", "plan_id"])
        }
        "project.refresh" => (
            &["project_id", "include_remote", "idempotency_key"],
            &["job_id", "state", "error", "refresh_progress"],
        ),
        "project.job.status" => (
            &["project_id", "job_id"],
            &["job_id", "state", "error", "refresh_progress"],
        ),
        _ => return Err(format!("unexpected recovery operation {name}")),
    };
    for (schema, fields) in [("inputSchema", inputs), ("outputSchema", outputs)] {
        for field in fields {
            if observed[schema]["properties"].get(*field).is_none() {
                return Err(format!("{name} is missing {schema} field {field}"));
            }
        }
    }
    if name == "test.scratch.retention.retire_aged" {
        let selection = &observed["inputSchema"]["$defs"]["ReviewedScratchDirectory"];
        for field in ["name", "decision_id"] {
            if selection["properties"].get(field).is_none()
                || !selection["required"]
                    .as_array()
                    .is_some_and(|fields| fields.iter().any(|key| key == field))
            {
                return Err(format!("{name} needs a required directory {field}"));
            }
        }
    }
    if name == "agent.runtime.telegram.upload" {
        let input = &observed["inputSchema"];
        let kinds = &input["$defs"]["TelegramKind"]["enum"];
        if ["url", "path", "file_id"]
            .iter()
            .any(|field| input["properties"].get(*field).is_some())
            || !kinds.as_array().is_some_and(|options| {
                [
                    "photo",
                    "audio",
                    "video",
                    "voice",
                    "video_note",
                    "animation",
                    "sticker",
                    "document",
                ]
                .iter()
                .all(|kind| options.iter().any(|v| v == kind))
            })
        {
            return Err(
                "The private upload must accept verified local bytes for all media kinds".into(),
            );
        }
    }
    if name == "agent.runtime.telegram.status" {
        let states = &observed["outputSchema"]["$defs"]["TelegramState"]["enum"];
        if !states.as_array().is_some_and(|options| {
            [
                "uploading",
                "queued",
                "sending",
                "accepted",
                "failed",
                "unconfirmed",
            ]
            .iter()
            .all(|state| options.iter().any(|v| v == state))
        }) {
            return Err(
                "The private receipt must distinguish pending and uncertain delivery".into(),
            );
        }
    }
    if name == "release.deliver_evidence" {
        for side in ["inputSchema", "outputSchema"] {
            if !observed[side]["$defs"]["Kind"]["enum"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "local-project"))
            {
                return Err(format!("{name} lacks local-project in {side}"));
            }
        }
    }
    if matches!(
        name,
        "agent.message.poll" | "agent.message.claim" | "agent.message.ack"
    ) {
        let message = &observed["outputSchema"]["$defs"]["AgentMessage"]["properties"];
        for field in [
            "message_id",
            "repository_id",
            "kind",
            "claimed_by",
            "acknowledged",
        ] {
            if message.get(field).is_none() {
                return Err(format!("missing AgentMessage.{field} in {name}"));
            }
        }
    }
    if name == "project.checkout.remove.plan" {
        let target = &observed["inputSchema"]["$defs"]["Target"];
        if target["properties"].get("retained_ignored_copy").is_none()
            || observed["outputSchema"]["$defs"]["CheckoutEffect"]["properties"]
                .get("retained_ignored")
                .is_none()
        {
            return Err("checkout review must expose independent ignored-file preservation".into());
        }
    }
    if name == "storage.history" {
        let history = &observed["outputSchema"];
        if history["properties"]["jobs"]["items"]["$ref"] != "#/$defs/Job" {
            return Err("storage.history must return jobs with the original identity".into());
        }
        for field in ["job_id", "kind", "actor", "plan_id"] {
            if history["$defs"]["Job"]["properties"].get(field).is_none() {
                return Err(format!("missing Job.{field} in {name}"));
            }
        }
        // A newly accepted job can still have no item receipt.
        if observed["inputSchema"]["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|key| key == "artifact_id"))
        {
            return Err("storage.history must allow lookup without artifact_id".into());
        }
    }
    if name == "project.checkout.remove.job" {
        let defs = &observed["outputSchema"]["$defs"];
        for (definition, fields) in [
            (
                "CheckoutResult",
                &["worktree_id", "fully_removed", "receipt_id"][..],
            ),
            (
                "Job",
                &[
                    "plan_id",
                    "refreshed_plan_ids",
                    "receipts",
                    "reclaimed_bytes",
                ][..],
            ),
            (
                "ItemReceipt",
                &["artifact_id", "status", "code", "space_change"][..],
            ),
        ] {
            for field in fields {
                if defs[definition]["properties"].get(*field).is_none() {
                    return Err(format!("missing {definition}.{field} in {name}"));
                }
            }
        }
    }
    if name == "agent.settings.get" {
        for (definition, fields) in [
            (
                "RepositoryChoice",
                &[
                    "repository_id",
                    "display_name",
                    "independent_override",
                    "source_repository_id",
                ][..],
            ),
            ("Rule", &["role_id", "inherited", "stale"][..]),
            ("Capabilities", &["models", "efforts", "pairs", "fresh"][..]),
        ] {
            for field in fields {
                if observed["outputSchema"]["$defs"][definition]["properties"]
                    .get(*field)
                    .is_none()
                {
                    return Err(format!("missing {definition}.{field} in {name}"));
                }
            }
        }
    }
    if matches!(name, "project.refresh" | "project.job.status") {
        let progress = &observed["outputSchema"]["$defs"]["RefreshProgress"]["properties"];
        for field in [
            "phase",
            "repositories_total",
            "inventories_processed",
            "checkouts_processed",
            "inspection_retries",
            "incomplete",
            "last_progress_at",
        ] {
            if progress.get(field).is_none() {
                return Err(format!("missing RefreshProgress.{field} in {name}"));
            }
        }
    }
    if name == "storage.job.status" {
        for (def, fields) in [
            ("ItemReceipt", ["artifact_id", "code", "status"]),
            ("RecoveryOption", ["operation", "target", "prerequisites"]),
        ] {
            for field in fields {
                if observed["outputSchema"]["$defs"][def]["properties"]
                    .get(field)
                    .is_none()
                {
                    return Err(format!("missing {def}.{field} in {name}"));
                }
            }
        }
        let progress = &observed["outputSchema"]["$defs"]["ScanProgress"]["properties"];
        for field in [
            "phase",
            "steps_completed",
            "last_success_at_ms",
            "retry_reason",
        ] {
            if progress.get(field).is_none() {
                return Err(format!("missing ScanProgress.{field} in {name}"));
            }
        }
    }
    if name == "test.capacity.preview" {
        let input = &observed["inputSchema"];
        if input["additionalProperties"] != false
            || ["host", "role", "uid", "gid", "binding_digest"]
                .iter()
                .any(|field| input["properties"].get(*field).is_some())
        {
            return Err("capacity preview must not accept caller-supplied authority".into());
        }
    }
    if matches!(name, "deployment.status" | "deployment.start") {
        let readiness = &observed["outputSchema"]["$defs"]["DeploymentReadiness"]["properties"];
        for field in [
            "ready",
            "source_state",
            "route_withdrawal_reason",
            "next_actions",
            "blockers",
        ] {
            if readiness.get(field).is_none() {
                return Err(format!("missing DeploymentReadiness.{field} in {name}"));
            }
        }
    }
    if name == "test.status" {
        let defs = &observed["outputSchema"]["$defs"];
        for (definition, fields) in [
            ("CheckProjection", &["admission"][..]),
            ("CaseProjection", &["admission"][..]),
            (
                "CheckAdmission",
                &[
                    "location",
                    "host",
                    "role",
                    "reason",
                    "queue_position",
                    "wait_ms",
                ][..],
            ),
        ] {
            for field in fields {
                if defs[definition]["properties"].get(*field).is_none() {
                    return Err(format!("missing {definition}.{field} in test.status"));
                }
            }
        }
    }
    // Name a missing field before reporting other installed schema differences.
    if *observed != expected {
        return Err(format!(
            "installed recovery schema differs from candidate source for {name}"
        ));
    }
    Ok(())
}

const RECOVERY_OPERATIONS: &[&str] = &[
    "test.artifact.catalog",
    "deployment.status",
    "deployment.start",
    "test.start",
    "test.retry",
    "test.scratch.retention.retire_aged",
    "test.capacity.preview",
    "test.capacity.get",
    "test.status",
    "storage.scan",
    "storage.register",
    "storage.revalidate",
    "storage.artifact.get",
    "storage.job.status",
    "storage.history",
    "storage.lease.set",
    "storage.lease.release",
    "agent.runtime.telegram.upload",
    "agent.runtime.telegram.chunk",
    "agent.runtime.telegram.send",
    "agent.runtime.telegram.status",
    "agent.message.poll",
    "agent.message.claim",
    "agent.message.ack",
    "storage.cleanup.plan",
    "project.checkout.remove.plan",
    "project.checkout.remove.job",
    "project.refresh",
    "project.job.status",
    "agent.settings.get",
    "agent.settings.save",
    "agent.instruction.current",
    "release.deliver_evidence",
];

pub fn dev_coordinator(source_root: &Path, control_binary: &Path) -> Result<Value, String> {
    let paths = [
        Vec::new(),
        vec!["call"],
        vec!["operations"],
        vec!["schema"],
        vec!["materialize"],
        vec!["telegram-send-file"],
        vec!["local-project", "observe"],
        vec!["local-project", "deliver"],
    ];
    let help = paths
        .into_iter()
        .map(|arguments| {
            let output = command_help(control_binary, &arguments)?;
            Ok((arguments, output))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let result = validate_dev_coordinator_contract(source_root, &help)?;
    let output = Command::new(control_binary)
        .arg("operations")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("operation discovery failed".into());
    }
    let catalog: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "operation discovery returned invalid JSON")?;
    if catalog != devcoordinator2_api::catalog_summary("") {
        return Err("installed operation catalog differs from candidate source".into());
    }
    for name in RECOVERY_OPERATIONS {
        let output = Command::new(control_binary)
            .args(["schema", name])
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("schema discovery failed for {name}"));
        }
        let schema = serde_json::from_slice(&output.stdout)
            .map_err(|_| format!("invalid schema JSON for {name}"))?;
        check_recovery_schema(name, &schema)?;
    }
    Ok(result)
}

pub fn sibling_control_binary() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let directory = executable
        .parent()
        .ok_or_else(|| "tooling executable has no parent directory".to_owned())?;
    Ok(directory.join("devcoordinator2"))
}

pub fn audit_tooling(
    source_root: &Path,
    cargo_program: &str,
    cargo_target_dir: Option<&Path>,
) -> Result<Value, String> {
    let manifest = source_root.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(format!(
            "canonical Cargo workspace is missing: {}",
            manifest.display()
        ));
    }
    let arguments = [
        "test",
        "--locked",
        "--package",
        "devcoordinator2-tooling",
        "--features",
        "selftest-fixtures",
        "--lib",
        "--",
        "--test-threads=1",
    ];
    let mut command = Command::new(cargo_program);
    command
        .args(arguments)
        .current_dir(source_root)
        .env_remove("PYTHONPATH");
    if let Some(path) = cargo_target_dir {
        command.env("CARGO_TARGET_DIR", path);
    }
    let status = command
        .status()
        .map_err(|error| format!("cannot run Rust audit self-tests: {error}"))?;
    if !status.success() {
        return Err(format!(
            "Rust audit self-tests failed with exit {}",
            status.code().unwrap_or(2)
        ));
    }
    Ok(json!({
        "ok": true,
        "suite": "audit-tooling",
        "package": "devcoordinator2-tooling",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_contract_matches_complete_rust_cli_help_shape() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap();
        let help = vec![
            (
                vec![],
                "call operations schema mcp agent-hub-register-private materialize emit-event"
                    .to_owned(),
            ),
            (
                vec!["call"],
                "Usage: call OPERATION --params --params-file".to_owned(),
            ),
            (vec!["operations"], "Usage: operations --prefix".to_owned()),
            (vec!["schema"], "Usage: schema OPERATION".to_owned()),
            (vec!["telegram-send-file"], "--params-file".to_owned()),
            (
                vec!["materialize"],
                "--run-id --check --destination DEVCOORDINATOR_RUN_ID DEVCOORDINATOR_CHECK_NAME"
                    .to_owned(),
            ),
            (
                vec!["local-project", "observe"],
                "--target --output".to_owned(),
            ),
            (vec!["local-project", "deliver"], "--params-file".to_owned()),
        ];
        assert_eq!(
            validate_dev_coordinator_contract(root, &help).unwrap()["ok"],
            true
        );
        let mut missing = help.clone();
        missing[0].1 = missing[0].1.replace("agent-hub-register-private", "");
        assert!(
            validate_dev_coordinator_contract(root, &missing)
                .unwrap_err()
                .contains("agent-hub-register-private")
        );
        let mut missing = help.clone();
        missing
            .iter_mut()
            .find(|(route, _)| route == &["materialize"])
            .unwrap()
            .1 = "--run-id --check --destination".to_owned();
        assert!(
            validate_dev_coordinator_contract(root, &missing)
                .unwrap_err()
                .contains("DEVCOORDINATOR_RUN_ID")
        );
        let mut missing = help.clone();
        missing.pop();
        assert!(
            validate_dev_coordinator_contract(root, &missing)
                .unwrap_err()
                .contains("local-project deliver")
        );
        let mut missing = help.clone();
        missing
            .iter_mut()
            .find(|(route, _)| route == &["call"])
            .unwrap()
            .1 = "Usage: call OPERATION --params".to_owned();
        assert!(
            validate_dev_coordinator_contract(root, &missing)
                .unwrap_err()
                .contains("--params-file")
        );
        let temporary = tempfile::tempdir().unwrap();
        let contract_path = temporary.path().join("skills/dev-coordinator/SKILL.md");
        std::fs::create_dir_all(contract_path.parent().unwrap()).unwrap();
        let contract = read_contract(root, "skills/dev-coordinator/SKILL.md").unwrap();
        let normalized = contract.split_whitespace().collect::<Vec<_>>().join(" ");
        for name in RECOVERY_OPERATIONS {
            let mut schema = devcoordinator2_api::operation_schema(name).unwrap();
            check_recovery_schema(name, &schema).unwrap();
            let (side, field) = match *name {
                "test.start" | "test.retry" => ("inputSchema", "replace_run_id"),
                "test.scratch.retention.retire_aged" => ("outputSchema", "recovery_directory"),
                "test.artifact.catalog" => ("outputSchema", "run_status"),
                "deployment.start" => ("inputSchema", "component"),
                "deployment.status" => ("outputSchema", "route_component"),
                "storage.register" => ("inputSchema", "expected_revision"),
                "storage.scan" | "storage.revalidate" => ("inputSchema", "idempotency_key"),
                "storage.artifact.get" => ("inputSchema", "artifact_id"),
                "storage.job.status" => ("outputSchema", "scan_progress"),
                "storage.history" => ("outputSchema", "next_before_job_id"),
                "storage.lease.set" | "storage.lease.release" => ("outputSchema", "expires_at_ms"),
                "agent.settings.get" => ("inputSchema", "include_repositories"),
                "agent.settings.save" => ("inputSchema", "expected_repository_id"),
                "release.deliver_evidence" => ("outputSchema", "qualified"),
                "agent.instruction.current" => ("outputSchema", "assignments"),
                "test.capacity.preview" => ("outputSchema", "binding_digest"),
                "test.capacity.get" => ("outputSchema", "remote"),
                "test.status" => ("outputSchema", "checks"),
                "agent.runtime.telegram.upload" => ("inputSchema", "sha256"),
                "agent.runtime.telegram.chunk" => ("inputSchema", "offset"),
                "agent.runtime.telegram.send" => ("inputSchema", "request_key"),
                "agent.runtime.telegram.status" => ("outputSchema", "message_id"),
                "agent.message.poll" => ("inputSchema", "after_id"),
                "agent.message.claim" | "agent.message.ack" => ("inputSchema", "message_id"),
                "project.checkout.remove.job" => ("outputSchema", "targets"),
                "project.refresh" | "project.job.status" => ("outputSchema", "refresh_progress"),
                _ => ("inputSchema", "atomic"),
            };
            schema[side]["properties"]
                .as_object_mut()
                .unwrap()
                .remove(field)
                .unwrap();
            assert!(
                check_recovery_schema(name, &schema)
                    .unwrap_err()
                    .contains(field)
            );
            let mut other = devcoordinator2_api::operation_schema(name).unwrap();
            other["description"] = json!("changed description");
            assert!(
                check_recovery_schema(name, &other)
                    .unwrap_err()
                    .contains("differs")
            );
        }
        let name = "release.deliver_evidence";
        for side in ["inputSchema", "outputSchema"] {
            let mut schema = devcoordinator2_api::operation_schema(name).unwrap();
            schema[side]["$defs"]["Kind"]["enum"]
                .as_array_mut()
                .unwrap()
                .retain(|k| k != "local-project");
            assert!(
                check_recovery_schema(name, &schema)
                    .unwrap_err()
                    .contains("local-project")
            );
        }
        for required in [
            "execution.release",
            "test.scratch.retention.retire_aged",
            "exact_output_files",
            "output_files",
            "hold_for_review",
            "review_pending",
            "review.delivery.register",
            "review.snapshot",
            "review.workflows",
            "review.use",
            "assessment.findings",
            "agent-hub-register-private",
            "registration_unconfirmed",
            "agent.message.poll",
            "agent.message.claim",
            "agent.message.ack",
            "after_id",
            "has_more",
            "message_id",
            "route_lease_conflict",
            "route_component",
            "route_withdrawal_reason",
            "restore-compose-route",
            "storage.scan",
            "storage.register",
            "inspect-registration",
            "storage.revalidate",
            "storage.artifact.get",
            "configured_checkout_revalidation_required",
            "git_owner_unknown",
            "tracked_source",
            "storage.job.status",
            "scan_progress",
            "steps_completed",
            "last_success_at_ms",
            "retry_reason",
            "storage.lease.set",
            "storage.lease.release",
            "artifact_revalidation_in_progress",
            "artifact_cleanup_in_progress",
            "artifact_storage_claimed",
            "project.refresh",
            "project.job.status",
            "refresh_progress",
            "inventories_processed",
            "inspection_retries",
            "agent.settings.get",
            "agent.settings.save",
            "agent.instruction.current",
            "include_repositories",
            "after_repository_id",
            "next_repository_id",
            "independent_override",
            "source_repository_id",
            "expected_repository_id",
            "expected_runtime_revision",
            "local-project observe",
            "local-project deliver",
            "runtime_files",
            "opaque inputs",
            "test.capacity.preview",
            "queue_position",
            "wait_ms",
            "binding_digest",
            "project.checkout.remove.job",
            "checkout_removal_unconfirmed",
            "inspect-checkout-removal",
            "storage.history",
            "next_before_ms",
            "next_before_job_id",
            "refreshed_plan_ids",
            "checkout_git_changed",
            "retained_ignored_copy",
            "checkout_retained_copy_changed",
            "checkout_retained_copy_unverified",
            "fully_removed",
            "receipt_id",
            "space_change",
        ] {
            std::fs::write(&contract_path, normalized.replace(required, "omitted")).unwrap();
            assert!(
                validate_dev_coordinator_contract(temporary.path(), &help)
                    .unwrap_err()
                    .contains(required)
            );
        }
        let mut history = devcoordinator2_api::operation_schema("storage.history").unwrap();
        history["inputSchema"]["required"] = serde_json::json!(["artifact_id"]);
        assert!(
            check_recovery_schema("storage.history", &history)
                .unwrap_err()
                .contains("artifact_id")
        );
        let mut history = devcoordinator2_api::operation_schema("storage.history").unwrap();
        history["outputSchema"]["properties"]["jobs"]["items"] = serde_json::json!({});
        assert!(
            check_recovery_schema("storage.history", &history)
                .unwrap_err()
                .contains("jobs")
        );
        for field in ["name", "decision_id"] {
            let operation = "test.scratch.retention.retire_aged";
            let mut schema = devcoordinator2_api::operation_schema(operation).unwrap();
            schema["inputSchema"]["$defs"]["ReviewedScratchDirectory"]["required"]
                .as_array_mut()
                .unwrap()
                .retain(|key| key != field);
            assert!(
                check_recovery_schema(operation, &schema)
                    .unwrap_err()
                    .contains(field)
            );
        }
        for (name, definition, field) in [
            (
                "deployment.status",
                "DeploymentReadiness",
                "route_withdrawal_reason",
            ),
            (
                "deployment.start",
                "DeploymentReadiness",
                "route_withdrawal_reason",
            ),
            (
                "agent.settings.get",
                "RepositoryChoice",
                "independent_override",
            ),
            (
                "agent.settings.get",
                "RepositoryChoice",
                "source_repository_id",
            ),
            ("agent.settings.get", "Rule", "inherited"),
            ("agent.settings.get", "Capabilities", "pairs"),
            ("agent.settings.get", "Capabilities", "fresh"),
            ("storage.job.status", "ScanProgress", "phase"),
            ("storage.job.status", "ScanProgress", "steps_completed"),
            ("storage.job.status", "ScanProgress", "last_success_at_ms"),
            ("storage.job.status", "ScanProgress", "retry_reason"),
            ("storage.job.status", "ItemReceipt", "code"),
            ("storage.job.status", "RecoveryOption", "target"),
            ("storage.history", "Job", "actor"),
            ("storage.history", "Job", "plan_id"),
            (
                "project.checkout.remove.job",
                "CheckoutResult",
                "fully_removed",
            ),
            ("agent.message.poll", "AgentMessage", "message_id"),
            ("agent.message.claim", "AgentMessage", "claimed_by"),
            ("agent.message.ack", "AgentMessage", "acknowledged"),
            ("project.checkout.remove.job", "Job", "receipts"),
            ("project.checkout.remove.job", "Job", "refreshed_plan_ids"),
            ("project.checkout.remove.job", "ItemReceipt", "space_change"),
        ] {
            let mut schema = devcoordinator2_api::operation_schema(name).unwrap();
            schema["outputSchema"]["$defs"][definition]["properties"]
                .as_object_mut()
                .unwrap()
                .remove(field)
                .unwrap();
            assert!(
                check_recovery_schema(name, &schema)
                    .unwrap_err()
                    .contains(field)
            );
        }
        for required in WORKFLOW_TERMS {
            let changed = normalized.replace(required, "removed workflow guarantee");
            std::fs::write(&contract_path, changed).unwrap();
            assert!(
                validate_dev_coordinator_contract(temporary.path(), &help)
                    .unwrap_err()
                    .contains(required),
                "accepted missing {required}"
            );
        }
        for retired in RETIRED_WORKFLOW_TERMS {
            std::fs::write(&contract_path, format!("{contract}\n{retired}\n")).unwrap();
            assert!(
                validate_dev_coordinator_contract(temporary.path(), &help)
                    .unwrap_err()
                    .contains("retired guidance"),
                "accepted {retired}"
            );
        }

        // A valid skill can ship with a policy that no runtime can load.
        std::fs::write(&contract_path, &contract).unwrap();
        let policy = temporary.path().join("reference/universal");
        std::fs::create_dir_all(policy.join("modules")).unwrap();
        std::fs::write(
            policy.join("AGENTS.md"),
            "<!-- codex:focused-policy:v1 -->\n# Universal Agent Instructions — Mandatory Core\n",
        )
        .unwrap();
        let modules = ["one", "two", "three", "four"].map(|id| {
            let path = format!("modules/{id}.md");
            std::fs::write(policy.join(&path), "x".repeat(32 * 1024)).unwrap();
            json!({"id": id, "relativePath": path, "applicability": ["always"]})
        });
        std::fs::write(
            policy.join("modules.json"),
            json!({"version": 1, "modules": modules}).to_string(),
        )
        .unwrap();
        assert!(
            validate_dev_coordinator_contract(temporary.path(), &help)
                .unwrap_err()
                .contains("focused policy bundle exceeds its byte limit")
        );
    }

    #[test]
    fn audit_tooling_rejects_a_non_workspace_root_before_launch() {
        let missing = std::env::temp_dir().join("devcoordinator2-missing-workspace-root");
        assert!(
            audit_tooling(&missing, "cargo", None)
                .unwrap_err()
                .contains("Cargo workspace is missing")
        );
    }
}
