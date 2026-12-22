//! The local broker retains a run-specific verifier, never a project path
//! from which to retrieve private input after a wait or restart.
use super::*;
use crate::local_project::transport::image;
use devcoordinator2_executor_core::{UnixPermitProvider, supervised::Handoff};

struct Expected {
    account: (u32, u32),
    repository: String,
    worktree: String,
    executor: (u64, u64),
    unit: String,
    plan: ExecutionPlan,
    environment: BTreeMap<String, String>,
}

impl Expected {
    fn verify(&self, inner: &Inner, pid: u32, cancelled: &AtomicBool) -> Option<()> {
        let path = Path::new(&self.plan.worktree_root);
        let (uid, gid) = self.account;
        let owner = || {
            if cancelled.load(Ordering::Acquire)
                || pid <= 1
                || image(Path::new(&format!("/proc/{pid}/exe")))? != self.executor
                || inner.systemd.process_uids(pid)? != [uid; 4]
            {
                return None;
            }
            let unit = inner
                .systemd
                .show_unit_with_timeout(
                    &self.unit,
                    &["ActiveState", "MainPID"],
                    Duration::from_secs(5),
                )
                .ok()?;
            (property(&unit, "ActiveState") == Some("active")
                && property(&unit, "MainPID")?.parse::<u32>().ok()? == pid)
                .then_some(())
        };
        owner()?;
        let source = inner
            .command
            .source_digest_while_connected(&inner.executor, path, uid, gid, cancelled)
            .ok()?;
        let (registered, _, _) = inner
            .registry
            .registered_execution_source_for(path, Some(self.account))
            .ok()?;
        inner
            .registry
            .ensure_test_input_execution_available(path)
            .ok()?;
        let current = inner.store.open_current(path).ok()??;
        if registered.repository_id != self.repository
            || registered.worktree_id != self.worktree
            || source != self.plan.source_digest
            || crate::repository_config::test_config_digest(path).ok()? != self.plan.config_digest
            || inner.store.read_current_plan(&current).ok()?? != self.plan
            || !inner
                .store
                .matches_environment(&current, &self.environment)
                .ok()?
        {
            return None;
        }
        owner()
    }
}

impl TestLifecycle {
    /// An absent optional field in a legacy receipt must never override an
    /// independent retained copy of the input binding.
    pub(super) fn verify_retry_input(
        &self,
        worktree: &Path,
        run_id: &str,
        current: Option<&TestSummary>,
        input: &devcoordinator2_executor_protocol::SupervisedInput,
    ) -> Result<(), ProtocolError> {
        let store = &self.inner.store;
        let id = Some(&input.binding_id);
        if current.is_some_and(|s| s.supervised_input_id.as_ref() != id)
            || store
                .find_history(worktree, run_id)
                .map_err(state_start_error)?
                .is_some_and(|s| s.supervised_input_id.as_ref() != id)
        {
            return Err(crate::supervised::refuse());
        }
        if current.is_some()
            && let Some(directory) = store.open_current(worktree).map_err(state_start_error)?
            && let Some(plan) = store
                .read_current_plan(&directory)
                .map_err(state_start_error)?
            && (plan.run_id != run_id || plan.supervised_input.as_ref() != Some(input))
        {
            return Err(crate::supervised::refuse());
        }
        Ok(())
    }

    pub(super) fn register_supervision(
        &self,
        input: Arc<Handoff>,
        account: (u32, u32),
        registered: &devcoordinator2_api::results::RegisteredRepository,
        unit: &str,
        plan: &ExecutionPlan,
        environment: &BTreeMap<String, String>,
    ) -> Result<(), ProtocolError> {
        let expected = Expected {
            account,
            repository: registered.repository_id.clone(),
            worktree: registered.worktree_id.clone(),
            executor: image(&self.inner.executor).ok_or_else(crate::supervised::refuse)?,
            unit: unit.to_owned(),
            plan: plan.clone(),
            environment: environment.clone(),
        };
        let weak = Arc::downgrade(&self.inner);
        self.inner.capacity.register_input(
            &plan.run_id,
            account.1,
            UnixPermitProvider::digest(plan, environment),
            input,
            move |pid, cancelled| {
                weak.upgrade()
                    .is_some_and(|inner| expected.verify(&inner, pid, cancelled).is_some())
            },
        )
    }
}
