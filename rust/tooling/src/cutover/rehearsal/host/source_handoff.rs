//! Extends the existing marker-bound real installer journey, preserving its
//! complete ordinary and native upgrade/rollback proofs.
use super::*;

pub(super) fn cleanup_retained(root: &Path, report: &Path) -> Result<Value, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("retained installer cleanup requires its root fixture driver".into());
    }
    let owned = marker(root, 0)?;
    let result = finalize::private(report, 0)?;
    if result["fixture_only"] != true
        || result["namespace"] != owned.namespace
        || result["report_path"].as_str() != report.to_str()
        || result["status"] != "failed"
        || result["cleanup_complete"] != false
        || owned.native_binding_sha256.is_some()
    {
        return Err("retained cleanup requires the exact failed current-native fixture report and ownership marker".into());
    }
    let manifest = install::read_and_verify_manifest_owned(
        &root.join("etc/install-manifest.json"),
        &install::HostRunner,
        0,
    )?;
    if manifest.source_commit != owned.source_commit
        || !Path::new(&manifest.source_root).starts_with(root)
    {
        return Err("retained source fixture no longer owns its installation source".into());
    }
    let source = std::fs::metadata(&manifest.source_root)
        .map_err(|_| "retained fixture source is unavailable")?;
    let input = Config {
        canonical_source_handoff: true,
        candidate_manifest: root.join("candidate.json"),
        prior_manifest: root.join("candidate.json"),
        native_prior_manifest: None,
        work_root: root.into(),
        report: report.into(),
        postgres_bin: "/usr/lib/postgresql/17/bin".into(),
        postgres_account: "devcoordinator2-pg".into(),
        caller_uid: source.uid(),
        caller_gid: source.gid(),
    };
    let layout = Fixture::layout(&input, &owned.namespace);
    let snapshot = read_snapshot(&root.join("cutover/source-handoff-success"), 0)?;
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| Path::new(&entry.path) == layout.installed_manifest)
        .ok_or("retained fixture has no captured original installation")?;
    let prior: InstallManifest = serde_json::from_slice(
        &BASE64
            .decode(
                entry
                    .content_base64
                    .as_deref()
                    .ok_or("retained prior fixture manifest is unavailable")?,
            )
            .map_err(|_| "retained fixture manifest encoding is invalid")?,
    )
    .map_err(|_| "retained prior fixture manifest is invalid")?;
    let artifacts = report.with_extension("cleanup-retry.artifacts");
    if artifacts.exists() {
        return Err("retained cleanup retry evidence already exists".into());
    }
    directory(&artifacts, 0o700, (0, 0))?;
    let mut fixture = Fixture {
        marker: owned,
        input,
        layout,
        candidate: manifest,
        final_candidate: None,
        prior,
        artifacts: artifacts.clone(),
        runner: Arc::new(Recorder {
            directory: artifacts.clone(),
            next: Mutex::new(0),
            owner: (0, 0),
        }),
        repository_id: String::new(),
        runtime_prepared: true,
    };
    fixture.cleanup()?;
    let receipt = serde_json::json!({"schema":1,"fixture_only":true,"status":"cleaned","original_report":report,"work_root":root,"cleanup_complete":true,"evidence":artifacts});
    write(
        &report.with_extension("cleanup-retry.json"),
        &serde_json::to_vec(&receipt).map_err(|_| "cannot retain fixture cleanup retry receipt")?,
        0o600,
    )?;
    Ok(receipt)
}

impl Fixture {
    fn exercise_source_rollback(&self, trial: &HostCutoverConfig) -> Result<Value, String> {
        let mut host =
            HostCutover::new_owned_checked(trial.clone(), self.runner.clone(), (0, 0), true)?;
        host.rehearsal_fail_edge_start = true;
        let edge_before = self.native_edge_log()?;
        let error = activate(&mut host)
            .err()
            .ok_or("source handoff fixture did not reach its injected rollback")?;
        // Activation can fail before source relocation creates a journal. Check
        // the intended fault first so that a later read cannot hide the cause.
        self.verify_native_edge_failure(&edge_before, &error)?;
        let handoff = finalize::private(
            &trial.transaction_dir.join("canonical-source-handoff.json"),
            0,
        )
        .map_err(|reason| {
            format!("The rollback record could not be verified after the simulated edge failure. {reason}. {error:.2048}")
        })?;
        if handoff["rollback_from"] != "pointers_applied" || handoff["status"] != "rolled_back" {
            return Err("source handoff did not roll back from the applied pointers".into());
        }
        Ok(handoff)
    }

    pub(super) fn prepare_current_source(&mut self) -> Result<(), String> {
        let source = self.input.work_root.join("source");
        guard_scenario::clone_source(
            Path::new(&self.candidate.source_root),
            &source,
            self.runner.as_ref(),
        )?;
        if install::validate_live_checkout(&source, false, self.runner.as_ref())?
            != self.candidate.source_commit
        {
            return Err("current-native fixture source differs from its normal candidate".into());
        }
        self.candidate.source_root = path_text(&source)?;
        self.prior.source_root = self.candidate.source_root.clone();
        Ok(())
    }
    pub fn exercise_source_handoff(&mut self, report: &mut Report) -> Result<(), String> {
        let old = PathBuf::from(&self.candidate.source_root);
        if old != self.input.work_root.join("source") {
            return Err("source handoff fixture cannot select a real canonical checkout".into());
        }
        let declared_source = self.input.work_root.join("approved-source");
        directory(&declared_source, 0o711, (0, 0))?;
        let new = declared_source.join("primary");
        // Create every installer worktree before assigning the fixture's
        // common Git directory to its execution principal. With umask 077 a
        // later root-created .git/worktrees entry is invisible to that owner.
        // The private checkouts and their .git pointers are outside old.
        let mut pinned = Vec::new();
        for manifest in [&self.prior, &self.candidate] {
            let source = install::edge_source::prepare(
                manifest,
                &self.layout.source_cache_dir,
                (0, 0),
                self.runner.as_ref(),
            )?;
            if !pinned
                .iter()
                .any(|existing: &install::edge_source::PinnedSource| {
                    existing.checkout == source.checkout
                })
            {
                pinned.push(source);
            }
        }
        required(
            self.runner.as_ref(),
            Path::new("/usr/bin/chown"),
            vec![
                "--recursive".into(),
                format!("{}:{}", self.input.caller_uid, self.input.caller_gid).into(),
                "--".into(),
                old.as_os_str().to_owned(),
            ],
        )?;
        install::set_env_value(
            &self.layout.instance_env,
            "DEVCOORDINATOR2_SOURCE_ROOT",
            &path_text(&old)?,
        )?;
        // The installed release can differ from the candidate checked out at old.
        // Failed handoffs must return this exact previously running release.
        let original_manifest = install::read_and_verify_prior_manifest_owned(
            &self.layout.installed_manifest,
            self.runner.as_ref(),
            0,
        )?;
        self.systemctl(&["restart", &self.layout.daemon_unit])?;
        self.wait_ping(3, &original_manifest.source_commit)?;
        if self.input.native_prior_manifest.is_none() {
            self.exercise_native_availability(report)?;
        }
        let helper = self.input.work_root.join("bin/fixture-client");
        let call = |operation, params| {
            client_as(
                &helper,
                &self.layout.socket_path,
                self.input.caller_uid,
                self.input.caller_gid,
                &envelope(3, operation, params),
            )
        };
        // Reproduce the historical root-attributed registration while the
        // pinned physical source still belongs to the explicit non-root owner.
        let registered = data(super::super::request(
            &self.layout.socket_path,
            &envelope(
                3,
                OperationId::RepositoryRegister,
                serde_json::json!({"path":old}),
            ),
        )?)?;
        let repository = registered["repository_id"]
            .as_str()
            .ok_or("source fixture registration has no repository identity")?
            .to_owned();
        let worktree = registered["worktree_id"]
            .as_str()
            .ok_or("source fixture registration has no worktree identity")?
            .to_owned();
        let linked_parent = self.input.work_root.join("native-checkouts");
        directory(
            &linked_parent,
            0o750,
            (self.input.caller_uid, self.input.caller_gid),
        )?;
        let linked = linked_parent.join("distinct-native-checkout");
        required(
            self.runner.as_ref(),
            Path::new("/usr/bin/setpriv"),
            vec![
                format!("--reuid={}", self.input.caller_uid).into(),
                format!("--regid={}", self.input.caller_gid).into(),
                "--init-groups".into(),
                "--reset-env".into(),
                "--".into(),
                "/usr/bin/git".into(),
                "-C".into(),
                old.as_os_str().to_owned(),
                "-c".into(),
                "core.hooksPath=/dev/null".into(),
                "-c".into(),
                "core.fsmonitor=false".into(),
                "worktree".into(),
                "add".into(),
                "--quiet".into(),
                "-b".into(),
                format!("handoff-native-{}", self.marker.namespace).into(),
                "--".into(),
                linked.as_os_str().to_owned(),
            ],
        )?;
        let dirty_value = b"valuable dirty work in a distinct linked native checkout\n";
        install::atomic_file(
            &linked.join("dirty-survives.txt"),
            dirty_value,
            0o644,
            Some((self.input.caller_uid, self.input.caller_gid)),
        )?;
        let linked_registration = data(call(
            OperationId::RepositoryRegister,
            serde_json::json!({"path":linked}),
        )?)?;
        let linked_id = linked_registration["worktree_id"]
            .as_str()
            .ok_or("distinct native checkout has no registered identity")?
            .to_owned();
        let fixture_database =
            devcoordinator2_control::database::Database::connect_existing(&self.native_config()?)
                .map_err(|_| "legacy principal fixture observer is unavailable")?;
        let registered_uid = fixture_database
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT registered_by_uid FROM repositories WHERE repository_id=$1",
                        [&repository],
                        |row| row.get::<_, u32>(0),
                    )
                    .map_err(devcoordinator2_control::database::DatabaseError::from)
            })
            .map_err(|_| "legacy principal fixture registration cannot be observed")?;
        if registered_uid != 0 {
            return Err("legacy source fixture did not preserve its UID0 attribution".into());
        }
        drop(fixture_database);
        if linked_id == worktree || linked_registration["repository_id"] != repository {
            return Err("distinct linked native checkout did not retain an independent worktree identity in its source repository".into());
        }
        let project = "installer-source-handoff";
        data(call(
            OperationId::ProjectConfigure,
            serde_json::json!({"project_id":project,"expected_revision":0,"name":"Canonical source fixture","slug":"canonical-source-fixture","roots":[{"kind":"source","label":"Approved destination","path":declared_source}],"repositories":[{"repository_id":repository,"name":"Canonical source","default_branch":"main","physical_repository_ids":[repository]}]}),
        )?)?;
        let checkout = data(call(
            OperationId::ProjectCheckoutGet,
            serde_json::json!({"project_id":project,"worktree_id":worktree}),
        )?)?;
        let revision = checkout["revision"]
            .as_u64()
            .ok_or("source fixture checkout revision is unavailable")?;
        let relocation = devcoordinator2_api::project::relocation::Prepare {
            project_id: project.into(),
            repository_id: repository.clone(),
            worktree_id: worktree.clone(),
            old_path: path_text(&old)?,
            new_path: path_text(&new)?,
            expected_checkout_revision: revision,
            idempotency_key: "installer-source-handoff-fixture".into(),
            allow_stopped_compose_rebind: false,
            preserve_idle_test_fifos: false,
            linked_private_submodule: None,
            preserve_external_environment_reads: false,
            preserve_stopped_source_environment: false,
            retained_cwd_reader: None,
            additional_cwd_readers: Vec::new(),
            terminal_git_fixtures: None,
            retained_git_input_manifest: None,
            preserve_inactive_finite_compose: false,
            retained_project_directory: None,
            module_member_moves: None,
        };
        let native_config = self.native_config()?;
        let database =
            devcoordinator2_control::database::Database::connect_existing(&native_config)
                .map_err(|_| "private fixture authority is unavailable")?;
        if devcoordinator2_control::repository::OfflineSourceRelocation::acquire(
            database,
            &self.layout.socket_path,
            &old,
        )
        .is_ok()
        {
            return Err(
                "offline source handoff acquired an endpoint still owned by the serving daemon"
                    .into(),
            );
        }
        let skills = self.input.work_root.join("agent/skills");
        directory(&skills, 0o755, (0, 0))?;
        let policy = self.input.work_root.join("agent/AGENTS.md");
        crate::skill_links::apply_skill_links(
            &old,
            std::slice::from_ref(&skills),
            &self.input.work_root.join("cutover/initial-agent-skills"),
            &crate::skill_links::SkillLinkApplyOptions {
                selected_skills: None,
                allow_noncanonical: false,
                failure_after_links: None,
            },
        )
        .map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(old.join("reference/universal/AGENTS.md"), &policy)
            .map_err(|_| "cannot bind fixture canonical policy")?;
        let source_identity =
            devcoordinator2_control::repository::OfflineSourceRelocation::physical_identity(&old)
                .map_err(|error| error.message)?;
        let history = self.decision_history()?;
        let before = self.native_state()?;
        let mut snapshot_ids = Vec::new();
        for source in &pinned {
            install::edge_source::verify(source, self.runner.as_ref())?;
            let checkout = source
                .checkout
                .symlink_metadata()
                .map_err(|_| "fixture installer snapshot is unavailable")?;
            let marker = source
                .checkout
                .join(".git")
                .symlink_metadata()
                .map_err(|_| "fixture installer snapshot pointer is unavailable")?;
            if !checkout.is_dir()
                || checkout.uid() != 0
                || !marker.is_file()
                || marker.uid() != 0
                || marker.mode() & 0o777 != 0o600
            {
                return Err(
                    "fixture installer snapshot lost its root-owned private binding".into(),
                );
            }
            let observed = data(super::super::request(
                &self.layout.socket_path,
                &envelope(
                    3,
                    OperationId::RepositoryRegister,
                    serde_json::json!({"path":source.checkout}),
                ),
            )?)?;
            snapshot_ids.push((
                source.checkout.clone(),
                observed["worktree_id"]
                    .as_str()
                    .ok_or("registered installer snapshot has no worktree identity")?
                    .to_owned(),
            ));
        }
        let request = super::super::super::source_handoff::Request {
            schema: 1,
            expected_installed_manifest_sha256: install::hash_file(
                &self.layout.installed_manifest,
            )?,
            relocation,
            skill_roots: vec![skills.clone()],
            policy_targets: vec![policy.clone()],
            installer_snapshots: pinned,
        };
        let mut trial = self.layout.clone();
        trial.transaction_dir = self.input.work_root.join("cutover/source-handoff-rollback");
        trial.source_handoff = Some(request.clone());
        let handoff = self.exercise_source_rollback(&trial)?;
        if handoff
            .pointer("/source_proof/owner_uid")
            .and_then(Value::as_u64)
            != Some(u64::from(self.input.caller_uid))
            || handoff
                .pointer("/source_proof/owner_gid")
                .and_then(Value::as_u64)
                != Some(u64::from(self.input.caller_gid))
        {
            return Err(
                "UID0 source attribution did not retain the prepared non-root execution principal"
                    .into(),
            );
        }
        if !old.is_dir()
            || new.exists()
            || before != self.native_state()?
            || history != self.decision_history()?
            || std::fs::read_link(&policy).ok() != Some(old.join("reference/universal/AGENTS.md"))
        {
            return Err("source handoff rollback did not restore exact source, pointers and native authority".into());
        }
        if devcoordinator2_control::repository::OfflineSourceRelocation::physical_identity(&old)
            .map_err(|error| error.message)?
            != source_identity
        {
            return Err("source handoff rollback replaced the original physical checkout".into());
        }
        if std::fs::read(linked.join("dirty-survives.txt"))
            .ok()
            .as_deref()
            != Some(dirty_value.as_slice())
        {
            return Err(
                "canonical source rollback lost dirty work in the distinct linked checkout".into(),
            );
        }
        report.checks.push(
            "canonical_source_handoff_failure_returns_original_folder_links_registry_and_authority"
                .into(),
        );
        report.checks.push(
            "uid0_canonical_registration_uses_the_pinned_prepared_nonroot_execution_principal"
                .into(),
        );
        self.systemctl(&["stop", &self.layout.daemon_unit])?;
        self.systemctl(&["stop", &self.layout.edge_unit])?;
        super::super::super::source_handoff::rehearse_interrupted_recovery(
            &self.layout,
            &trial.transaction_dir,
            self.runner.as_ref(),
        )?;
        self.systemctl(&["start", &self.layout.daemon_unit])?;
        self.systemctl(&["start", &self.layout.edge_unit])?;
        self.wait_ping(3, &original_manifest.source_commit)?;
        self.edge_ping(3, &original_manifest.source_commit)?;
        let location =
            install::installed_location(&self.layout.installed_manifest, self.runner.as_ref())?;
        if location["source_root"].as_str() != old.to_str()
            || location["installed_source_commit"] != original_manifest.source_commit
            || location["checkout_commit"] != self.candidate.source_commit
        {
            return Err(
                "verified installer location did not resolve the recovered clean-main source"
                    .into(),
            );
        }
        if before != self.native_state()? || history != self.decision_history()? {
            return Err(
                "interrupted source recovery changed the original authority or accepted history"
                    .into(),
            );
        }
        report.checks.push("canonical_source_interruption_replay_preserves_replacement_paths_and_recovers_original_source".into());
        report.checks.push("canonical_source_return_rename_interruption_repairs_all_captured_native_and_private_git_links".into());
        // A second real transaction exercises the same rollback in the presence of original-path clients.
        let mut request = request;
        let mut retained = Vec::new();
        for path in [&old, &old, &linked] {
            let (child, reader) = live_reader(path, self.input.caller_uid, self.input.caller_gid)?;
            retained.push(child);
            request.relocation.additional_cwd_readers.push(reader);
        }
        let mut live_trial = self.layout.clone();
        live_trial.transaction_dir = self
            .input
            .work_root
            .join("cutover/source-handoff-live-readers-rollback");
        live_trial.source_handoff = Some(request.clone());
        self.exercise_source_rollback(&live_trial)?;
        if std::fs::symlink_metadata(&new).is_ok()
            || std::fs::symlink_metadata(&old)
                .map_err(|_| "rolled-back native source is missing")?
                .is_symlink()
            || before != self.native_state()?
            || history != self.decision_history()?
        {
            return Err("continuous source lookup did not survive rollback".into());
        }
        require_reader_locations(&retained, [&old, &old, &linked])?;
        report
            .checks
            .push("canonical_native_cwd_readers_survive_failed_handoff_and_exact_rollback".into());
        // The source clients finish normally. An agent in the linked checkout
        // still needs its Git administration through the canonical move.
        retained.drain(..2);
        request.relocation.additional_cwd_readers.drain(..2);
        let mut success = self.layout.clone();
        success.transaction_dir = self.input.work_root.join("cutover/source-handoff-success");
        success.source_handoff = Some(request);
        let mut host =
            HostCutover::new_owned_checked(success.clone(), self.runner.clone(), (0, 0), true)?;
        let receipt = activate(&mut host)?;
        self.candidate.source_root = path_text(&new)?;
        if original_manifest.source_commit != self.candidate.source_commit {
            report
                .checks
                .push("distinct_installed_release_upgraded_during_canonical_source_handoff".into());
        }
        self.wait_ping(3, &self.candidate.source_commit)?;
        let service = self.systemctl(&["show", "--property=Type", &self.layout.edge_unit])?;
        if !service.stdout.lines().any(|line| line == "Type=notify") {
            return Err("installer committed an edge without its listener readiness signal".into());
        }
        self.edge_ping(3, &self.candidate.source_commit)?;
        let location =
            install::installed_location(&self.layout.installed_manifest, self.runner.as_ref())?;
        if location["source_root"].as_str() != new.to_str()
            || location["checkout_commit"] != self.candidate.source_commit
        {
            return Err(
                "verified installer location did not resolve the relocated clean-main source"
                    .into(),
            );
        }
        for snapshot in &success.source_handoff.as_ref().unwrap().installer_snapshots {
            let inspected = install::edge_source::inspect(
                &new,
                &snapshot.checkout,
                &snapshot.source_commit,
                self.runner.as_ref(),
            )?;
            if inspected.repository != new || inspected.source_sha256 != snapshot.source_sha256 {
                return Err("read-only source inspection did not preserve the pinned source identity after handoff".into());
            }
        }
        for (path, id) in snapshot_ids {
            let observed = data(super::super::request(
                &self.layout.socket_path,
                &envelope(
                    3,
                    OperationId::RepositoryRegister,
                    serde_json::json!({"path":path}),
                ),
            )?)?;
            if observed["worktree_id"] != id || observed["repository_id"] != repository {
                return Err("registered installer snapshot identity changed during canonical source handoff".into());
            }
        }
        let observed_linked = data(client_as(
            &helper,
            &self.layout.socket_path,
            self.input.caller_uid,
            self.input.caller_gid,
            &envelope(
                3,
                OperationId::RepositoryRegister,
                serde_json::json!({"path":linked}),
            ),
        )?)?;
        if observed_linked["worktree_id"] != linked_id
            || observed_linked["repository_id"] != repository
            || std::fs::read(linked.join("dirty-survives.txt"))
                .ok()
                .as_deref()
                != Some(dirty_value.as_slice())
        {
            return Err("canonical source handoff changed the distinct native checkout identity, repaired Git binding or dirty work".into());
        }
        if option_env!("DEVCOORDINATOR2_INSTALLER_BUILD") == Some("1") {
            let probe = self.input.work_root.join("bin/source-path-probe.mjs");
            let observed = self
                .input
                .work_root
                .join("state/observed-verifier-path.txt");
            write(&probe,b"import fs from 'node:fs'; fs.writeFileSync(process.env.DC2_FIXTURE_SOURCE_PROBE, process.argv[1] || '');\n",0o600)?;
            let checked = self.runner.run(&CommandRequest {
                program: binary(&self.candidate, "devcoordinator2-tooling")?,
                args: vec![
                    "formal-ui".into(),
                    "verify".into(),
                    "--".into(),
                    "--help".into(),
                ],
                environment: BTreeMap::from([
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    (
                        "DEVCOORDINATOR2_INSTANCE_ENV".into(),
                        self.layout.instance_env.as_os_str().to_owned(),
                    ),
                    (
                        "NODE_OPTIONS".into(),
                        format!("--import={}", probe.display()).into(),
                    ),
                    (
                        "DC2_FIXTURE_SOURCE_PROBE".into(),
                        observed.as_os_str().to_owned(),
                    ),
                ]),
                clear_environment: true,
            })?;
            if !checked.success
                || std::fs::read_to_string(&observed).ok().as_deref()
                    != new
                        .join("skills/formal-web-ui-verification/scripts/formal_web_ui_verify.mjs")
                        .to_str()
            {
                return Err(
                    "installed formal-verifier adapter did not execute the relocated source".into(),
                );
            }
            report.checks.push(
                "installed_tooling_executes_the_verifier_from_the_current_installer_source_binding"
                    .into(),
            );
        }
        require_reader_locations(&retained, [linked.as_path()])?;
        let stationary = data(client_as(
            &helper,
            &self.layout.socket_path,
            self.input.caller_uid,
            self.input.caller_gid,
            &envelope(
                3,
                OperationId::RepositoryRegister,
                serde_json::json!({"path":linked}),
            ),
        )?)?;
        if stationary["repository_id"] != repository
            || stationary["worktree_id"] != linked_id
            || std::fs::read(linked.join("dirty-survives.txt"))
                .ok()
                .as_deref()
                != Some(dirty_value.as_slice())
        {
            return Err("stationary source reader lost its Git identity or dirty work".into());
        }
        report.checks.push(
            "stationary_linked_checkout_reader_keeps_original_working_directory_and_git_access"
                .into(),
        );
        if std::fs::read_link(&old).ok().as_deref() != Some(new.as_path())
            || std::fs::canonicalize(&old).ok().as_deref() != Some(new.as_path())
            || !new.is_dir()
            || devcoordinator2_control::repository::OfflineSourceRelocation::physical_identity(&new)
                .map_err(|error| error.message)?
                != source_identity
        {
            return Err("canonical source handoff changed the physical checkout identity".into());
        }
        let actual = data(client_as(
            &helper,
            &self.layout.socket_path,
            self.input.caller_uid,
            self.input.caller_gid,
            &envelope(
                3,
                OperationId::RepositoryRegister,
                serde_json::json!({"path":new}),
            ),
        )?)?;
        if actual["repository_id"] != repository
            || actual["worktree_id"] != worktree
            || history != self.decision_history()?
            || std::fs::read_link(&policy).ok() != Some(new.join("reference/universal/AGENTS.md"))
        {
            return Err("canonical source handoff changed stable registry identities, accepted history or policy pointers".into());
        }
        if !crate::skill_links::build_skill_link_plan(&new, std::slice::from_ref(&skills), None)
            .map_err(|error| error.to_string())?
            .is_verified()
        {
            return Err("canonical source handoff left stale installed skill pointers".into());
        }
        for (link, name) in [
            (&self.layout.cli_link, "devcoordinator2"),
            (&self.layout.tooling_link, "devcoordinator2-tooling"),
        ] {
            if std::fs::read_link(link).ok() != Some(binary(&self.candidate, name)?) {
                return Err(
                    "canonical source handoff changed a stable verified executable pointer".into(),
                );
            }
        }
        let moved = devcoordinator2_api::project::relocation::Prepare {
            old_path: path_text(&new)?,
            new_path: path_text(&declared_source.join("forbidden-second-move"))?,
            expected_checkout_revision: revision + 2,
            idempotency_key: "online-return-must-refuse".into(),
            ..success.source_handoff.as_ref().unwrap().relocation.clone()
        };
        let refusal = client_as(
            &helper,
            &self.layout.socket_path,
            self.input.caller_uid,
            self.input.caller_gid,
            &envelope(
                3,
                OperationId::ProjectCheckoutRelocatePrepare,
                serde_json::to_value(moved).map_err(|_| "cannot encode fixture online refusal")?,
            ),
        )?;
        if refusal["ok"] != false
            || !refusal["error"]["message"]
                .as_str()
                .is_some_and(|text| text.contains("separate reviewed installer"))
        {
            return Err("new canonical source lost its online relocation guard".into());
        }
        self.verify_admitted_write(
            &mut host,
            &success.transaction_dir,
            &receipt.backup,
            "INSTALLER-SOURCE-HANDOFF-AFTER",
        )?;
        report.checks.push("canonical_source_handoff_preserves_native_ids_links_services_history_and_new_root_guard".into());
        Ok(())
    }
}

struct LiveReader(std::process::Child);
impl Drop for LiveReader {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn live_reader(
    path: &Path,
    uid: u32,
    gid: u32,
) -> Result<
    (
        LiveReader,
        devcoordinator2_api::project::relocation::CheckoutCwdReader,
    ),
    String,
> {
    use devcoordinator2_api::project::relocation::{CheckoutCwdReader, RetainedCwdReader};
    use std::os::unix::process::CommandExt;
    let child = LiveReader(
        std::process::Command::new("/usr/bin/sleep")
            .arg("3600")
            .current_dir(path)
            .uid(uid)
            .gid(gid)
            .spawn()
            .map_err(|_| "could not create isolated source reader")?,
    );
    let pid = child.0.id();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| "could not identify isolated source reader")?;
    let start_ticks = stat
        .rsplit_once(')')
        .and_then(|(_, v)| v.split_whitespace().nth(19))
        .and_then(|v| v.parse().ok())
        .ok_or("isolated reader has no kernel start time")?;
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| "unavailable isolated reader boot id")?
        .trim()
        .to_owned();
    Ok((
        child,
        CheckoutCwdReader {
            checkout: path.to_owned(),
            reader: RetainedCwdReader {
                pid,
                start_ticks,
                boot_id,
                watched_paths: Vec::new(),
            },
        },
    ))
}
fn require_reader_locations<const N: usize>(
    children: &[LiveReader],
    paths: [&Path; N],
) -> Result<(), String> {
    if children.len() != paths.len()
        || children.iter().zip(paths).any(|(child, path)| {
            std::fs::read_link(format!("/proc/{}/cwd", child.0.id()))
                .ok()
                .as_deref()
                != Some(path)
        })
    {
        return Err("a preserved process lost its original native working directory".into());
    }
    Ok(())
}
