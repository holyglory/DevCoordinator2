//! Host approval is deliberately separate from both repository configuration
//! and the start request. Preview, start and grant use the same binding.
use super::*;
use crate::capacity::remote::{Cost, Decision, RemoteRun, Route};
use devcoordinator2_api::params::{PreviewTestCapacity, StartMode};
use devcoordinator2_api::results::{RegisteredRepository, TestCapacityBinding};
use devcoordinator2_executor_core::UnixPermitProvider;
use devcoordinator2_executor_protocol::{CheckPhase, CheckRole, CompletionMode};
use serde::Deserialize;
use sha2::{Digest, Sha256};

mod transport;
use transport::{Candidate, DECLARATION};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema: u8,
    authorizations: Vec<Approval>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Approval {
    binding: TestCapacityBinding,
    host: u8,
    role: devcoordinator2_api::results::RemoteRole,
}

impl Policy {
    fn read(path: &Path) -> Option<Self> {
        // An explicit daemon process setting is the only path authority.
        // Never consult a repository's .env or an unrelated installation.
        let parent = path.parent()?;
        let directory = std::fs::symlink_metadata(parent).ok()?;
        if !path.is_absolute()
            || !directory.is_dir()
            || directory.uid() != 0
            || directory.mode() & 0o022 != 0
            || std::fs::canonicalize(parent).ok()? != parent
        {
            return None;
        }
        let policy: Self =
            crate::config::read_private_json_mode(path, "remote test capacity policy", true)
                .ok()?;
        policy.valid().then_some(policy)
    }

    fn valid(&self) -> bool {
        fn hex(value: &str, len: usize) -> bool {
            value.len() == len
                && value
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        }
        use devcoordinator2_executor_protocol::valid_test_name;
        let mut seen = HashSet::new();
        matches!(self.schema, 1 | 2)
            && self.authorizations.len() <= 128
            && self.authorizations.iter().all(|row| {
                let item = &row.binding;
                (1..=32).contains(&row.host)
                    && item.transport.as_ref().is_none_or(|info| {
                        self.schema == 2 && info.role == row.role && transport::allowed(info)
                    })
                    && item.uid != 0
                    && item
                        .repository_id
                        .strip_prefix('r')
                        .is_some_and(|id| hex(id, 16))
                    && item
                        .worktree_id
                        .strip_prefix('w')
                        .is_some_and(|id| hex(id, 16))
                    && valid_test_name(&item.test)
                    && valid_test_name(&item.check)
                    && hex(&item.source_digest, 64)
                    && hex(&item.config_digest, 64)
                    && hex(&item.binding_digest, 64)
                    && seen.insert(&item.binding_digest)
            })
    }
}

fn ineligible() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ParamsInvalid,
        "Select an uncached direct process check without a local build or dynamic fixture. Consumed artifacts require a pinned DC2_TRANSPORT and a registered worker supporting transport claims.",
    )
}

#[allow(clippy::too_many_arguments)]
fn binding(
    database: &Database,
    registration: &RegisteredRepository,
    execution: (u32, u32),
    targets: &[String],
    plan: &ExecutionPlan,
    name: &str,
    probe: &dyn TestCommand,
    environment: &BTreeMap<String, String>,
) -> Option<Candidate> {
    let check = plan.active_checks().find(|row| row.name == name)?;
    if check.command.is_none()
        || check.role != CheckRole::Work
        || !matches!(
            check.phase,
            CheckPhase::Check | CheckPhase::Case | CheckPhase::Cleanup
        )
        || check.completion != CompletionMode::Process
        || check.cacheable
        || !check.cache_inputs.is_empty()
        || plan.database_checks.contains(name)
        || plan.environment_files.contains_key(name)
        || plan.reused.contains_key(name)
        || plan.proof == ProofKind::Retry
    {
        return None;
    }
    let metadata = std::fs::symlink_metadata(&registration.worktree_path).ok()?;
    if !metadata.is_dir() || registration.worktree_path != plan.worktree_root {
        return None;
    }
    if check.env.contains_key(DECLARATION) {
        return transport::candidate(
            database,
            registration,
            execution,
            plan,
            check,
            environment,
            &metadata,
        );
    }
    if !check.consumes.is_empty() {
        return None;
    }
    let executable = check.command.as_ref()?.first()?;
    let search = command_path(check, environment);
    // Relative or empty search entries could select a different program
    // in the child's cwd. Such searches stay on ordinary admission.
    if !executable.contains('/') && search.split(':').any(|part| !Path::new(part).is_absolute()) {
        return None;
    }
    let program = resolve_program(
        probe,
        execution,
        Path::new(&registration.worktree_path),
        &check.cwd,
        executable,
        search,
    )?;
    let binary = std::fs::metadata(&program).ok()?;
    if !binary.is_file() || binary.mode() & 0o111 == 0 {
        return None;
    }
    // The configuration digest covers the complete declaration including
    // inherited environment. The check fingerprint binds its exact command
    // and declared environment. Neither includes generated run credentials.
    // Runtime directories and the run ID are deliberately absent here. The
    // private executor handshake below binds those separately for each run.
    let bytes = serde_json::to_vec(&(
        "remote-test-capacity-v1",
        execution,
        (&registration.repository_id, &registration.worktree_id),
        (&registration.worktree_path, metadata.dev(), metadata.ino()),
        (&plan.test, targets, plan.requested_tier, plan.proof),
        (&plan.selection, &plan.case_selection),
        (&plan.source_digest, &plan.config_digest),
        (
            &program,
            binary.dev(),
            binary.ino(),
            binary.ctime(),
            binary.ctime_nsec(),
        ),
        (
            &check.name,
            &check.source_name,
            &check.cwd,
            check.tier,
            &check.fingerprint,
        ),
    ))
    .ok()?;
    Some(Candidate {
        binding: TestCapacityBinding {
            uid: execution.0,
            gid: execution.1,
            repository_id: registration.repository_id.clone(),
            worktree_id: registration.worktree_id.clone(),
            test: plan.test.clone(),
            check: check.name.clone(),
            requested_tier: api_tier(plan.requested_tier),
            source_digest: plan.source_digest.clone(),
            config_digest: plan.config_digest.clone(),
            binding_digest: lower_hex(&Sha256::digest(bytes)),
            transport: None,
        },
        destination: None,
    })
}

impl TestLifecycle {
    pub fn preview_capacity(
        &self,
        preview: PreviewTestCapacity,
        caller: &Caller,
    ) -> Result<TestCapacityBinding, ProtocolError> {
        if caller.uid == 0 || caller.is_console() {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "Preview capacity as the registered non-root local execution account.",
            ));
        }
        if preview.test.is_some() && !preview.targets.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "test and target composition are separate modes",
            ));
        }
        let path = Path::new(&preview.path);
        let (registration, uid, gid) = self
            .inner
            .registry
            .registered_execution_source_for(path, Some((caller.uid, caller.gid)))?;
        self.inner
            .registry
            .ensure_test_input_execution_available(path)?;
        let params = StartTest {
            timed_checks: Vec::new(),
            supervised_check: None,
            path: preview.path.clone(),
            test: preview.test,
            checks: preview.checks,
            targets: preview.targets,
            cases: preview.cases,
            tier: preview.tier,
            expected_worktree_id: None,
            mode: StartMode::Attach,
            replace_run_id: None,
            wait_for_slot: false,
            deadline_at: None,
        };
        let selection = self.prepare_selection(&params, None, path, (uid, gid), None)?;
        let spec = &selection.specification;
        let check = spec
            .check_aliases
            .get(&preview.check)
            .unwrap_or(&preview.check);
        let mut plan = self.build_plan(
            spec,
            &selection.selected,
            "capacity-preview",
            path,
            &selection.coverage,
            BTreeMap::new(),
        )?;
        add_shared_phases(&mut plan, spec)
            .map_err(|error| ProtocolError::new(ErrorCode::ParamsInvalid, error))?;
        plan.validate()
            .map_err(|error| ProtocolError::new(ErrorCode::ParamsInvalid, error.to_string()))?;
        self.verify_launch_inputs(path, &selection.coverage, (uid, gid))?;
        binding(
            &self.inner.database,
            &registration,
            (uid, gid),
            &spec.targets,
            &plan,
            check,
            self.inner.command.as_ref(),
            &spec.env,
        )
        .map(|candidate| candidate.binding)
        .ok_or_else(ineligible)
    }

    /// An opted-in transport must never silently bypass its destination queue.
    /// Legacy leaves still use ordinary Auto without a matching approval.
    pub(super) fn remote_run(
        &self,
        caller: &Caller,
        registration: &RegisteredRepository,
        plan: &ExecutionPlan,
        targets: &[String],
        unit: &str,
        environment: &BTreeMap<String, String>,
    ) -> Result<Option<RemoteRun>, ProtocolError> {
        let run = self.approved_run(caller, registration, plan, targets, unit, environment);
        if environment.contains_key(DECLARATION)
            || plan.active_checks().any(|check| {
                check.env.contains_key(DECLARATION)
                    && !run
                        .as_ref()
                        .is_some_and(|run| run.tickets.contains_key(&check.name))
            })
        {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "A declared DC2_TRANSPORT requires a current, administrator-approved preview binding and a registered destination worker. Check test.capacity.preview before starting.",
            ));
        }
        Ok(run)
    }

    fn approved_run(
        &self,
        caller: &Caller,
        registration: &RegisteredRepository,
        plan: &ExecutionPlan,
        targets: &[String],
        unit: &str,
        environment: &BTreeMap<String, String>,
    ) -> Option<RemoteRun> {
        if caller.is_console() || caller.uid == 0 || plan.supervised_input.is_some() {
            return None;
        }
        let path = PathBuf::from(std::env::var_os(
            "DEVCOORDINATOR2_REMOTE_TEST_CAPACITY_FILE",
        )?);
        let policy = Policy::read(&path)?;
        let account = (caller.uid, caller.gid);
        let mut approvals = BTreeMap::new();
        let mut tickets = BTreeMap::new();
        for row in policy.authorizations {
            if row.binding.repository_id == registration.repository_id
                && row.binding.worktree_id == registration.worktree_id
                && (row.binding.uid, row.binding.gid) == account
                && row.binding.test == plan.test
                && let Some(candidate) = binding(
                    &self.inner.database,
                    registration,
                    account,
                    targets,
                    plan,
                    &row.binding.check,
                    self.inner.command.as_ref(),
                    environment,
                )
                && candidate.binding == row.binding
            {
                if let Some((target, demand)) = candidate.destination {
                    let ticket = target
                        .ticket(&registration.repository_id, &row.binding.check, demand)
                        .ok()?;
                    tickets.insert(row.binding.check.clone(), ticket);
                }
                approvals.insert(row.binding.check.clone(), row);
            }
        }
        if approvals.is_empty() {
            return None;
        }
        let executor = std::fs::metadata(&self.inner.executor).ok()?;
        let routes = approvals
            .iter()
            .map(|(check, approval)| {
                (
                    check.clone(),
                    Route {
                        host: approval.host,
                        role: approval.role,
                        cost: approval.binding.transport.as_ref().map(|info| Cost {
                            millicores: info.local_millicores,
                            memory_mb: info.local_memory_mb,
                        }),
                    },
                )
            })
            .collect();
        let digest = UnixPermitProvider::digest(plan, environment);

        let snapshot = Snapshot {
            lifecycle: Arc::downgrade(&self.inner),
            path,
            account,
            approvals,
            unit: unit.to_owned(),
            targets: targets.to_vec(),
            plan: plan.clone(),
            environment: environment.clone(),
        };
        let mut run = RemoteRun::new(
            routes,
            account.1,
            (executor.dev(), executor.ino()),
            digest,
            Arc::new(move |check, pid, cancelled| snapshot.verify(check, pid, cancelled)),
        );
        run.tickets = tickets;
        Some(run)
    }
}

struct Snapshot {
    lifecycle: std::sync::Weak<Inner>,
    path: PathBuf,
    account: (u32, u32),
    approvals: BTreeMap<String, Approval>,
    unit: String,
    targets: Vec<String>,
    plan: ExecutionPlan,
    environment: BTreeMap<String, String>,
}

impl Snapshot {
    fn verify(&self, check: &str, pid: u32, cancelled: &AtomicBool) -> Decision {
        self.verify_bound(check, pid, cancelled)
            .unwrap_or(Decision::Deny)
    }

    fn verify_bound(&self, check: &str, pid: u32, cancelled: &AtomicBool) -> Option<Decision> {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        let inner = self.lifecycle.upgrade()?;
        let approval = self.approvals.get(check)?;
        let path = Path::new(&self.plan.worktree_root);
        let (uid, gid) = self.account;
        // A Unix peer cannot claim the registered executor's identity. Check
        // PID 1's current owner even when this connection waited a long time.
        let properties = inner
            .systemd
            .show_unit_with_timeout(
                &self.unit,
                &["ActiveState", "MainPID"],
                Duration::from_secs(5),
            )
            .ok()?;
        if property(&properties, "ActiveState") != Some("active")
            || property(&properties, "MainPID")?.parse::<u32>().ok()? != pid
            || inner.systemd.process_uids(pid)? != [uid; 4]
            || cancelled.load(Ordering::Acquire)
        {
            return None;
        }
        let (registered, _, _) = inner
            .registry
            .registered_execution_source_for(path, Some(self.account))
            .ok()?;
        if registered.repository_id != approval.binding.repository_id
            || registered.worktree_id != approval.binding.worktree_id
        {
            return None;
        }
        inner
            .registry
            .ensure_test_input_execution_available(path)
            .ok()?;
        // The helper always runs as the non-root execution account. Never run
        // a repository command or Git as the privileged broker. Expensive
        // fingerprinting must precede the final checkout and plan checks.
        let source = inner
            .command
            .source_digest_while_connected(&inner.executor, path, uid, gid, cancelled)
            .ok();
        if cancelled.load(Ordering::Acquire) || inner.systemd.process_uids(pid)? != [uid; 4] {
            return None;
        }
        let current_registration = inner.registry.registered_worktree(path).ok()??;
        if binding(
            &inner.database,
            &current_registration,
            self.account,
            &self.targets,
            &self.plan,
            check,
            inner.command.as_ref(),
            &self.environment,
        )
        .as_ref()
        .map(|candidate| &candidate.binding)
            != Some(&approval.binding)
        {
            return None;
        }
        let current = inner.store.open_current(path).ok()??;
        if inner.store.read_current_plan(&current).ok()?? != self.plan
            || !inner
                .store
                .matches_environment(&current, &self.environment)
                .ok()?
        {
            return None;
        }
        if source.as_ref() != Some(&self.plan.source_digest)
            || crate::repository_config::test_config_digest(path)
                .ok()
                .as_ref()
                != Some(&self.plan.config_digest)
            || !Policy::read(&self.path)
                .is_some_and(|policy| policy.authorizations.contains(approval))
        {
            return Some(if approval.binding.transport.is_some() {
                Decision::Deny
            } else {
                Decision::Ordinary
            });
        }
        Some(Decision::Approved)
    }
}
